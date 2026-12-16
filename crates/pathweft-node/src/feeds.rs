//! Offline announcement-feed files (Phase 1): the publisher's signing key and
//! post counter, and a reader's follow list with the held posts. Everything
//! lives in one private directory chosen by the user. No networking happens here.
//!
//! Files in that directory:
//! - `feed.key`: JSON with the 32-byte Ed25519 seed as hex.
//! - `feed.counter`: JSON with the next post number, bound to the feed key.
//! - `following.json`: JSON with the follow list and every held item as hex, with
//!   its local hops and age (version 2; version 1 files still load).
//! - `feed.lock`: advisory lock that serialises writers in the directory.
//!
//! Every write goes to a temporary file, is fsynced, then renamed over the old
//! file. Files that are symlinks, not mode 0600, oversized or malformed are
//! rejected and never cleared.

use crate::storage;
use anyhow::{Context, Result, bail, ensure};
use pathweft_core::{
    DisplayPost, FeedCard, FeedPost, FeedPostKind, FeedPublicKey, FeedStore, IngestOutcome,
    SigningKey,
    feed::{
        Arrival, ExportedFeed, ExportedItem, MAX_FEED_POST_BYTES, MAX_FEED_TEXT_BYTES,
        MAX_FOLLOWED_FEEDS, MAX_LIFETIME_MS, MAX_POSTS_PER_FEED, MAX_RETRACTIONS_PER_FEED,
        MIN_LIFETIME_MS,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use zeroize::{Zeroize, Zeroizing};

/// Default lifetime for a post when the caller does not choose one.
pub const DEFAULT_POST_LIFETIME_MS: u64 = 24 * 3600 * 1000;
/// Default lifetime for corrections and retractions, so a late target cannot
/// outlive the retraction that hides it.
pub const DEFAULT_CONTROL_LIFETIME_MS: u64 = 7 * 24 * 3600 * 1000;

const KEY_FILE: &str = "feed.key";
const COUNTER_FILE: &str = "feed.counter";
const LOCK_FILE: &str = "feed.lock";
const NODE_LOCK_FILE: &str = "feed.node.lock";
const FOLLOW_FILE: &str = "following.json";
/// Version of the key and counter files.
const FILE_VERSION: u8 = 1;
/// Version of `following.json`: each item carries its hops and age.
const FOLLOW_VERSION: u8 = 2;
const SMALL_FILE_BYTES: usize = 4096;

/// JSON allowance per feed outside its items: key, name, floor, brackets and
/// up to 64 conflict numbers of at most 21 bytes each.
const FEED_OVERHEAD_BYTES: usize = 2048;
/// Each held item is an object: hex (two characters per byte), the `hops` and
/// `age_ms` fields (at most 20 digits for a `u64`), punctuation and a comma.
/// That is about 51 bytes of overhead, so 64 is a safe allowance.
const ITEM_JSON_BYTES: usize = 2 * MAX_FEED_POST_BYTES + 64;
/// Per feed: up to 64 posts, 64 corrections (one per post) and 64 retraction
/// markers. Every item is priced at full post size, which overestimates
/// retractions (they carry no text) and so stays a safe bound.
const WORST_FEED_BYTES: usize =
    (2 * MAX_POSTS_PER_FEED + MAX_RETRACTIONS_PER_FEED) * ITEM_JSON_BYTES + FEED_OVERHEAD_BYTES;
/// Cap for `following.json`. The worst case is 64 feeds times `WORST_FEED_BYTES`,
/// about 54 MB, so a full store is always writable. It is read whole into
/// memory on each command, which is fine for a desktop prototype. An exact
/// retraction size would give about 37 MB, which fits under this cap too.
/// The optional `saved_at_ms` field adds under 40 bytes, far inside the unused margin.
pub const MAX_FOLLOW_FILE_BYTES: usize = 64 * 1024 * 1024;
const _: () = assert!(MAX_FOLLOW_FILE_BYTES >= MAX_FOLLOWED_FEEDS * WORST_FEED_BYTES + 64);

fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Refuse anything that is not a private regular file, symlinks included.
fn check_private_file(path: &Path, limit: u64) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "{} must be a regular file",
        path.display()
    );
    ensure!(
        metadata.permissions().mode() & 0o077 == 0,
        "{} must be private (mode 0600)",
        path.display()
    );
    ensure!(
        metadata.len() <= limit,
        "{} exceeds its size limit",
        path.display()
    );
    Ok(())
}

/// Remove a temporary file left by a crashed writer. Only private regular
/// files are removed; anything else is an error to inspect by hand.
fn discard_temporary(temporary: &Path) -> Result<()> {
    if present(temporary) {
        check_private_file(temporary, MAX_FOLLOW_FILE_BYTES as u64)?;
        fs::remove_file(temporary)?;
    }
    Ok(())
}

fn parent_of(path: &Path) -> Result<&Path> {
    path.parent().context("state needs a parent directory")
}

/// Replace `path` atomically with `bytes`: temp file, fsync, rename, fsync dir.
fn write_private_file(path: &Path, bytes: &[u8], limit: usize) -> Result<()> {
    ensure!(bytes.len() <= limit, "state exceeds its size limit");
    let dir = parent_of(path)?;
    storage::private_directory(dir)?;
    if present(path) {
        check_private_file(path, limit as u64)?;
    }
    let temporary = storage::state_path(path, ".tmp")?;
    discard_temporary(&temporary)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Create `path` only if it does not exist. A hard link fails when the target
/// exists, so an existing key is never replaced, even by a racing writer.
fn create_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = parent_of(path)?;
    storage::private_directory(dir)?;
    let temporary = storage::state_path(path, ".tmp")?;
    discard_temporary(&temporary)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        match fs::hard_link(&temporary, path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                bail!(
                    "{} already exists; refusing to overwrite it",
                    path.display()
                )
            }
            Err(error) => return Err(error.into()),
        }
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    let _ = fs::remove_file(&temporary);
    result
}

/// Take the directory's writer lock. The lock file itself is never renamed,
/// so the lock stays valid across atomic replacement of the other files.
fn lock_directory(dir: &Path) -> Result<File> {
    storage::private_directory(dir)?;
    let path = dir.join(LOCK_FILE);
    if present(&path) {
        check_private_file(&path, SMALL_FILE_BYTES as u64)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)?;
    file.lock()?;
    Ok(file)
}

/// Lowercase hex encoding used for every feed file and CLI output.
pub fn encode_hex(bytes: &[u8]) -> String {
    hex::encode(bytes)
}

/// Strict lowercase hex, length-bounded before any decoding.
fn decode_hex_bounded(text: &str, max_bytes: usize) -> Result<Vec<u8>> {
    ensure!(text.len() <= max_bytes * 2, "hex is too long");
    ensure!(
        text.len().is_multiple_of(2)
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "hex must be lowercase with an even length"
    );
    Ok(hex::decode(text)?)
}

/// Decode one post's exact bytes from hex. Only the length bound and the
/// lowercase rule are checked here; `FeedStore::ingest` verifies the signature.
pub fn decode_post_hex(text: &str) -> Result<Vec<u8>> {
    decode_hex_bounded(text, MAX_FEED_POST_BYTES)
}

/// Milliseconds since the Unix epoch from the host's wall clock. Used only by
/// the CLI host, which is assumed to have a trusted clock.
pub fn wall_clock_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

/// Monotonic milliseconds for the CLI. The clock starts at the first call in
/// the process, and every CLI command calls it before doing any work, so each
/// command starts near zero and a saved item's age is its age at save time.
pub fn process_mono_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile {
    version: u8,
    seed: String,
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CounterFile {
    version: u8,
    /// The feed key this counter belongs to (lowercase hex).
    feed: String,
    /// The next post number to reserve. Starts at 1.
    next: u64,
    /// Publisher's display label, copied into the card. Untrusted for readers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

fn decode_seed(text: &str) -> Result<Zeroizing<[u8; 32]>> {
    ensure!(
        text.len() == 64
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "feed key seed must be 64 lowercase hex characters"
    );
    let bytes = Zeroizing::new(hex::decode(text)?);
    let mut seed = Zeroizing::new([0_u8; 32]);
    seed.copy_from_slice(&bytes);
    Ok(seed)
}

fn read_counter(dir: &Path, feed: FeedPublicKey) -> Result<CounterFile> {
    let counter: CounterFile =
        storage::read_private_json(&dir.join(COUNTER_FILE), SMALL_FILE_BYTES)?.context(
            "feed counter is missing; refusing to publish because post numbers could repeat \
             (create a new feed instead)",
        )?;
    ensure!(
        counter.version == FILE_VERSION,
        "unsupported feed counter version"
    );
    ensure!(
        counter.feed == feed.to_string(),
        "feed counter belongs to a different feed key"
    );
    ensure!(counter.next >= 1, "feed counter must be at least 1");
    if let Some(name) = &counter.name {
        FeedCard::new(feed, Some(name.clone()))?;
    }
    Ok(counter)
}

fn write_counter(dir: &Path, counter: &CounterFile) -> Result<()> {
    let bytes = serde_json::to_vec(counter)?;
    write_private_file(&dir.join(COUNTER_FILE), &bytes, SMALL_FILE_BYTES)
}

/// Check publish inputs before a number is reserved, so rejected input never
/// consumes a post number. `FeedPost::sign` enforces the same rules again.
fn check_publish_input(
    kind: FeedPostKind,
    target: u64,
    number: u64,
    text: &str,
    lifetime_ms: u64,
) -> Result<()> {
    ensure!(number < u64::MAX, "post numbers are exhausted");
    ensure!(
        (MIN_LIFETIME_MS..=MAX_LIFETIME_MS).contains(&lifetime_ms),
        "lifetime must be 1 second to 7 days"
    );
    match kind {
        FeedPostKind::Post => ensure!(target == 0, "a post has no target"),
        FeedPostKind::Correction | FeedPostKind::Retraction => ensure!(
            target >= 1 && target < number,
            "target must be an earlier post number"
        ),
    }
    ensure!(
        text.len() <= MAX_FEED_TEXT_BYTES,
        "text is too long (at most {MAX_FEED_TEXT_BYTES} bytes)"
    );
    match kind {
        FeedPostKind::Retraction => ensure!(text.is_empty(), "a retraction carries no text"),
        FeedPostKind::Post | FeedPostKind::Correction => {
            ensure!(!text.is_empty(), "text must not be empty")
        }
    }
    ensure!(!text.contains('\0'), "text must not contain NUL");
    Ok(())
}

/// The publisher side of one feed: its signing key and durable post counter.
pub struct FeedPublisher {
    dir: PathBuf,
    key: SigningKey,
    feed: FeedPublicKey,
}

impl FeedPublisher {
    /// Create a new feed in `dir` and return its card. Refuses to replace an
    /// existing key. The counter is written before the key, so a crash
    /// leaves no key without a counter.
    pub fn create(dir: &Path, name: Option<String>) -> Result<FeedCard> {
        storage::private_directory(dir)?;
        let _lock = lock_directory(dir)?;
        ensure!(
            !present(&dir.join(KEY_FILE)),
            "a feed key already exists in this directory; refusing to overwrite it"
        );
        let key = SigningKey::generate()?;
        let feed = FeedPublicKey::from_bytes(key.public_bytes());
        let card = FeedCard::new(feed, name.clone())?;
        write_counter(
            dir,
            &CounterFile {
                version: FILE_VERSION,
                feed: feed.to_string(),
                next: 1,
                name,
            },
        )?;
        let key_file = KeyFile {
            version: FILE_VERSION,
            seed: encode_hex(key.seed_bytes()),
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&key_file)?);
        create_private_file(&dir.join(KEY_FILE), &bytes)?;
        Ok(card)
    }

    /// Open an existing feed. Fails if the key or counter is missing, private
    /// state is damaged, or the counter belongs to another key.
    pub fn open(dir: &Path) -> Result<Self> {
        ensure!(
            present(dir),
            "{} does not exist; run `pathweft feed new` first",
            dir.display()
        );
        let key_file: KeyFile = storage::read_private_json(&dir.join(KEY_FILE), SMALL_FILE_BYTES)?
            .context("no feed key in this directory; run `pathweft feed new` first")?;
        ensure!(
            key_file.version == FILE_VERSION,
            "unsupported feed key version"
        );
        let key = SigningKey::from_seed(*decode_seed(&key_file.seed)?)?;
        let feed = FeedPublicKey::from_bytes(key.public_bytes());
        read_counter(dir, feed)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            key,
            feed,
        })
    }

    pub fn feed(&self) -> FeedPublicKey {
        self.feed
    }

    /// The feed card, including the publisher's label if it has one.
    pub fn card(&self) -> Result<FeedCard> {
        let counter = read_counter(&self.dir, self.feed)?;
        Ok(FeedCard::new(self.feed, counter.name)?)
    }

    /// Sign one post with the next number. The number is persisted before the
    /// post is signed, so a crash can skip a number but never reuse one.
    /// `lifetime_ms` defaults by kind when `None`.
    pub fn publish(
        &self,
        kind: FeedPostKind,
        target: u64,
        text: &str,
        lifetime_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<FeedPost> {
        let _lock = lock_directory(&self.dir)?;
        let counter = read_counter(&self.dir, self.feed)?;
        let number = counter.next;
        let lifetime = lifetime_ms.unwrap_or(match kind {
            FeedPostKind::Post => DEFAULT_POST_LIFETIME_MS,
            FeedPostKind::Correction | FeedPostKind::Retraction => DEFAULT_CONTROL_LIFETIME_MS,
        });
        check_publish_input(kind, target, number, text, lifetime)?;
        let expires_ms = now_ms
            .checked_add(lifetime)
            .context("post expiry overflows")?;
        write_counter(
            &self.dir,
            &CounterFile {
                version: FILE_VERSION,
                feed: self.feed.to_string(),
                next: number + 1,
                name: counter.name,
            },
        )?;
        Ok(FeedPost::sign(
            &self.key, number, kind, target, now_ms, expires_ms, text,
        )?)
    }

    /// Reserve the next number and persist the counter without signing. This
    /// is how the crash test simulates a restart in the middle of publishing.
    #[cfg(test)]
    fn reserve_number(&self) -> Result<u64> {
        let _lock = lock_directory(&self.dir)?;
        let counter = read_counter(&self.dir, self.feed)?;
        write_counter(
            &self.dir,
            &CounterFile {
                version: FILE_VERSION,
                feed: self.feed.to_string(),
                next: counter.next + 1,
                name: counter.name,
            },
        )?;
        Ok(counter.next)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowFile {
    version: u8,
    /// Wall-clock time of the save, in milliseconds since the Unix epoch. Written
    /// only by a node with a trusted clock, and used only by such a node when it
    /// reopens the file, to count the time it was off as item age. Older files
    /// do not have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_at_ms: Option<u64>,
    feeds: Vec<FollowedFile>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowedFile {
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    floor: u64,
    conflicts: Vec<u64>,
    /// Every held post, correction and retraction.
    items: Vec<FollowedItem>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowedItem {
    /// Exact signed bytes as lowercase hex.
    hex: String,
    /// Handoffs this device may still make.
    hops: u8,
    /// Age when the file was written, in milliseconds.
    age_ms: u64,
}

/// Version 1 stored bare hex strings, with no reach or age.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowFileV1 {
    version: u8,
    feeds: Vec<FollowedFileV1>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowedFileV1 {
    key: String,
    #[serde(default)]
    name: Option<String>,
    floor: u64,
    conflicts: Vec<u64>,
    items: Vec<String>,
}

impl From<FollowFileV1> for FollowFile {
    fn from(file: FollowFileV1) -> Self {
        Self {
            version: FOLLOW_VERSION,
            saved_at_ms: None,
            feeds: file
                .feeds
                .into_iter()
                .map(|feed| FollowedFile {
                    key: feed.key,
                    name: feed.name,
                    floor: feed.floor,
                    conflicts: feed.conflicts,
                    items: feed
                        .items
                        .into_iter()
                        .map(|hex| FollowedItem {
                            hex,
                            hops: 0,
                            age_ms: 0,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

type Names = BTreeMap<FeedPublicKey, Option<String>>;

/// Read `following.json` in either supported version. A version 1 file loads
/// with every item at hops 0 and age 0.
fn read_follow_file(path: &Path) -> Result<Option<FollowFile>> {
    let Some(value) = storage::read_private_json::<Value>(path, MAX_FOLLOW_FILE_BYTES)? else {
        return Ok(None);
    };
    match value.get("version").and_then(Value::as_u64) {
        Some(1) => {
            let legacy: FollowFileV1 = serde_json::from_value(value)?;
            ensure!(legacy.version == 1, "unsupported following file version");
            Ok(Some(legacy.into()))
        }
        Some(_) => Ok(Some(serde_json::from_value(value)?)),
        None => bail!("following file has no version"),
    }
}

fn decode_item(item: &FollowedItem) -> Result<ExportedItem> {
    Ok(ExportedItem {
        bytes: decode_post_hex(&item.hex)?,
        hops: item.hops,
        age_ms: item.age_ms,
    })
}

fn decode_follow_file(file: FollowFile, mono_ms: u64) -> Result<(FeedStore, Names)> {
    ensure!(
        file.version == FOLLOW_VERSION,
        "unsupported following file version"
    );
    ensure!(
        file.feeds.len() <= MAX_FOLLOWED_FEEDS,
        "following file lists too many feeds"
    );
    let mut exported = Vec::with_capacity(file.feeds.len());
    let mut names = Names::new();
    for entry in file.feeds {
        let key: FeedPublicKey = entry.key.parse()?;
        if let Some(name) = &entry.name {
            FeedCard::new(key, Some(name.clone()))?;
        }
        let items = entry
            .items
            .iter()
            .map(decode_item)
            .collect::<Result<Vec<_>>>()?;
        names.insert(key, entry.name);
        exported.push(ExportedFeed {
            key,
            floor: entry.floor,
            items,
            conflicts: entry.conflicts,
        });
    }
    // Restore verifies every stored item again. Any failure rejects the whole file.
    let store = FeedStore::restore(exported, mono_ms)
        .context("following.json failed verification; preserve it for recovery")?;
    Ok((store, names))
}

fn encode_follow_file(
    store: &FeedStore,
    names: &Names,
    mono_ms: u64,
    saved_at_ms: Option<u64>,
) -> Result<Vec<u8>> {
    let file = FollowFile {
        version: FOLLOW_VERSION,
        saved_at_ms,
        feeds: store
            .export(mono_ms)
            .into_iter()
            .map(|exported| FollowedFile {
                name: names.get(&exported.key).cloned().flatten(),
                key: exported.key.to_string(),
                floor: exported.floor,
                conflicts: exported.conflicts,
                items: exported
                    .items
                    .iter()
                    .map(|item| FollowedItem {
                        hex: encode_hex(&item.bytes),
                        hops: item.hops,
                        age_ms: item.age_ms,
                    })
                    .collect(),
            })
            .collect(),
    };
    let bytes = serde_json::to_vec(&file)?;
    ensure!(
        bytes.len() <= MAX_FOLLOW_FILE_BYTES,
        "following.json would exceed its size limit"
    );
    Ok(bytes)
}

/// The reader side: the follow list and the held items, saved to `following.json`.
/// Methods that touch held items take `mono_ms`, the caller's monotonic time,
/// which the store uses to age items.
pub struct Following {
    dir: PathBuf,
    store: FeedStore,
    names: Names,
    /// The save time found in the file, kept as read. File mode does not use it
    /// (it has no trusted clock) and writes it back unchanged, so a running node
    /// that opens the file later still counts the time since that save.
    saved_at_ms: Option<u64>,
}

impl Following {
    /// Load the follow list. A directory or file that does not exist yields an
    /// empty list. Anything present must verify, or the open fails.
    pub fn open(dir: &Path, mono_ms: u64) -> Result<Self> {
        Self::load(dir, mono_ms)
    }

    fn load(dir: &Path, mono_ms: u64) -> Result<Self> {
        let file = if present(dir) {
            read_follow_file(&dir.join(FOLLOW_FILE))?
        } else {
            None
        };
        let saved_at_ms = file.as_ref().and_then(|file| file.saved_at_ms);
        let (store, names) = match file {
            Some(file) => decode_follow_file(file, mono_ms)?,
            None => (FeedStore::new(), Names::new()),
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            store,
            names,
            saved_at_ms,
        })
    }

    /// Apply a change under the directory lock. The state is reloaded first so
    /// another process's writes are not lost. The file is written only if the
    /// state changed, and memory is updated only after the write succeeds.
    fn update<T>(
        &mut self,
        mono_ms: u64,
        change: impl FnOnce(&mut FeedStore, &mut Names) -> Result<T>,
    ) -> Result<T> {
        let _lock = lock_directory(&self.dir)?;
        let current = Self::load(&self.dir, mono_ms)?;
        let mut store = current.store.clone();
        let mut names = current.names.clone();
        let value = change(&mut store, &mut names)?;
        // Drop items past their lifetime before saving, so the file always restores.
        store.age_prune(mono_ms);
        if store.export(mono_ms) != current.store.export(mono_ms) || names != current.names {
            let bytes = encode_follow_file(&store, &names, mono_ms, current.saved_at_ms)?;
            write_private_file(&self.dir.join(FOLLOW_FILE), &bytes, MAX_FOLLOW_FILE_BYTES)?;
        }
        self.store = store;
        self.names = names;
        self.saved_at_ms = current.saved_at_ms;
        Ok(value)
    }

    /// Follow a card's feed. Following again updates the label from the card.
    pub fn follow(&mut self, card: &FeedCard, mono_ms: u64) -> Result<()> {
        self.update(mono_ms, |store, names| {
            store.follow(card.key)?;
            names.insert(card.key, card.name.clone());
            Ok(())
        })
    }

    pub fn unfollow(&mut self, key: FeedPublicKey, mono_ms: u64) -> Result<()> {
        self.update(mono_ms, |store, names| {
            ensure!(store.unfollow(&key), "this feed is not followed");
            names.remove(&key);
            Ok(())
        })
    }

    /// Verify and apply one post given as hex. The post is a person's own
    /// arrival: no handoffs have happened, so it is stored with no reach to relay.
    /// The file is saved only when the outcome changes held state.
    pub fn ingest_hex(
        &mut self,
        text: &str,
        now_ms: Option<u64>,
        mono_ms: u64,
    ) -> Result<IngestOutcome> {
        let bytes = decode_post_hex(text)?;
        self.update(mono_ms, |store, _| {
            Ok(store.ingest_with(
                &bytes,
                Arrival {
                    hops_left: 1,
                    age_ms: 0,
                },
                now_ms,
                mono_ms,
            )?)
        })
    }

    /// Drop posts and markers past their wall-clock expiry. Call only with a trusted clock.
    pub fn prune(&mut self, now_ms: u64, mono_ms: u64) -> Result<()> {
        self.update(mono_ms, |store, _| {
            store.prune(now_ms);
            Ok(())
        })
    }

    /// Followed feeds with their labels, in key order.
    pub fn followed(&self) -> Vec<(FeedPublicKey, Option<String>)> {
        self.names
            .iter()
            .map(|(key, name)| (*key, name.clone()))
            .collect()
    }

    pub fn visible(&self, key: &FeedPublicKey) -> Vec<DisplayPost> {
        self.store.visible(key)
    }

    pub fn conflicts(&self, key: &FeedPublicKey) -> Vec<u64> {
        self.store.conflicts(key)
    }
}

/// Node-held follow state. A running node loads it once, keeps it in memory
/// (item ages live there, so it is never reloaded per operation) and saves it itself.
pub(crate) struct NodeFollows {
    dir: PathBuf,
    pub(crate) store: FeedStore,
    pub(crate) names: Names,
}

/// Time a device was off, from the wall-clock time of the last save to `now_ms`.
/// A clock that went backwards adds nothing. No held item lives longer than
/// `MAX_LIFETIME_MS`, so a longer downtime changes nothing and is capped there.
fn downtime_ms(saved_at_ms: u64, now_ms: u64) -> u64 {
    now_ms.saturating_sub(saved_at_ms).min(MAX_LIFETIME_MS)
}

impl NodeFollows {
    /// `wall_ms` is the wall-clock time now, given only by a node with a trusted
    /// clock. Such a node adds the time since the file's recorded save to every
    /// item's age, and drops what that makes too old. Without `wall_ms`, or with an
    /// older file that has no save time, items load with the age they were saved with.
    pub(crate) fn open(dir: &Path, mono_ms: u64, wall_ms: Option<u64>) -> Result<Self> {
        let mut following = Following::load(dir, mono_ms)?;
        if let (Some(saved), Some(now)) = (following.saved_at_ms, wall_ms) {
            following.store.age_by(downtime_ms(saved, now), mono_ms);
        }
        Ok(Self {
            dir: following.dir,
            store: following.store,
            names: following.names,
        })
    }

    /// Write the in-memory state. Takes the directory's writer lock like every other writer.
    /// A node with a trusted clock passes `wall_ms`, which is saved with the item ages
    /// in the same write; a clockless node passes `None` and writes no save time.
    pub(crate) fn save(&mut self, mono_ms: u64, wall_ms: Option<u64>) -> Result<()> {
        let _lock = lock_directory(&self.dir)?;
        self.store.age_prune(mono_ms);
        let bytes = encode_follow_file(&self.store, &self.names, mono_ms, wall_ms)?;
        write_private_file(&self.dir.join(FOLLOW_FILE), &bytes, MAX_FOLLOW_FILE_BYTES)
    }
}

/// The node-lifetime lock: exclusive, non-blocking, advisory. Held by a running
/// node for as long as it runs, so file-mode commands fail fast instead of writing.
pub(crate) fn hold_node_lock(dir: &Path) -> Result<File> {
    storage::private_directory(dir)?;
    let path = dir.join(NODE_LOCK_FILE);
    if present(&path) {
        check_private_file(&path, SMALL_FILE_BYTES as u64)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => bail!(NODE_HELD),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Fails when a running node holds the feed directory. Used by file-mode commands.
pub fn check_no_running_node(dir: &Path) -> Result<()> {
    let path = dir.join(NODE_LOCK_FILE);
    if !present(&path) {
        return Ok(());
    }
    check_private_file(&path, SMALL_FILE_BYTES as u64)?;
    let file = OpenOptions::new().read(true).open(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => bail!(NODE_HELD),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Shown when a file-mode command meets a running node.
pub const NODE_HELD: &str = "a running node holds this feed directory; use --socket";

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::{FeedPostKind::*, IgnoreReason};
    use serde_json::json;
    use std::os::unix::fs::symlink;
    use uuid::Uuid;

    const NOW: u64 = 1_000_000_000;
    const DAY: u64 = 24 * 3600 * 1000;

    struct Directory(PathBuf);

    impl Directory {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("pw-feeds-{}", Uuid::new_v4())))
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn feed_of(seed: u8) -> FeedPublicKey {
        FeedPublicKey::from_bytes(SigningKey::from_seed([seed; 32]).unwrap().public_bytes())
    }

    fn create(dir: &Path) -> FeedCard {
        FeedPublisher::create(dir, Some("alice".into())).unwrap()
    }

    fn publisher(dir: &Path) -> FeedPublisher {
        FeedPublisher::open(dir).unwrap()
    }

    #[test]
    fn crash_after_reserving_a_number_skips_it_and_never_reuses_it() {
        let d = Directory::new();
        create(d.path());
        let first = publisher(d.path());
        assert_eq!(first.publish(Post, 0, "one", None, NOW).unwrap().number, 1);
        // Crash: the number is durably reserved but nothing is signed or released.
        assert_eq!(first.reserve_number().unwrap(), 2);
        drop(first);
        let restarted = publisher(d.path());
        assert_eq!(
            restarted
                .publish(Post, 0, "three", None, NOW)
                .unwrap()
                .number,
            3
        );
        let counter: CounterFile =
            storage::read_private_json(&d.path().join(COUNTER_FILE), SMALL_FILE_BYTES)
                .unwrap()
                .unwrap();
        assert_eq!(counter.next, 4);
    }

    #[test]
    fn rejected_input_never_consumes_a_post_number() {
        let d = Directory::new();
        create(d.path());
        let p = publisher(d.path());
        let min = MIN_LIFETIME_MS;
        let too_long = "x".repeat(MAX_FEED_TEXT_BYTES + 1);
        assert!(p.publish(Correction, 1, "x", None, NOW).is_err());
        assert!(p.publish(Retraction, 0, "", None, NOW).is_err());
        assert!(p.publish(Post, 0, "", None, NOW).is_err());
        assert!(p.publish(Post, 0, &too_long, None, NOW).is_err());
        assert!(p.publish(Post, 0, "x\0y", None, NOW).is_err());
        assert!(p.publish(Post, 3, "x", None, NOW).is_err());
        assert!(p.publish(Post, 0, "x", Some(min - 1), NOW).is_err());
        assert!(
            p.publish(Post, 0, "x", Some(MAX_LIFETIME_MS + 1), NOW)
                .is_err()
        );
        assert_eq!(p.publish(Post, 0, "ok", None, NOW).unwrap().number, 1);
        assert!(p.publish(Retraction, 1, "not empty", None, NOW).is_err());
        assert_eq!(
            p.publish(Correction, 1, "fixed", None, NOW).unwrap().number,
            2
        );
        assert_eq!(p.publish(Retraction, 1, "", None, NOW).unwrap().number, 3);
    }

    #[test]
    fn default_lifetimes_depend_on_kind_and_overrides_are_bounded() {
        let d = Directory::new();
        create(d.path());
        let p = publisher(d.path());
        let post = p.publish(Post, 0, "a", None, NOW).unwrap();
        assert_eq!(post.lifetime_ms(), DEFAULT_POST_LIFETIME_MS);
        assert_eq!(DEFAULT_POST_LIFETIME_MS, DAY);
        let correction = p.publish(Correction, 1, "b", None, NOW).unwrap();
        assert_eq!(correction.lifetime_ms(), DEFAULT_CONTROL_LIFETIME_MS);
        let retraction = p.publish(Retraction, 1, "", None, NOW).unwrap();
        assert_eq!(retraction.lifetime_ms(), 7 * DAY);
        let short = p.publish(Post, 0, "c", Some(60_000), NOW).unwrap();
        assert_eq!(short.lifetime_ms(), 60_000);
    }

    #[test]
    fn publishers_sharing_a_directory_never_reuse_numbers() {
        let d = Directory::new();
        create(d.path());
        let a = publisher(d.path());
        let b = publisher(d.path());
        let mut numbers = Vec::new();
        for turn in 0..6 {
            let p = if turn % 2 == 0 { &a } else { &b };
            numbers.push(p.publish(Post, 0, "t", None, NOW).unwrap().number);
        }
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let path = d.path().to_path_buf();
                std::thread::spawn(move || {
                    let p = FeedPublisher::open(&path).unwrap();
                    (0..10)
                        .map(|_| p.publish(Post, 0, "t", None, NOW).unwrap().number)
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for handle in handles {
            numbers.extend(handle.join().unwrap());
        }
        numbers.sort_unstable();
        assert_eq!(numbers, (1..=46).collect::<Vec<u64>>());
    }

    #[test]
    fn create_refuses_to_replace_an_existing_key() {
        let d = Directory::new();
        create(d.path());
        let before = fs::read(d.path().join(KEY_FILE)).unwrap();
        assert!(FeedPublisher::create(d.path(), None).is_err());
        assert_eq!(fs::read(d.path().join(KEY_FILE)).unwrap(), before);
    }

    #[test]
    fn publisher_refuses_symlinked_world_readable_oversized_and_malformed_files() {
        let d = Directory::new();
        create(d.path());
        let other = Directory::new();
        create(other.path());
        let key = d.path().join(KEY_FILE);
        let counter = d.path().join(COUNTER_FILE);
        let saved_key = fs::read(&key).unwrap();
        let saved_counter = fs::read(&counter).unwrap();

        // Key as a symlink to another regular file.
        fs::rename(&key, d.path().join("real.key")).unwrap();
        symlink(d.path().join("real.key"), &key).unwrap();
        assert!(FeedPublisher::open(d.path()).is_err());
        fs::remove_file(&key).unwrap();
        fs::rename(d.path().join("real.key"), &key).unwrap();

        // World-readable key.
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(FeedPublisher::open(d.path()).is_err());
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();

        // Oversized and malformed key.
        fs::write(&key, vec![b' '; SMALL_FILE_BYTES + 1]).unwrap();
        assert!(FeedPublisher::open(d.path()).is_err());
        fs::write(&key, b"{not json").unwrap();
        assert!(FeedPublisher::open(d.path()).is_err());
        fs::write(&key, &saved_key).unwrap();
        assert!(FeedPublisher::open(d.path()).is_ok());

        // Counter that is malformed, oversized, from another feed, or missing.
        fs::write(&counter, b"[]").unwrap();
        assert!(publisher_or_publish_fails(d.path()));
        fs::write(&counter, vec![b' '; SMALL_FILE_BYTES + 1]).unwrap();
        assert!(publisher_or_publish_fails(d.path()));
        fs::copy(other.path().join(COUNTER_FILE), &counter).unwrap();
        assert!(publisher_or_publish_fails(d.path()));
        fs::remove_file(&counter).unwrap();
        assert!(
            publisher_or_publish_fails(d.path()),
            "a missing counter must never default to 1"
        );
        fs::write(&counter, &saved_counter).unwrap();
        fs::set_permissions(&counter, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            publisher(d.path())
                .publish(Post, 0, "ok", None, NOW)
                .unwrap()
                .number,
            1
        );
    }

    /// True if opening fails, or opening works and publishing fails.
    fn publisher_or_publish_fails(dir: &Path) -> bool {
        match FeedPublisher::open(dir) {
            Err(_) => true,
            Ok(p) => p.publish(Post, 0, "x", None, NOW).is_err(),
        }
    }

    #[test]
    fn follow_file_refuses_symlinked_world_readable_oversized_and_malformed_files() {
        let publisher_dir = Directory::new();
        let card = create(publisher_dir.path());
        let d = Directory::new();
        let mut following = Following::open(d.path(), 0).unwrap();
        following.follow(&card, 0).unwrap();
        let file = d.path().join(FOLLOW_FILE);
        let saved = fs::read(&file).unwrap();

        fs::rename(&file, d.path().join("real.json")).unwrap();
        symlink(d.path().join("real.json"), &file).unwrap();
        assert!(Following::open(d.path(), 0).is_err());
        fs::remove_file(&file).unwrap();
        fs::rename(d.path().join("real.json"), &file).unwrap();

        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Following::open(d.path(), 0).is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();

        fs::write(&file, vec![b' '; MAX_FOLLOW_FILE_BYTES + 1]).unwrap();
        assert!(Following::open(d.path(), 0).is_err());
        fs::write(&file, b"{").unwrap();
        assert!(Following::open(d.path(), 0).is_err());
        fs::write(&file, b"{\"version\":1,\"feeds\":[],\"extra\":1}").unwrap();
        assert!(Following::open(d.path(), 0).is_err());

        fs::write(&file, &saved).unwrap();
        assert_eq!(Following::open(d.path(), 0).unwrap().followed().len(), 1);
    }

    #[test]
    fn one_tampered_hex_digit_in_a_stored_post_fails_to_load_and_is_not_cleared() {
        let publisher_dir = Directory::new();
        let card = create(publisher_dir.path());
        let post = publisher(publisher_dir.path())
            .publish(Post, 0, "hello", None, NOW)
            .unwrap();
        let d = Directory::new();
        let mut following = Following::open(d.path(), 0).unwrap();
        following.follow(&card, 0).unwrap();
        following
            .ingest_hex(&encode_hex(&post.bytes), Some(NOW), 0)
            .unwrap();

        let file = d.path().join(FOLLOW_FILE);
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let item = value["feeds"][0]["items"][0]["hex"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut chars: Vec<char> = item.chars().collect();
        chars[200] = if chars[200] == '0' { '1' } else { '0' };
        value["feeds"][0]["items"][0]["hex"] = json!(chars.into_iter().collect::<String>());
        let tampered = serde_json::to_vec(&value).unwrap();
        fs::write(&file, &tampered).unwrap();
        assert!(Following::open(d.path(), 0).is_err());
        assert_eq!(fs::read(&file).unwrap(), tampered);
    }

    #[test]
    fn tampered_hex_on_ingest_is_refused_and_leaves_the_file_unchanged() {
        let publisher_dir = Directory::new();
        let card = create(publisher_dir.path());
        let post = publisher(publisher_dir.path())
            .publish(Post, 0, "hello", None, NOW)
            .unwrap();
        let d = Directory::new();
        let mut following = Following::open(d.path(), 0).unwrap();
        following.follow(&card, 0).unwrap();
        let file = d.path().join(FOLLOW_FILE);
        let before = fs::read(&file).unwrap();
        let mut hex = encode_hex(&post.bytes);
        let flipped = if hex.as_bytes()[200] == b'0' {
            "1"
        } else {
            "0"
        };
        hex.replace_range(200..201, flipped);
        assert!(following.ingest_hex(&hex, Some(NOW), 0).is_err());
        assert!(following.ingest_hex("ABCD", Some(NOW), 0).is_err());
        assert_eq!(fs::read(&file).unwrap(), before);
        assert!(following.visible(&card.key).is_empty());
    }

    #[test]
    fn follow_cap_is_enforced_for_the_api_and_for_loaded_files() {
        let d = Directory::new();
        let mut following = Following::open(d.path(), 0).unwrap();
        for seed in 1..=MAX_FOLLOWED_FEEDS as u8 {
            following
                .follow(&FeedCard::new(feed_of(seed), None).unwrap(), 0)
                .unwrap();
        }
        assert!(
            following
                .follow(&FeedCard::new(feed_of(65), None).unwrap(), 0)
                .is_err()
        );
        assert_eq!(following.followed().len(), MAX_FOLLOWED_FEEDS);

        let feeds = (1..=65_u8)
            .map(|seed| FollowedFile {
                key: feed_of(seed).to_string(),
                name: None,
                floor: 0,
                conflicts: vec![],
                items: vec![],
            })
            .collect();
        let bytes = serde_json::to_vec(&FollowFile {
            version: FOLLOW_VERSION,
            saved_at_ms: None,
            feeds,
        })
        .unwrap();
        fs::write(d.path().join(FOLLOW_FILE), bytes).unwrap();
        assert!(Following::open(d.path(), 0).is_err());
    }

    #[test]
    fn restart_keeps_visible_posts_corrections_retractions_and_conflicts() {
        let publisher_dir = Directory::new();
        let card = create(publisher_dir.path());
        let p = publisher(publisher_dir.path());
        let one = p.publish(Post, 0, "one", None, NOW).unwrap();
        let two = p.publish(Post, 0, "two", None, NOW).unwrap();
        let three = p.publish(Post, 0, "three", None, NOW).unwrap();
        let fix = p
            .publish(Correction, two.number, "two, fixed", None, NOW)
            .unwrap();
        let gone = p.publish(Retraction, three.number, "", None, NOW).unwrap();
        // Same key and number as `one`, different bytes: equivocation.
        let forged = FeedPost::sign(
            &p.key,
            one.number,
            Post,
            0,
            NOW,
            NOW + DEFAULT_POST_LIFETIME_MS,
            "forged",
        )
        .unwrap();

        let d = Directory::new();
        let mut reader = Following::open(d.path(), 0).unwrap();
        reader.follow(&card, 0).unwrap();
        for post in [&one, &two, &three, &fix, &gone] {
            reader
                .ingest_hex(&encode_hex(&post.bytes), Some(NOW), 0)
                .unwrap();
        }
        assert_eq!(
            reader
                .ingest_hex(&encode_hex(&forged.bytes), Some(NOW), 0)
                .unwrap(),
            IngestOutcome::Conflict
        );
        let feed = card.key;
        let before = reader.visible(&feed);
        assert_eq!(before.len(), 2);
        assert!(before[1].corrected && before[1].text == "two, fixed");
        drop(reader);

        let mut restarted = Following::open(d.path(), 0).unwrap();
        assert_eq!(restarted.visible(&feed), before);
        assert_eq!(restarted.conflicts(&feed), vec![one.number]);
        assert_eq!(
            restarted
                .ingest_hex(&encode_hex(&one.bytes), Some(NOW), 0)
                .unwrap(),
            IngestOutcome::Duplicate
        );
        assert_eq!(
            restarted
                .ingest_hex(&encode_hex(&three.bytes), Some(NOW), 0)
                .unwrap(),
            IngestOutcome::Ignored(IgnoreReason::Retracted)
        );
        assert_eq!(restarted.followed(), vec![(feed, Some("alice".to_owned()))]);
    }

    #[test]
    fn a_maximally_full_feed_fits_the_file_cap_and_round_trips() {
        let k = SigningKey::from_seed([9; 32]).unwrap();
        let feed = FeedPublicKey::from_bytes(k.public_bytes());
        let text = "x".repeat(MAX_FEED_TEXT_BYTES);
        let mut store = FeedStore::new();
        store.follow(feed).unwrap();
        for n in 1..=MAX_POSTS_PER_FEED as u64 {
            let post = FeedPost::sign(&k, n, Post, 0, NOW, NOW + DAY, &text).unwrap();
            store.ingest(&post.bytes, Some(NOW)).unwrap();
        }
        for n in 1..=MAX_POSTS_PER_FEED as u64 {
            let fix = FeedPost::sign(&k, 64 + n, Correction, n, NOW, NOW + DAY, &text).unwrap();
            store.ingest(&fix.bytes, Some(NOW)).unwrap();
        }
        for n in 1..=MAX_RETRACTIONS_PER_FEED as u64 {
            let gone =
                FeedPost::sign(&k, 200 + n, Retraction, 100 + n, NOW, NOW + DAY, "").unwrap();
            store.ingest(&gone.bytes, Some(NOW)).unwrap();
        }
        let names = Names::from([(feed, Some("full".to_owned()))]);
        let bytes = encode_follow_file(&store, &names, 0, None).unwrap();
        assert!(bytes.len() <= WORST_FEED_BYTES + 64);
        assert!(bytes.len() <= MAX_FOLLOW_FILE_BYTES);
        let (restored, restored_names) =
            decode_follow_file(serde_json::from_slice(&bytes).unwrap(), 0).unwrap();
        assert_eq!(restored.export(0), store.export(0));
        assert_eq!(restored_names, names);
        assert_eq!(restored.visible(&feed).len(), MAX_POSTS_PER_FEED);
    }

    #[test]
    fn hex_input_is_strict_and_bounded() {
        assert_eq!(decode_post_hex("0a").unwrap(), vec![10]);
        assert!(decode_post_hex("AB").is_err());
        assert!(decode_post_hex("abc").is_err());
        assert!(decode_post_hex(&"0".repeat(MAX_FEED_POST_BYTES * 2 + 2)).is_err());
    }

    fn write_follow_json(dir: &Path, value: Value) {
        let bytes = serde_json::to_vec(&value).unwrap();
        write_private_file(&dir.join(FOLLOW_FILE), &bytes, MAX_FOLLOW_FILE_BYTES).unwrap();
    }

    #[test]
    fn version_one_follow_file_loads_with_zero_hops_and_age_then_saves_as_two() {
        let publisher_dir = Directory::new();
        let card = create(publisher_dir.path());
        let post = publisher(publisher_dir.path())
            .publish(Post, 0, "legacy", None, NOW)
            .unwrap();
        let d = Directory::new();
        storage::private_directory(d.path()).unwrap();
        write_follow_json(
            d.path(),
            json!({"version": 1, "feeds": [{
                "key": card.key.to_string(),
                "name": "alice",
                "floor": 0,
                "conflicts": [],
                "items": [encode_hex(&post.bytes)],
            }]}),
        );
        let mut following = Following::open(d.path(), 0).unwrap();
        assert_eq!(following.visible(&card.key).len(), 1);
        let item = &following.store.export(0)[0].items[0];
        assert_eq!((item.hops, item.age_ms), (0, 0));

        // Any change rewrites the file in version 2.
        following
            .follow(&FeedCard::new(card.key, Some("bob".into())).unwrap(), 0)
            .unwrap();
        let value: Value =
            serde_json::from_slice(&fs::read(d.path().join(FOLLOW_FILE)).unwrap()).unwrap();
        assert_eq!(value["version"], 2);
        assert_eq!(value["feeds"][0]["items"][0]["hops"], 0);
        assert_eq!(value["feeds"][0]["items"][0]["age_ms"], 0);
    }

    #[test]
    fn version_two_follow_file_round_trips_hops_and_current_age() {
        let publisher_dir = Directory::new();
        let card = create(publisher_dir.path());
        let post = publisher(publisher_dir.path())
            .publish(Post, 0, "relayed", None, NOW)
            .unwrap();
        let d = Directory::new();
        storage::private_directory(d.path()).unwrap();
        write_follow_json(
            d.path(),
            json!({"version": 2, "feeds": [{
                "key": card.key.to_string(),
                "name": "alice",
                "floor": 0,
                "conflicts": [],
                "items": [{"hex": encode_hex(&post.bytes), "hops": 2, "age_ms": 500}],
            }]}),
        );
        // Opened at monotonic 1000, the item is already 500 ms old.
        let mut following = Following::open(d.path(), 1000).unwrap();
        let item = &following.store.export(1000)[0].items[0];
        assert_eq!((item.hops, item.age_ms), (2, 500));

        // A save at monotonic 1000 writes the current age.
        following
            .follow(&FeedCard::new(card.key, Some("bob".into())).unwrap(), 1000)
            .unwrap();
        let value: Value =
            serde_json::from_slice(&fs::read(d.path().join(FOLLOW_FILE)).unwrap()).unwrap();
        assert_eq!(value["feeds"][0]["items"][0]["hops"], 2);
        assert_eq!(value["feeds"][0]["items"][0]["age_ms"], 500);

        // Known limit: every update re-reads the file, so idle time inside one process
        // is not counted. A change at 3000 still saves the age as 500.
        following
            .follow(
                &FeedCard::new(card.key, Some("carol".into())).unwrap(),
                3000,
            )
            .unwrap();
        let value: Value =
            serde_json::from_slice(&fs::read(d.path().join(FOLLOW_FILE)).unwrap()).unwrap();
        assert_eq!(value["feeds"][0]["items"][0]["age_ms"], 500);

        // Reopened at monotonic 4000, the age resumes from the saved 500 ms. Downtime is not counted.
        let reopened = Following::open(d.path(), 4000).unwrap();
        let item = &reopened.store.export(4300)[0].items[0];
        assert_eq!((item.hops, item.age_ms), (2, 800));
    }

    const HOUR: u64 = 3600 * 1000;
    /// Wall-clock time of the saves in the downtime tests.
    const SAVED: u64 = 5_000_000_000;

    /// A directory with one followed feed holding a post and, when `correction_hours`
    /// is given, a correction for it. The post lives `post_hours`. Both are saved by a
    /// node with a trusted clock at wall time `SAVED`, aged `age_ms`.
    fn saved_feed(
        post_hours: u64,
        correction_hours: Option<u64>,
        age_ms: u64,
    ) -> (Directory, FeedPublicKey) {
        let publisher_dir = Directory::new();
        let card = create(publisher_dir.path());
        let p = publisher(publisher_dir.path());
        let post = p
            .publish(Post, 0, "first", Some(post_hours * HOUR), NOW)
            .unwrap();
        let d = Directory::new();
        let mut following = Following::open(d.path(), 0).unwrap();
        following.follow(&card, 0).unwrap();
        following
            .ingest_hex(&encode_hex(&post.bytes), Some(NOW), 0)
            .unwrap();
        if let Some(hours) = correction_hours {
            let fix = p
                .publish(Correction, post.number, "fixed", Some(hours * HOUR), NOW)
                .unwrap();
            following
                .ingest_hex(&encode_hex(&fix.bytes), Some(NOW), 0)
                .unwrap();
        }
        drop(following);
        let mut follows = NodeFollows::open(d.path(), 0, None).unwrap();
        // The saved ages are `age_ms`: save at a monotonic time that long after opening.
        follows.save(age_ms, Some(SAVED)).unwrap();
        (d, card.key)
    }

    fn ages(follows: &NodeFollows, mono_ms: u64) -> Vec<u64> {
        follows
            .store
            .export(mono_ms)
            .iter()
            .flat_map(|feed| feed.items.iter().map(|item| item.age_ms))
            .collect()
    }

    fn saved_at(dir: &Path) -> Option<u64> {
        let value: Value =
            serde_json::from_slice(&fs::read(dir.join(FOLLOW_FILE)).unwrap()).unwrap();
        value.get("saved_at_ms").map(|v| v.as_u64().unwrap())
    }

    #[test]
    fn a_trusted_clock_node_adds_its_downtime_to_item_age() {
        let (d, _) = saved_feed(24, None, 1000);
        assert_eq!(saved_at(d.path()), Some(SAVED));
        // Opened 90 s after the save: the item was 1 s old when saved and is now 91 s old.
        let reopened = NodeFollows::open(d.path(), 0, Some(SAVED + 90_000)).unwrap();
        assert_eq!(ages(&reopened, 0), vec![91_000]);
        // The age keeps growing from there with the node's own timer.
        assert_eq!(ages(&reopened, 4_000), vec![95_000]);
    }

    #[test]
    fn a_file_without_a_save_time_loads_with_its_saved_age() {
        let publisher_dir = Directory::new();
        let card = create(publisher_dir.path());
        let post = publisher(publisher_dir.path())
            .publish(Post, 0, "old file", None, NOW)
            .unwrap();
        let d = Directory::new();
        storage::private_directory(d.path()).unwrap();
        write_follow_json(
            d.path(),
            json!({"version": 2, "feeds": [{
                "key": card.key.to_string(),
                "floor": 0,
                "conflicts": [],
                "items": [{"hex": encode_hex(&post.bytes), "hops": 2, "age_ms": 500}],
            }]}),
        );
        // Even a node with a trusted clock has nothing to measure the downtime from.
        let follows = NodeFollows::open(d.path(), 0, Some(SAVED)).unwrap();
        assert_eq!(ages(&follows, 0), vec![500]);
    }

    #[test]
    fn a_clock_that_went_backwards_adds_nothing() {
        let (d, _) = saved_feed(24, None, 1000);
        let reopened = NodeFollows::open(d.path(), 0, Some(SAVED - 3_600_000)).unwrap();
        assert_eq!(ages(&reopened, 0), vec![1000]);
        let same = NodeFollows::open(d.path(), 0, Some(SAVED)).unwrap();
        assert_eq!(ages(&same, 0), vec![1000]);
    }

    #[test]
    fn a_clockless_node_neither_writes_nor_uses_the_save_time() {
        let (d, _) = saved_feed(24, None, 1000);
        // The file has a save time, but a node without a trusted clock ignores it.
        let mut follows = NodeFollows::open(d.path(), 0, None).unwrap();
        assert_eq!(ages(&follows, 0), vec![1000]);
        // Its own save drops the field.
        follows.save(0, None).unwrap();
        assert_eq!(saved_at(d.path()), None);
        let value: Value =
            serde_json::from_slice(&fs::read(d.path().join(FOLLOW_FILE)).unwrap()).unwrap();
        assert!(value.get("saved_at_ms").is_none());
    }

    #[test]
    fn a_trusted_save_writes_the_time_with_the_ages_and_a_reopen_continues_from_them() {
        let (d, _) = saved_feed(24, None, 0);
        let mut follows = NodeFollows::open(d.path(), 0, None).unwrap();
        // Saved at node time 2 s (age 2 s) and wall time SAVED + 10 s.
        follows.save(2_000, Some(SAVED + 10_000)).unwrap();
        assert_eq!(saved_at(d.path()), Some(SAVED + 10_000));
        let reopened = NodeFollows::open(d.path(), 0, Some(SAVED + 15_000)).unwrap();
        assert_eq!(ages(&reopened, 0), vec![7_000]);
    }

    #[test]
    fn downtime_that_expires_items_drops_them_and_the_file_still_opens() {
        // The post lives 1 hour; its correction lives 7 days. After 2 hours off, the post
        // is gone, and its correction goes with it instead of failing the whole file.
        let (d, key) = saved_feed(1, Some(24 * 7), 1000);
        let reopened = NodeFollows::open(d.path(), 0, Some(SAVED + 2 * HOUR)).unwrap();
        assert!(reopened.store.followed().contains(&key));
        assert!(ages(&reopened, 0).is_empty());
        assert!(reopened.store.visible(&key).is_empty());
        // Like any expired post, its number stays refused.
        assert!(reopened.store.export(0)[0].floor >= 1);

        // The post lives 7 days; its correction 1 hour. After 2 hours the post stays and
        // shows its original text again.
        let (d, key) = saved_feed(24 * 7, Some(1), 1000);
        let before = NodeFollows::open(d.path(), 0, Some(SAVED)).unwrap();
        assert_eq!(before.store.visible(&key)[0].text, "fixed");
        let reopened = NodeFollows::open(d.path(), 0, Some(SAVED + 2 * HOUR)).unwrap();
        let shown = reopened.store.visible(&key);
        assert_eq!((shown.len(), shown[0].text.as_str()), (1, "first"));
        assert!(!shown[0].corrected);
        // The saved result opens again.
        let mut reopened = reopened;
        reopened.save(0, Some(SAVED + 2 * HOUR)).unwrap();
        NodeFollows::open(d.path(), 0, Some(SAVED + 2 * HOUR)).unwrap();
    }

    #[test]
    fn the_added_downtime_is_capped_at_the_longest_lifetime() {
        assert_eq!(downtime_ms(10, 5), 0);
        assert_eq!(downtime_ms(0, 1_000), 1_000);
        assert_eq!(downtime_ms(0, u64::MAX), MAX_LIFETIME_MS);
        let (d, _) = saved_feed(24 * 7, None, 0);
        // A year off: everything is expired, and the open still succeeds.
        let reopened = NodeFollows::open(d.path(), 0, Some(SAVED + 365 * DAY)).unwrap();
        assert!(ages(&reopened, 0).is_empty());
        let reopened = NodeFollows::open(d.path(), 0, Some(u64::MAX)).unwrap();
        assert!(ages(&reopened, 0).is_empty());
    }

    #[test]
    fn file_mode_keeps_the_save_time_and_does_not_count_downtime() {
        let (d, key) = saved_feed(24, None, 1000);
        let mut following = Following::open(d.path(), 0).unwrap();
        following
            .follow(&FeedCard::new(key, Some("renamed".into())).unwrap(), 0)
            .unwrap();
        assert_eq!(saved_at(d.path()), Some(SAVED));
        let value: Value =
            serde_json::from_slice(&fs::read(d.path().join(FOLLOW_FILE)).unwrap()).unwrap();
        assert_eq!(value["feeds"][0]["items"][0]["age_ms"], 1000);
        // A node that opens the file afterwards still counts the time since the original save.
        let node = NodeFollows::open(d.path(), 0, Some(SAVED + 60_000)).unwrap();
        assert_eq!(ages(&node, 0), vec![61_000]);
    }

    #[test]
    fn follow_file_rejects_unknown_versions_and_bad_v2_items() {
        let publisher_dir = Directory::new();
        let card = create(publisher_dir.path());
        let post = publisher(publisher_dir.path())
            .publish(Post, 0, "x", None, NOW)
            .unwrap();
        let hex = encode_hex(&post.bytes);
        let d = Directory::new();
        storage::private_directory(d.path()).unwrap();
        let with_items = |items: Value| {
            json!({"version": 2, "feeds": [{
                "key": card.key.to_string(),
                "floor": 0,
                "conflicts": [],
                "items": items,
            }]})
        };
        let rejected = |value: Value| {
            write_follow_json(d.path(), value);
            Following::open(d.path(), 0).is_err()
        };
        assert!(rejected(json!({"version": 3, "feeds": []})));
        assert!(rejected(json!({"feeds": []})));
        // A publisher's own post stores its reach, which may be 3; larger values are refused.
        assert!(rejected(with_items(
            json!([{"hex": hex, "hops": 4, "age_ms": 0}])
        )));
        assert!(!rejected(with_items(
            json!([{"hex": hex, "hops": 3, "age_ms": 0}])
        )));
        assert!(rejected(with_items(
            json!([{"hex": hex, "hops": 0, "age_ms": DEFAULT_POST_LIFETIME_MS}])
        )));
        assert!(rejected(with_items(json!([{"hex": hex, "age_ms": 0}]))));
        assert!(rejected(with_items(
            json!([{"hex": hex, "hops": 0, "age_ms": 0, "extra": 1}])
        )));
        assert!(
            rejected(with_items(json!([hex]))),
            "a bare string is version 1 only"
        );
        write_follow_json(
            d.path(),
            with_items(json!([{"hex": hex, "hops": 2, "age_ms": 0}])),
        );
        assert!(Following::open(d.path(), 0).is_ok());
    }

    #[test]
    fn process_mono_clock_never_goes_backwards() {
        let first = process_mono_ms();
        assert!(process_mono_ms() >= first);
    }
}
