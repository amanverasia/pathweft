//! Per-chat extras for replies and reactions (0.3.23, step R3; design section 5 "Storage").
//! One private file per chat (`<dir>/personal-<contact>.json` or `group-<group>.json`, written
//! like the history files) holding, with no message text anywhere in it: the reply links (one
//! per message), the reactions (the highest `n` per person per message wins; a removal keeps a
//! tombstone row so a late older change cannot undo it), and the owner's own unconfirmed
//! reaction sends (`pending`, at most one per target message). The owner and the chat are
//! checked on load. A damaged, foreign or unreadable file never stops the node or a chat
//! deletion: at open it is moved aside to one fixed `.damaged` name per chat (replaced each
//! time, never followed if it is a symlink) and the chat starts fresh. The one exception is a
//! file whose version is not the present one: it stays untouched, the chat reads empty, and
//! its saves fail, so no confirmation goes out for something that was not kept.
//!
//! The caps are sized so that every cap full together still fits `MAX_FILE_BYTES` (a test
//! fills them all and checks nothing is dropped). Saves never run on an async worker and never
//! hold a node lock: `save` marks the chat dirty and a task writes one merged snapshot on a
//! blocking thread after a 1 s debounce (later saves in the window fold into it);
//! `save_blocking` is the same write for callers already on a blocking thread (startup, chat
//! deletion). Writes to one chat are serialized by a per-chat lock (the shared temporary file
//! name must never have two writers). As a last guard only, a snapshot that still does not fit
//! is pruned oldest-first: reaction rows (never a young tombstone before an older reaction),
//! then pending sends, then links — never the newest row of any kind.

use crate::storage;
use anyhow::{Context, Result, ensure};
use pathweft_core::NodeId;
use serde::{Deserialize, Serialize, de};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;
use uuid::Uuid;

pub(crate) const MAX_FILE_BYTES: usize = 256 * 1024;
/// Reply links kept per chat; the oldest give way (the design's estimate: 256 links).
pub(crate) const MAX_LINKS: usize = 256;
/// Reaction rows per chat, tombstones included; the oldest rows drop first (see
/// `eviction_order`: a young tombstone is never dropped before an older live reaction).
pub(crate) const MAX_REACTIONS: usize = 768;
/// Own unconfirmed reaction sends kept per chat: at most one per target message, at most
/// one group of members (24) waiting on each.
pub(crate) const MAX_PENDING: usize = 24;
/// Recipients one pending send can wait for: a group's members at most (24).
pub(crate) const MAX_AWAITING: usize = 24;
/// How long a removal tombstone is protected from cap eviction (7 days, in milliseconds).
const TOMBSTONE_GRACE_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const VERSION: u8 = storage::version::CHAT_EXTRAS;
/// Saves to one chat merge when they come within this window.
const MERGE_WINDOW: Duration = Duration::from_secs(1);

/// Which chat a file belongs to. The file name carries the same pair, checked on load.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ChatId {
    Personal { id: NodeId },
    Group { id: NodeId },
}

impl ChatId {
    pub(crate) fn personal(contact: NodeId) -> Self {
        Self::Personal { id: contact }
    }

    pub(crate) fn group(group: NodeId) -> Self {
        Self::Group { id: group }
    }

    pub(crate) fn id(self) -> NodeId {
        match self {
            Self::Personal { id } | Self::Group { id } => id,
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Personal { .. } => "personal-",
            Self::Group { .. } => "group-",
        }
    }

    fn from_file_name(name: &str) -> Option<Self> {
        let (kind, rest) = name.split_once('-')?;
        let (chat, tail) = rest.split_once(".json")?;
        if !tail.is_empty() {
            return None;
        }
        let id: NodeId = chat.parse().ok()?;
        Some(match kind {
            "personal" => Self::Personal { id },
            "group" => Self::Group { id },
            _ => return None,
        })
    }

    /// The chat of a moved-aside copy (`<chat>.json.damaged`), which may be all that is
    /// left of it.
    fn from_aside_name(name: &str) -> Option<Self> {
        let base = name.strip_suffix(".json.damaged")?;
        Self::from_file_name(&format!("{base}.json"))
    }
}

/// One message of a chat: a personal inner id, or a signed group message id (64 lowercase hex).
/// Written as its plain string form, so the JSON stays short.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum TargetId {
    Personal(Uuid),
    Group([u8; 32]),
}

impl TargetId {
    pub(crate) fn personal(id: Uuid) -> Self {
        Self::Personal(id)
    }

    // Used by the group steps (G1/G2) or tests only; the one-to-one paths above use the rest.
    #[allow(dead_code)]
    pub(crate) fn group(id: [u8; 32]) -> Self {
        Self::Group(id)
    }

    fn validate(self) -> Result<()> {
        match self {
            Self::Personal(id) => ensure!(!id.is_nil(), "nil target message id"),
            Self::Group(bytes) => ensure!(bytes != [0; 32], "nil target message id"),
        }
        Ok(())
    }

    fn fits(self, chat: ChatId) -> bool {
        matches!(
            (chat, self),
            (ChatId::Personal { .. }, Self::Personal(_)) | (ChatId::Group { .. }, Self::Group(_))
        )
    }
}

impl Serialize for TargetId {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Personal(id) => serializer.serialize_str(&id.to_string()),
            Self::Group(bytes) => serializer.serialize_str(&hex::encode(bytes)),
        }
    }
}

impl<'de> Deserialize<'de> for TargetId {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() == 36 {
            return Uuid::parse_str(&text)
                .map(Self::Personal)
                .map_err(de::Error::custom);
        }
        if text.len() == 64
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            let mut out = [0_u8; 32];
            hex::decode_to_slice(&text, &mut out).map_err(de::Error::custom)?;
            return Ok(Self::Group(out));
        }
        Err(de::Error::custom("invalid target message id"))
    }
}

/// The link of one reply: `message` answers `to`; `mine` (personal only) says the original was
/// written by the replier, so the receiver looks in its outbox rather than its inbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LinkRow {
    pub message: TargetId,
    pub to: TargetId,
    pub mine: bool,
    /// Whose message this link belongs to: true for one this phone sent. A link is only shown
    /// on a message of that side, and a contact's text under the id of a sent message can
    /// never touch the sent message's link.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
    /// Own links only: the link travelled in the first sealed envelope. Only then may the
    /// text be sealed again without it when no receipt comes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sealed: bool,
}

/// One person's reaction to one message. `emoji` 0 is a removal tombstone: kept so a late
/// older change (smaller `n`) cannot bring the reaction back. `at_ms` is when the change was
/// kept; cap eviction uses it (young tombstones are protected for `TOMBSTONE_GRACE_MS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReactionRow {
    pub target: TargetId,
    pub reactor: NodeId,
    pub emoji: u8,
    pub n: u32,
    pub at_ms: u64,
}

/// The owner's own reaction change not yet confirmed by every recipient. `next_ms` is when it
/// is next due to be sent; `tries` counts the sends made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingRow {
    pub id: Uuid,
    pub target: TargetId,
    pub emoji: u8,
    pub n: u32,
    pub awaiting: Vec<NodeId>,
    pub first_ms: u64,
    pub next_ms: u64,
    pub tries: u32,
}

/// Everything one chat's file holds.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) struct ChatData {
    pub links: Vec<LinkRow>,
    pub reactions: Vec<ReactionRow>,
    pub pending: Vec<PendingRow>,
}

impl ChatData {
    fn is_empty(&self) -> bool {
        self.links.is_empty() && self.reactions.is_empty() && self.pending.is_empty()
    }
}

/// Remove a file, symlink or empty directory at `path` without following it, whatever its
/// permissions or size. Missing is fine. Returns whether nothing is left at `path` — a
/// non-empty directory or a failed unlink reports `false` instead of stopping the caller.
/// Chat deletion uses this so a damaged extras file can never stop it.
fn remove_any(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            let _ = fs::remove_dir(path);
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
    if let Some(parent) = path.parent()
        && let Ok(folder) = fs::File::open(parent)
    {
        let _ = folder.sync_all();
    }
    fs::symlink_metadata(path).is_err()
}

/// Only the version, read before anything else: a file from an unknown version must be left
/// untouched even if its shape no longer matches `Document`.
#[derive(Deserialize)]
struct VersionProbe {
    version: u8,
}

/// Whether the file at `path` has a version other than the present one, read directly so that
/// wrong permissions cannot hide it (such a file stays untouched even then). A symlink is
/// never followed and never counts as a version mismatch.
fn probe_other_version(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return false;
    }
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return false;
    }
    serde_json::from_slice::<VersionProbe>(&bytes).is_ok_and(|probe| probe.version != VERSION)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    owner: NodeId,
    chat: ChatId,
    links: Vec<LinkRow>,
    reactions: Vec<ReactionRow>,
    pending: Vec<PendingRow>,
}

/// What applying a reaction did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReactionOutcome {
    /// Stored (a change, or a removal).
    Applied,
    /// A change with this `n` (or a newer one) was already kept; nothing changed.
    Stale,
}

#[derive(Default)]
struct Inner {
    chats: BTreeMap<ChatId, ChatData>,
    /// Chats whose file stays untouched because it could not be moved aside, or because its
    /// version is not the present one. Their saves fail (see `blocked_error`).
    blocked: HashSet<ChatId>,
    dirty: HashSet<ChatId>,
    scheduled: HashSet<ChatId>,
    /// Bumped by a forget (an in-flight write checks it just before its rename, so a
    /// forgotten chat cannot come back; anything waiting on that chat's save ends too).
    generation: BTreeMap<ChatId, u64>,
    /// The last scheduled write's failure, until the next `save` asks again. `save_and_wait`
    /// returns it instead of waiting for a save that will never land.
    failed: HashMap<ChatId, String>,
    dirty_since: BTreeMap<ChatId, std::time::Instant>,
}

pub(crate) struct ChatExtras {
    directory: PathBuf,
    owner: NodeId,
    /// The directory itself could not be opened, so every save fails and reads are empty.
    /// Kept as a store (not an error) so extras can never stop the node starting.
    unavailable: bool,
    inner: Mutex<Inner>,
    /// One lock per chat around its writes: the temporary file name beside a chat file is
    /// fixed, so two writers must never share it.
    write_locks: Mutex<HashMap<ChatId, Arc<std::sync::Mutex<()>>>>,
    wake: Notify,
    #[cfg(test)]
    writes: std::sync::atomic::AtomicU64,
}

impl ChatExtras {
    /// The directory under the control socket (`<control>.chat-extras`).
    pub(crate) fn directory_for(control: &Path) -> Result<PathBuf> {
        storage::state_path(control, ".chat-extras")
    }

    /// Open the store. Never fails for a chat file gone wrong: a file that does not validate
    /// for this owner and chat (damaged, another chat's or owner's, unreadable, a symlink) is
    /// moved aside to its one fixed `.damaged` name and the chat starts fresh; a file whose
    /// version is not the present one stays untouched and its chat is `blocked` (saves fail).
    /// Only when the
    /// directory itself cannot be opened does the store come back unavailable (empty reads,
    /// failing saves) — extras must never stop the node starting.
    pub(crate) fn open(directory: PathBuf, owner: NodeId) -> Result<Arc<Self>> {
        let mut unavailable = storage::private_directory(&directory).is_err();
        let mut entries: Vec<fs::DirEntry> = Vec::new();
        if !unavailable {
            match fs::read_dir(&directory) {
                Ok(read) => entries = read.flatten().collect(),
                Err(_) => unavailable = true,
            }
        }
        let store = Arc::new(Self {
            directory,
            owner,
            unavailable,
            inner: Mutex::new(Inner::default()),
            write_locks: Mutex::new(HashMap::new()),
            wake: Notify::new(),
            #[cfg(test)]
            writes: std::sync::atomic::AtomicU64::new(0),
        });
        if unavailable {
            return Ok(store);
        }
        let mut loaded = Inner::default();
        for entry in entries {
            let Some(chat) = entry.file_name().to_str().and_then(ChatId::from_file_name) else {
                continue;
            };
            let path = store.path(chat);
            // A crash can leave an unfinished copy beside the file, also before its first
            // save. Remove it without following it, whatever it is; a leftover that cannot
            // be removed makes the next write fail honestly, recorded as a save failure.
            remove_any(&storage::temporary_path(&path, owner));
            if fs::symlink_metadata(&path).is_err() {
                continue;
            }
            // An unknown version's file stays exactly as it is.
            if probe_other_version(&path) {
                loaded.blocked.insert(chat);
                continue;
            }
            match store.load(&path, chat) {
                Ok(data) => {
                    loaded.chats.insert(chat, data);
                }
                Err(_) => {
                    if !store.move_aside(chat, &path) {
                        loaded.blocked.insert(chat);
                    }
                }
            }
        }
        *store.inner.lock().unwrap() = loaded;
        Ok(store)
    }

    /// Move one bad file aside to its one fixed name, replacing the previous aside copy.
    /// Renaming never follows the file, symlink or not. Returns false when the move failed
    /// (the caller then blocks the chat instead, leaving the file untouched).
    fn move_aside(&self, chat: ChatId, path: &Path) -> bool {
        fs::rename(path, self.aside_path(chat)).is_ok()
    }

    fn aside_path(&self, chat: ChatId) -> PathBuf {
        self.directory
            .join(format!("{}{}.json.damaged", chat.prefix(), chat.id()))
    }

    /// The error every save of a `blocked` or unavailable chat returns.
    fn blocked_error(&self, chat: ChatId) -> Option<anyhow::Error> {
        if self.unavailable {
            return Some(anyhow::anyhow!("chat extras directory is unavailable"));
        }
        self.inner.lock().unwrap().blocked.contains(&chat).then(|| {
            anyhow::anyhow!("chat extras file was not kept (unknown version or unmovable)")
        })
    }

    fn load(&self, path: &Path, chat: ChatId) -> Result<ChatData> {
        let document: Document =
            storage::read_private_json(path, MAX_FILE_BYTES)?.context("read chat extras")?;
        ensure!(document.version == VERSION, "chat extras version mismatch");
        ensure!(document.owner == self.owner, "{}", storage::OLDER_IDENTITY);
        ensure!(document.chat == chat, "chat extras belong to another chat");
        let data = ChatData {
            links: document.links,
            reactions: document.reactions,
            pending: document.pending,
        };
        validate_chat(chat, &data)?;
        Ok(data)
    }

    fn path(&self, chat: ChatId) -> PathBuf {
        self.directory
            .join(format!("{}{}.json", chat.prefix(), chat.id()))
    }

    /// Whether this chat's file stays untouched and its saves fail: its version is not the
    /// present one, or a bad file could not be moved aside at open.
    pub(crate) fn blocked(&self, chat: ChatId) -> bool {
        self.inner.lock().unwrap().blocked.contains(&chat)
    }

    /// Forget the files of groups the node no longer knows (forgotten while the node was
    /// stopped, so the crash between the group forget and the extras forget left them):
    /// their extras files and aside copies go, so they cannot linger forever. Groups only:
    /// personal chats are covered by the saved chat-deletion record, and a contact taken
    /// out of a desktop config keeps their messages — their extras must stay too, so an
    /// empty known set never deletes a personal file. Runs at startup, on the caller's
    /// (blocking) thread.
    pub(crate) fn reconcile(&self, known_groups: &HashSet<NodeId>) {
        let mut present: HashSet<NodeId> = HashSet::new();
        if let Ok(entries) = fs::read_dir(&self.directory) {
            for entry in entries.flatten() {
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                // A `.damaged` copy may be all that remains (no `.json` beside it).
                if let Some(ChatId::Group { id }) =
                    ChatId::from_file_name(&name).or_else(|| ChatId::from_aside_name(&name))
                {
                    present.insert(id);
                }
            }
        }
        {
            let inner = self.inner.lock().unwrap();
            present.extend(inner.chats.keys().filter_map(|chat| match chat {
                ChatId::Group { id } => Some(*id),
                ChatId::Personal { .. } => None,
            }));
            present.extend(inner.blocked.iter().filter_map(|chat| match chat {
                ChatId::Group { id } => Some(*id),
                ChatId::Personal { .. } => None,
            }));
        }
        for group in present {
            if !known_groups.contains(&group) {
                let _ = self.forget_blocking(ChatId::group(group));
            }
        }
    }

    /// A snapshot of one chat (empty when it has no file, or its file is blocked).
    pub(crate) fn data(&self, chat: ChatId) -> ChatData {
        self.inner
            .lock()
            .unwrap()
            .chats
            .get(&chat)
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn chats(&self) -> Vec<ChatId> {
        self.inner.lock().unwrap().chats.keys().copied().collect()
    }

    /// Read one chat under the lock without copying it (lookups borrow; only the small
    /// result they build is owned).
    fn read<R>(&self, chat: ChatId, read: impl FnOnce(&ChatData) -> R) -> R {
        let inner = self.inner.lock().unwrap();
        match inner.chats.get(&chat) {
            Some(data) => read(data),
            None => read(&ChatData::default()),
        }
    }

    fn with<R>(&self, chat: ChatId, change: impl FnOnce(&mut ChatData) -> Result<R>) -> Result<R> {
        let mut inner = self.inner.lock().unwrap();
        // A blocked chat still changes in memory (this session shows the change); its saves
        // fail below, so the blocked file is never overwritten.
        let data = inner.chats.entry(chat).or_default();
        let result = change(data)?;
        if data.is_empty() {
            inner.chats.remove(&chat);
        }
        inner.dirty.insert(chat);
        inner.dirty_since.insert(chat, std::time::Instant::now());
        Ok(result)
    }

    // -- reply links -----------------------------------------------------------------------------

    /// Save the link of one reply. A received link is kept as first saved; an own one is
    /// replaced. Returns whether anything changed.
    pub(crate) fn set_reply(&self, chat: ChatId, link: LinkRow) -> Result<bool> {
        validate_link(chat, &link)?;
        self.with(chat, |data| {
            if let Some(old) = data
                .links
                .iter_mut()
                .find(|row| row.message == link.message && row.own == link.own)
            {
                if !link.own {
                    return Ok(false);
                }
                let changed = *old != link;
                *old = link;
                return Ok(changed);
            }
            if data.links.len() >= MAX_LINKS {
                data.links.remove(0);
            }
            data.links.push(link);
            Ok(true)
        })
    }

    /// Whether the sent message left with its reply link inside.
    pub(crate) fn own_link_sealed(&self, chat: ChatId, message: TargetId) -> bool {
        self.read(chat, |data| {
            data.links
                .iter()
                .any(|row| row.message == message && row.own && row.sealed)
        })
    }

    // Used by the group steps (G1/G2) or tests only; the one-to-one paths above use the rest.
    #[allow(dead_code)]
    pub(crate) fn reply_of(&self, chat: ChatId, message: TargetId) -> Option<LinkRow> {
        self.read(chat, |data| {
            data.links
                .iter()
                .find(|row| row.message == message)
                .copied()
        })
    }

    /// The messages that answer `target`, in the order their links were saved.
    // Used by the group steps (G1/G2) or tests only; the one-to-one paths above use the rest.
    #[allow(dead_code)]
    pub(crate) fn replies_to(&self, chat: ChatId, target: TargetId) -> Vec<TargetId> {
        self.read(chat, |data| {
            data.links
                .iter()
                .filter(|row| row.to == target)
                .map(|row| row.message)
                .collect()
        })
    }

    // -- reactions --------------------------------------------------------------------------------

    /// Keep a reaction change only when its `n` beats the one already kept for this person and
    /// message. A removal (emoji 0) is kept as a tombstone row.
    pub(crate) fn apply_reaction(
        &self,
        chat: ChatId,
        target: TargetId,
        reactor: NodeId,
        emoji: u8,
        n: u32,
    ) -> Result<ReactionOutcome> {
        target.validate()?;
        ensure!(
            target.fits(chat),
            "reaction target is for another kind of chat"
        );
        ensure!(emoji <= 6, "invalid emoji");
        let now_ms = crate::outbox::now_ms().unwrap_or(0);
        self.with(chat, |data| {
            if let Some(row) = data
                .reactions
                .iter_mut()
                .find(|row| row.target == target && row.reactor == reactor)
            {
                if n <= row.n {
                    return Ok(ReactionOutcome::Stale);
                }
                row.emoji = emoji;
                row.n = n;
                row.at_ms = now_ms;
                return Ok(ReactionOutcome::Applied);
            }
            if data.reactions.len() >= MAX_REACTIONS {
                drop_for_cap(data, now_ms);
            }
            data.reactions.push(ReactionRow {
                target,
                reactor,
                emoji,
                n,
                at_ms: now_ms,
            });
            Ok(ReactionOutcome::Applied)
        })
    }

    /// The reactions on one message that a screen shows (removals excluded).
    pub(crate) fn reactions_for(&self, chat: ChatId, target: TargetId) -> Vec<ReactionRow> {
        self.read(chat, |data| {
            data.reactions
                .iter()
                .filter(|row| row.target == target && row.emoji > 0)
                .copied()
                .collect()
        })
    }

    /// Emoji number → who reacted with it (removals excluded), for counts and details.
    // Used by the group steps (G1/G2) or tests only; the one-to-one paths above use the rest.
    #[allow(dead_code)]
    pub(crate) fn reaction_counts(
        &self,
        chat: ChatId,
        target: TargetId,
    ) -> BTreeMap<u8, Vec<NodeId>> {
        self.reactions_for(chat, target)
            .into_iter()
            .fold(BTreeMap::new(), |mut counts, row| {
                counts.entry(row.emoji).or_default().push(row.reactor);
                counts
            })
    }

    pub(crate) fn reaction_of(
        &self,
        chat: ChatId,
        target: TargetId,
        reactor: NodeId,
    ) -> Option<ReactionRow> {
        self.read(chat, |data| {
            data.reactions
                .iter()
                .find(|row| row.target == target && row.reactor == reactor)
                .copied()
        })
    }

    // -- own unconfirmed sends ----------------------------------------------------------------------

    /// Record an own reaction change that still has to reach `awaiting`. There is at most
    /// one pending row per target message: a newer change (`n` beats the row's) replaces
    /// it wholesale, its awaiting set starting anew — confirmations of the older change do
    /// not count for the newer one. An older or equal change is ignored.
    pub(crate) fn add_pending(&self, chat: ChatId, row: PendingRow) -> Result<()> {
        validate_pending(chat, &row)?;
        self.with(chat, |data| {
            if let Some(old) = data.pending.iter_mut().find(|old| old.target == row.target) {
                if row.n > old.n {
                    *old = row;
                }
                return Ok(());
            }
            if data.pending.len() >= MAX_PENDING {
                let oldest = data
                    .pending
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, row)| row.first_ms)
                    .map(|(index, _)| index);
                if let Some(index) = oldest {
                    data.pending.remove(index);
                }
            }
            data.pending.push(row);
            Ok(())
        })
    }

    pub(crate) fn pending(&self, chat: ChatId) -> Vec<PendingRow> {
        self.read(chat, |data| data.pending.clone())
    }

    /// Pending sends due at `now_ms`, oldest first.
    pub(crate) fn pending_due(&self, chat: ChatId, now_ms: u64) -> Vec<PendingRow> {
        self.read(chat, |data| {
            let mut due: Vec<_> = data
                .pending
                .iter()
                .filter(|row| row.next_ms <= now_ms && !row.awaiting.is_empty())
                .cloned()
                .collect();
            due.sort_by_key(|row| (row.next_ms, row.first_ms));
            due
        })
    }

    /// One recipient confirmed one pending send. Returns true when nobody is left to confirm.
    pub(crate) fn confirm_pending(&self, chat: ChatId, id: Uuid, recipient: NodeId) -> bool {
        let changed = self.with(chat, |data| {
            let Some(index) = data.pending.iter().position(|row| row.id == id) else {
                return Ok(false);
            };
            let row = &mut data.pending[index];
            let before = row.awaiting.len();
            row.awaiting.retain(|peer| *peer != recipient);
            if row.awaiting.len() == before {
                return Ok(false);
            }
            if row.awaiting.is_empty() {
                data.pending.remove(index);
                return Ok(true);
            }
            Ok(false)
        });
        matches!(changed, Ok(true))
    }

    /// Record that a pending send was made again: it is next due at `next_ms`.
    pub(crate) fn mark_pending_sent(&self, chat: ChatId, id: Uuid, next_ms: u64) -> bool {
        matches!(
            self.with(chat, |data| {
                match data.pending.iter_mut().find(|row| row.id == id) {
                    Some(row) => {
                        row.next_ms = next_ms;
                        row.tries = row.tries.saturating_add(1);
                        Ok(true)
                    }
                    None => Ok(false),
                }
            }),
            Ok(true)
        )
    }

    /// Drop pending sends older than `ttl_ms` (the 7-day end of the resend schedule).
    pub(crate) fn drop_pending_expired(&self, chat: ChatId, now_ms: u64, ttl_ms: u64) -> usize {
        self.with(chat, |data| {
            let before = data.pending.len();
            data.pending
                .retain(|row| now_ms.saturating_sub(row.first_ms) < ttl_ms);
            Ok(before - data.pending.len())
        })
        .unwrap_or(0)
    }

    // -- whole-message and whole-chat removal --------------------------------------------------------

    /// A message is gone (retracted, or its chat was emptied of it): its link, its reactions
    /// and any pending send for it go too. Returns how many rows went.
    // Used by the group steps (G1/G2) or tests only; the one-to-one paths above use the rest.
    #[allow(dead_code)]
    pub(crate) fn forget_target(&self, chat: ChatId, target: TargetId) -> usize {
        self.with(chat, |data| {
            let before = data.links.len() + data.reactions.len() + data.pending.len();
            data.links.retain(|row| row.message != target);
            data.reactions.retain(|row| row.target != target);
            data.pending.retain(|row| row.target != target);
            Ok(before - (data.links.len() + data.reactions.len() + data.pending.len()))
        })
        .unwrap_or(0)
    }

    /// Keep only what is about `kept` messages (the newest few hundred a chat still holds):
    /// reactions live only on messages still kept, and their links and pending sends with them.
    // Used by the group steps (G1/G2) or tests only; the one-to-one paths above use the rest.
    #[allow(dead_code)]
    pub(crate) fn prune(&self, chat: ChatId, kept: &[TargetId]) {
        let kept: HashSet<TargetId> = kept.iter().copied().collect();
        let _ = self.with(chat, |data| {
            data.links.retain(|row| kept.contains(&row.message));
            data.reactions.retain(|row| kept.contains(&row.target));
            data.pending.retain(|row| kept.contains(&row.target));
            Ok(())
        });
    }

    /// This chat's write lock. Lock order everywhere is this lock, then `inner`; nothing
    /// async ever waits on the write lock (only blocking threads enter `write` and
    /// `forget_blocking`, and `forget` wraps the latter in `spawn_blocking`).
    fn write_lock(&self, chat: ChatId) -> Arc<std::sync::Mutex<()>> {
        let mut locks = self.write_locks.lock().unwrap();
        Arc::clone(
            locks
                .entry(chat)
                .or_insert_with(|| Arc::new(std::sync::Mutex::new(()))),
        )
    }

    /// Forget a chat and delete its file (and its moved-aside `.damaged` copy),
    /// synchronously. For callers already on a blocking thread (personal chat deletion,
    /// whose saved deletion record makes a crash finish the job). Takes the chat's write
    /// lock first, so no write is in flight while the files are removed and none can land
    /// afterwards; the generation bump (under `inner`, next in the lock order) also ends
    /// anything waiting on a save of this chat. Removal never follows a symlink and never
    /// fails on a damaged, oversized or wrongly-permissioned extras file: a broken extras
    /// file must never stop a chat deletion or the node's start.
    ///
    /// Returns whether everything is actually gone. `Ok(false)` means something was left
    /// behind (a non-empty directory in the file's place, a failed unlink): the caller
    /// decides what that means (personal deletion keeps its saved record and retries at
    /// the next start; a forgotten group is reconciled away at open).
    pub(crate) fn forget_blocking(&self, chat: ChatId) -> Result<bool> {
        let write_lock = self.write_lock(chat);
        let _write_guard = write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let mut inner = self.inner.lock().unwrap();
            inner.chats.remove(&chat);
            inner.blocked.remove(&chat);
            inner.dirty.remove(&chat);
            inner.failed.remove(&chat);
            inner.dirty_since.remove(&chat);
            *inner.generation.entry(chat).or_default() += 1;
        }
        self.wake.notify_waiters();
        let main_gone = remove_any(&self.path(chat));
        let aside_gone = remove_any(&self.aside_path(chat));
        let temporary_gone = remove_any(&storage::temporary_path(&self.path(chat), self.owner));
        Ok(main_gone && aside_gone && temporary_gone)
    }

    /// Forget a chat and delete its file on a blocking thread; no lock is held across the
    /// await. Returns whether everything is actually gone (see `forget_blocking`).
    pub(crate) async fn forget(self: &Arc<Self>, chat: ChatId) -> Result<bool> {
        let store = Arc::clone(self);
        tokio::task::spawn_blocking(move || store.forget_blocking(chat)).await?
    }

    // -- saves --------------------------------------------------------------------------------------

    /// Write one chat now, on the caller's thread. For callers already on a blocking thread
    /// (startup, deletion); async callers use `save`/`save_and_wait`. A blocked chat's file
    /// is preserved: nothing is written and the error is returned. No store lock is held
    /// across the write (only this chat's own write lock, which serializes its writers).
    // Used by the group steps (G1/G2) or tests only; the one-to-one paths above use the rest.
    #[allow(dead_code)]
    pub(crate) fn save_blocking(&self, chat: ChatId) -> Result<()> {
        if let Some(error) = self.blocked_error(chat) {
            return Err(error);
        }
        let (data, generation, since) = {
            let inner = self.inner.lock().unwrap();
            let data = inner.chats.get(&chat).cloned().unwrap_or_default();
            (
                data,
                inner.generation.get(&chat).copied().unwrap_or(0),
                inner.dirty_since.get(&chat).copied(),
            )
        };
        self.write(chat, data, generation, since)
    }

    fn write(
        &self,
        chat: ChatId,
        mut data: ChatData,
        generation: u64,
        since: Option<std::time::Instant>,
    ) -> Result<()> {
        // Serialize this chat's writers: the temporary file name beside the chat file is
        // fixed, and two writers sharing it would fail or clobber each other.
        let write_lock = self.write_lock(chat);
        let _write_guard = write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = self.path(chat);
        if data.is_empty() {
            storage::remove_private_state(&path, self.owner, MAX_FILE_BYTES)?;
            return Ok(());
        }
        let before = data.clone();
        let bytes = fit(
            chat,
            self.owner,
            &mut data,
            crate::outbox::now_ms().unwrap_or(0),
        )?;
        #[cfg(test)]
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // The guard runs just before the rename and is returned, so `storage` holds it
        // across the rename (its contract): a chat forgotten while this write was under
        // way stops the rename, so no stale file lands. Only this chat's write lock is
        // taken before `inner` here, as everywhere.
        let store = self;
        storage::write_private_state_if(&path, self.owner, &bytes, MAX_FILE_BYTES, || {
            let inner = store.inner.lock().unwrap();
            let current = inner.generation.get(&chat).copied().unwrap_or(0);
            (current == generation).then_some(inner)
        })?;
        // Pruning to fit changed only the snapshot; drop the same oldest rows from memory so
        // the two never drift apart.
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.generation.get(&chat).copied().unwrap_or(0) == generation
                && let Some(kept) = inner.chats.get_mut(&chat)
            {
                prune_to_fit_free(kept, &before, &data);
            }
            // Only the snapshot this write started from is clean; a change that landed
            // during the write keeps its dirty mark (with its own timestamp) for the next.
            if inner.dirty_since.get(&chat).copied() == since {
                inner.dirty.remove(&chat);
                inner.dirty_since.remove(&chat);
            }
        }
        Ok(())
    }

    /// Ask for this chat to be saved soon, merged with other saves inside the window. Returns
    /// at once; the write runs on a blocking thread. A blocked chat's save fails at once.
    pub(crate) async fn save(self: &Arc<Self>, chat: ChatId) -> Result<()> {
        if let Some(error) = self.blocked_error(chat) {
            return Err(error);
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.failed.remove(&chat);
            inner.dirty.insert(chat);
            inner
                .dirty_since
                .entry(chat)
                .or_insert_with(std::time::Instant::now);
        }
        self.start_writer(chat);
        Ok(())
    }

    /// Start the chat's writing task unless one is running.
    fn start_writer(self: &Arc<Self>, chat: ChatId) {
        if self.inner.lock().unwrap().scheduled.insert(chat) {
            let store = Arc::clone(self);
            tokio::spawn(async move { store.run_scheduled(chat).await });
        }
    }

    /// Save this chat and wait until the write has landed (the receipt path: the confirmation
    /// goes out only after the save). The debounce window is cut short by waiting. Waiting is
    /// on the store's `Notify`, registered before each check, and always ends: with the save,
    /// with the scheduled write's recorded failure, or with an error when the chat is
    /// forgotten while waiting. A blocked chat fails at once, so no confirmation goes out
    /// for something that was not kept.
    pub(crate) async fn save_and_wait(self: &Arc<Self>, chat: ChatId) -> Result<()> {
        if let Some(error) = self.blocked_error(chat) {
            return Err(error);
        }
        let generation = self
            .inner
            .lock()
            .unwrap()
            .generation
            .get(&chat)
            .copied()
            .unwrap_or(0);
        self.save(chat).await?;
        {
            let mut inner = self.inner.lock().unwrap();
            inner
                .dirty_since
                .insert(chat, std::time::Instant::now() - MERGE_WINDOW);
        }
        self.wake.notify_waiters();
        loop {
            // Register first, then check: a state change after the check wakes this future.
            let notified = self.wake.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            {
                let inner = self.inner.lock().unwrap();
                ensure!(
                    inner.generation.get(&chat).copied().unwrap_or(0) == generation,
                    "chat was forgotten while its save was waiting"
                );
                if let Some(failed) = inner.failed.get(&chat) {
                    anyhow::bail!("{failed}");
                }
                if !inner.dirty.contains(&chat) && !inner.scheduled.contains(&chat) {
                    return Ok(());
                }
            }
            // Every change marks the chat, but not every change is followed by a `save` (a
            // check that found nothing, say). One that landed after the last writer ended
            // would leave this waiting for ever, so the waiter starts a writer itself.
            self.start_writer(chat);
            notified.await;
        }
    }

    async fn run_scheduled(self: Arc<Self>, chat: ChatId) {
        loop {
            let wait = {
                let mut inner = self.inner.lock().unwrap();
                if !inner.dirty.contains(&chat) {
                    inner.scheduled.remove(&chat);
                    drop(inner);
                    self.wake.notify_waiters();
                    return;
                }
                let since = inner
                    .dirty_since
                    .get(&chat)
                    .copied()
                    .unwrap_or_else(std::time::Instant::now);
                MERGE_WINDOW.saturating_sub(since.elapsed())
            };
            if !wait.is_zero() {
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = self.wake.notified() => {}
                }
                // Another change may have landed inside the window: owed another look, and
                // the loop recomputes the wait from its own timestamp, so saves merge.
                let again = {
                    let inner = self.inner.lock().unwrap();
                    inner.dirty.contains(&chat)
                        && inner
                            .dirty_since
                            .get(&chat)
                            .is_some_and(|since| since.elapsed() < MERGE_WINDOW)
                };
                if again {
                    continue;
                }
            }
            let (data, generation, since) = {
                let inner = self.inner.lock().unwrap();
                (
                    inner.chats.get(&chat).cloned().unwrap_or_default(),
                    inner.generation.get(&chat).copied().unwrap_or(0),
                    inner.dirty_since.get(&chat).copied(),
                )
            };
            let store = Arc::clone(&self);
            let result =
                tokio::task::spawn_blocking(move || store.write(chat, data, generation, since))
                    .await;
            let mut inner = self.inner.lock().unwrap();
            match result {
                Ok(Ok(())) if !inner.dirty.contains(&chat) => {
                    inner.scheduled.remove(&chat);
                    drop(inner);
                    self.wake.notify_waiters();
                    return;
                }
                Ok(Ok(())) => continue, // a newer change landed during the write
                Err(error) => {
                    inner
                        .failed
                        .insert(chat, format!("chat extras save task failed: {error}"));
                    inner.dirty.remove(&chat);
                    inner.dirty_since.remove(&chat);
                    inner.scheduled.remove(&chat);
                    drop(inner);
                    self.wake.notify_waiters();
                    return;
                }
                Ok(Err(error)) => {
                    // One failed write ends this schedule (the data stays in memory; the next
                    // `save` asks again). Recording it is what lets `save_and_wait` return the
                    // error instead of waiting for ever. A write that failed only at the
                    // folder sync may still have landed; the error says so honestly.
                    inner.failed.insert(chat, error.to_string());
                    inner.dirty.remove(&chat);
                    inner.dirty_since.remove(&chat);
                    inner.scheduled.remove(&chat);
                    drop(inner);
                    self.wake.notify_waiters();
                    return;
                }
            }
        }
    }
}

fn validate_link(chat: ChatId, link: &LinkRow) -> Result<()> {
    link.message.validate()?;
    link.to.validate()?;
    ensure!(
        link.message.fits(chat) && link.to.fits(chat),
        "reply link is for another kind of chat"
    );
    ensure!(
        matches!(chat, ChatId::Personal { .. }) || !link.mine,
        "a group reply link has no mine"
    );
    Ok(())
}

fn validate_pending(chat: ChatId, row: &PendingRow) -> Result<()> {
    ensure!(!row.id.is_nil(), "nil pending id");
    row.target.validate()?;
    ensure!(
        row.target.fits(chat),
        "pending target is for another kind of chat"
    );
    ensure!(row.emoji <= 6, "invalid emoji");
    ensure!(
        !row.awaiting.is_empty() && row.awaiting.len() <= MAX_AWAITING,
        "invalid pending recipients"
    );
    let mut seen = HashSet::new();
    ensure!(
        row.awaiting.iter().all(|peer| seen.insert(*peer)),
        "duplicate pending recipient"
    );
    Ok(())
}

fn validate_chat(chat: ChatId, data: &ChatData) -> Result<()> {
    ensure!(data.links.len() <= MAX_LINKS, "too many reply links");
    ensure!(data.reactions.len() <= MAX_REACTIONS, "too many reactions");
    ensure!(data.pending.len() <= MAX_PENDING, "too many pending sends");
    let mut messages = HashSet::new();
    for link in &data.links {
        validate_link(chat, link)?;
        ensure!(
            messages.insert((link.message, link.own)),
            "duplicate reply link"
        );
    }
    let mut cells = HashSet::new();
    for row in &data.reactions {
        row.target.validate()?;
        ensure!(
            row.target.fits(chat),
            "reaction target is for another kind of chat"
        );
        ensure!(row.emoji <= 6, "invalid emoji");
        ensure!(
            cells.insert((row.target, row.reactor)),
            "duplicate reaction row"
        );
    }
    let mut ids = HashSet::new();
    let mut targets = HashSet::new();
    for row in &data.pending {
        validate_pending(chat, row)?;
        ensure!(ids.insert(row.id), "duplicate pending send");
        ensure!(
            targets.insert(row.target),
            "two pending sends for one message"
        );
    }
    Ok(())
}

/// Reaction rows in the order cap eviction drops them: removal tombstones older than
/// `TOMBSTONE_GRACE_MS` first (they have done their keeping-job), then live reactions
/// oldest first, and only then young tombstones. A young tombstone must never go before an
/// older live reaction — dropping it would let a late older change resurrect a reaction
/// someone just removed.
fn eviction_order(reactions: &[ReactionRow], now_ms: u64) -> Vec<usize> {
    fn tier(row: &ReactionRow, now_ms: u64) -> u8 {
        if row.emoji == 0 && now_ms.saturating_sub(row.at_ms) >= TOMBSTONE_GRACE_MS {
            0
        } else if row.emoji > 0 {
            1
        } else {
            2
        }
    }
    let mut order: Vec<usize> = (0..reactions.len()).collect();
    order.sort_by_key(|&index| (tier(&reactions[index], now_ms), reactions[index].at_ms));
    order
}

/// Drop the one reaction row the cap eviction reaches first.
fn drop_for_cap(data: &mut ChatData, now_ms: u64) {
    if let Some(&index) = eviction_order(&data.reactions, now_ms).first() {
        data.reactions.remove(index);
    }
}

/// Serialize `data`, pruning until it fits `MAX_FILE_BYTES`. Last guard only (the caps are
/// sized to fit together): oldest reaction rows first (tombstone-safe order, see
/// `eviction_order`), then the oldest pending sends, then the oldest links — never the
/// newest row of any kind. Pruning applies to `data` itself.
fn fit(chat: ChatId, owner: NodeId, data: &mut ChatData, now_ms: u64) -> Result<Vec<u8>> {
    let bytes = |data: &ChatData| {
        serde_json::to_vec(&Document {
            version: VERSION,
            owner,
            chat,
            links: data.links.clone(),
            reactions: data.reactions.clone(),
            pending: data.pending.clone(),
        })
    };
    let mut out = bytes(data)?;
    while out.len() > MAX_FILE_BYTES {
        if !data.reactions.is_empty() {
            // A batch at a time (an eighth of the rows), like the history fit.
            let take = data.reactions.len().div_ceil(8).max(1);
            let drop: HashSet<usize> = eviction_order(&data.reactions, now_ms)
                .into_iter()
                .take(take)
                .collect();
            let mut index = 0;
            data.reactions.retain(|_| {
                let keep = !drop.contains(&index);
                index += 1;
                keep
            });
        } else if !data.pending.is_empty() {
            let take = data.pending.len().div_ceil(8).max(1);
            let mut order: Vec<usize> = (0..data.pending.len()).collect();
            order.sort_by_key(|&index| data.pending[index].first_ms);
            let drop: HashSet<usize> = order.into_iter().take(take).collect();
            let mut index = 0;
            data.pending.retain(|_| {
                let keep = !drop.contains(&index);
                index += 1;
                keep
            });
        } else if !data.links.is_empty() {
            // Oldest links are at the front; links go only when nothing else is left.
            let take = data.links.len().div_ceil(8).max(1);
            for _ in 0..take.min(data.links.len()) {
                data.links.remove(0);
            }
        } else {
            break;
        }
        out = bytes(data)?;
    }
    ensure!(out.len() <= MAX_FILE_BYTES, "chat extras exceed size limit");
    Ok(out)
}

/// After a fitting write, drop from memory exactly what `fit` dropped from the snapshot
/// (`before` minus `fitted`, row for row); rows changed since the snapshot was taken stay.
fn prune_to_fit_free(kept: &mut ChatData, before: &ChatData, fitted: &ChatData) {
    let dropped: Vec<_> = before
        .reactions
        .iter()
        .filter(|row| !fitted.reactions.contains(row))
        .collect();
    kept.reactions.retain(|row| !dropped.contains(&row));
    let dropped: Vec<_> = before
        .links
        .iter()
        .filter(|row| !fitted.links.contains(row))
        .collect();
    kept.links.retain(|row| !dropped.contains(&row));
    let dropped: Vec<_> = before
        .pending
        .iter()
        .filter(|row| !fitted.pending.contains(row))
        .collect();
    kept.pending.retain(|row| !dropped.contains(&row));
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::Identity;

    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn folder() -> Folder {
        Folder(std::env::temp_dir().join(format!("pw-chatextras-{}", Uuid::new_v4())))
    }

    fn node() -> NodeId {
        Identity::generate().unwrap().id()
    }

    fn pending(id: Uuid, target: TargetId, awaiting: Vec<NodeId>) -> PendingRow {
        PendingRow {
            id,
            target,
            emoji: 1,
            n: 1,
            awaiting,
            first_ms: 10,
            next_ms: 10,
            tries: 0,
        }
    }

    #[test]
    fn links_reactions_and_pending_survive_a_restart() {
        let (folder, owner, contact) = (folder(), node(), node());
        let chat = ChatId::personal(contact);
        let (message, original, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let store = {
            let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
            store
                .set_reply(
                    chat,
                    LinkRow {
                        own: true,
                        sealed: true,
                        message: TargetId::personal(message),
                        to: TargetId::personal(original),
                        mine: true,
                    },
                )
                .unwrap();
            store
                .apply_reaction(chat, TargetId::personal(original), contact, 2, 1)
                .unwrap();
            store
                .add_pending(
                    chat,
                    pending(Uuid::new_v4(), TargetId::personal(original), vec![contact]),
                )
                .unwrap();
            store.save_blocking(chat).unwrap();
            store
        };
        drop(store);
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let link = reopened
            .reply_of(chat, TargetId::personal(message))
            .unwrap();
        assert_eq!(link.to, TargetId::personal(original));
        assert!(link.mine);
        assert_eq!(
            reopened.replies_to(chat, TargetId::personal(original)),
            vec![TargetId::personal(message)]
        );
        assert_eq!(
            reopened
                .reactions_for(chat, TargetId::personal(original))
                .len(),
            1
        );
        assert_eq!(reopened.pending(chat).len(), 1);
        let _ = other;
    }

    #[test]
    fn highest_n_wins_and_a_removal_is_a_tombstone() {
        let folder = folder();
        let (owner, contact, reactor) = (node(), node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let target = TargetId::personal(Uuid::new_v4());
        let apply = |emoji, n| {
            store
                .apply_reaction(chat, target, reactor, emoji, n)
                .unwrap()
        };
        assert_eq!(apply(1, 2), ReactionOutcome::Applied);
        assert_eq!(apply(3, 1), ReactionOutcome::Stale, "an older change loses");
        assert_eq!(
            apply(4, 2),
            ReactionOutcome::Stale,
            "the same change again loses"
        );
        assert_eq!(store.reactions_for(chat, target)[0].emoji, 1);
        assert_eq!(apply(0, 3), ReactionOutcome::Applied, "removal wins");
        assert!(store.reactions_for(chat, target).is_empty());
        assert_eq!(store.reaction_of(chat, target, reactor).unwrap().n, 3);
        assert_eq!(
            apply(5, 2),
            ReactionOutcome::Stale,
            "a late older change stays undone"
        );
        assert!(store.apply_reaction(chat, target, reactor, 7, 4).is_err());
        assert!(
            store
                .apply_reaction(chat, TargetId::personal(Uuid::nil()), reactor, 1, 1)
                .is_err()
        );
    }

    #[test]
    fn caps_drop_the_oldest_rows_first() {
        let folder = folder();
        let (owner, contact, reactor) = (node(), node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let mut targets = Vec::new();
        for _ in 0..MAX_REACTIONS + 6 {
            let target = TargetId::personal(Uuid::new_v4());
            store.apply_reaction(chat, target, reactor, 1, 1).unwrap();
            targets.push(target);
        }
        let data = store.data(chat);
        assert_eq!(data.reactions.len(), MAX_REACTIONS);
        assert!(!data.reactions.iter().any(|row| row.target == targets[0]));
        assert!(
            data.reactions
                .iter()
                .any(|row| row.target == *targets.last().unwrap())
        );

        for _ in 0..MAX_LINKS + 4 {
            store
                .set_reply(
                    chat,
                    LinkRow {
                        own: true,
                        sealed: true,
                        message: TargetId::personal(Uuid::new_v4()),
                        to: TargetId::personal(Uuid::new_v4()),
                        mine: false,
                    },
                )
                .unwrap();
        }
        assert_eq!(store.data(chat).links.len(), MAX_LINKS);
    }

    #[test]
    fn prune_and_forget_target_keep_only_what_is_named() {
        let folder = folder();
        let (owner, contact, reactor) = (node(), node(), node());
        let chat = ChatId::group(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let (kept, gone) = (TargetId::group([1; 32]), TargetId::group([2; 32]));
        for target in [kept, gone] {
            store.apply_reaction(chat, target, reactor, 2, 1).unwrap();
            store
                .set_reply(
                    chat,
                    LinkRow {
                        own: true,
                        sealed: true,
                        message: target,
                        to: kept,
                        mine: false,
                    },
                )
                .unwrap();
            store
                .add_pending(chat, pending(Uuid::new_v4(), target, vec![reactor]))
                .unwrap();
        }
        store.prune(chat, &[kept]);
        let data = store.data(chat);
        assert!(data.reactions.iter().all(|row| row.target == kept));
        assert!(data.links.iter().all(|row| row.message == kept));
        assert!(data.pending.iter().all(|row| row.target == kept));
        assert_eq!(store.forget_target(chat, kept), 3);
        assert!(store.data(chat).is_empty());
    }

    #[test]
    fn pending_confirm_reschedule_and_expiry() {
        let folder = folder();
        let (owner, contact, (peer_a, peer_b)) = (node(), node(), (node(), node()));
        let chat = ChatId::group(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let id = Uuid::new_v4();
        store
            .add_pending(
                chat,
                pending(id, TargetId::group([3; 32]), vec![peer_a, peer_b]),
            )
            .unwrap();
        assert!(
            !store.confirm_pending(chat, id, node()),
            "a stranger confirms nothing"
        );
        assert!(!store.confirm_pending(chat, id, peer_a));
        assert_eq!(store.pending(chat)[0].awaiting, vec![peer_b]);
        assert!(store.mark_pending_sent(chat, id, 500));
        let due = store.pending_due(chat, 500);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].tries, 1);
        assert!(
            store.confirm_pending(chat, id, peer_b),
            "the last confirm finishes it"
        );
        assert!(store.pending(chat).is_empty());

        let old_id = Uuid::new_v4();
        let mut row = pending(old_id, TargetId::group([4; 32]), vec![peer_a]);
        row.first_ms = 0;
        store.add_pending(chat, row).unwrap();
        assert_eq!(store.drop_pending_expired(chat, 100, 60), 1);
        assert!(store.pending(chat).is_empty());
    }

    #[test]
    fn a_crash_between_saves_keeps_the_last_saved_state() {
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let (saved, unsaved) = (Uuid::new_v4(), Uuid::new_v4());
        {
            let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
            store
                .set_reply(
                    chat,
                    LinkRow {
                        own: true,
                        sealed: true,
                        message: TargetId::personal(saved),
                        to: TargetId::personal(saved),
                        mine: false,
                    },
                )
                .unwrap();
            store.save_blocking(chat).unwrap();
            // Changed, then "crashed" before the next save.
            store
                .set_reply(
                    chat,
                    LinkRow {
                        own: true,
                        sealed: true,
                        message: TargetId::personal(unsaved),
                        to: TargetId::personal(saved),
                        mine: false,
                    },
                )
                .unwrap();
        }
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        assert!(reopened.reply_of(chat, TargetId::personal(saved)).is_some());
        assert!(
            reopened
                .reply_of(chat, TargetId::personal(unsaved))
                .is_none()
        );
    }

    #[test]
    fn damaged_mismatched_and_foreign_files_are_moved_aside_and_the_chat_starts_fresh() {
        let folder = folder();
        let (owner, contact, other_contact) = (node(), node(), node());
        let (chat, other) = (ChatId::personal(contact), ChatId::personal(other_contact));
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let target = TargetId::personal(Uuid::new_v4());
        store.apply_reaction(chat, target, contact, 1, 1).unwrap();
        store.save_blocking(chat).unwrap();
        store.apply_reaction(other, target, contact, 1, 1).unwrap();
        store.save_blocking(other).unwrap();
        let (path, other_path) = (store.path(chat), store.path(other));
        let (aside, other_aside) = (store.aside_path(chat), store.aside_path(other));
        drop(store);

        // Damaged JSON in one chat; the other chat's file swapped into its name.
        fs::write(&path, b"not json").unwrap();
        let mine = fs::read(&path).unwrap();
        let theirs = fs::read(&other_path).unwrap();
        fs::write(&path, &theirs).unwrap();
        fs::write(&other_path, &mine).unwrap();

        // Opening must not fail: both files move aside (content kept there), both chats
        // start fresh and save normally into their own names again.
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        assert!(!reopened.blocked(chat) && !reopened.blocked(other));
        assert!(reopened.data(chat).is_empty() && reopened.data(other).is_empty());
        assert_eq!(fs::read(&aside).unwrap(), theirs);
        assert_eq!(fs::read(&other_aside).unwrap(), mine);
        assert!(!path.exists() && !other_path.exists());
        reopened
            .apply_reaction(chat, target, contact, 2, 1)
            .unwrap();
        reopened.save_blocking(chat).unwrap();
        assert_eq!(reopened.reactions_for(chat, target).len(), 1);
        assert!(path.exists());

        // Another owner's store over the same folder: its files are foreign, moved aside
        // (replacing the previous aside copy), and it still opens and saves.
        let foreign = ChatExtras::open(folder.0.clone(), node()).unwrap();
        assert!(!foreign.blocked(chat));
        assert!(foreign.data(chat).is_empty());
        assert!(!path.exists(), "the foreign file was moved aside, not kept");

        // Forgetting the chat deletes the moved-aside copy too.
        reopened.forget_blocking(chat).unwrap();
        assert!(!aside.exists() && !path.exists());
    }

    #[tokio::test]
    async fn a_newer_version_file_stays_untouched_and_its_saves_fail() {
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        store
            .apply_reaction(chat, TargetId::personal(Uuid::new_v4()), contact, 1, 1)
            .unwrap();
        store.save_blocking(chat).unwrap();
        let path = store.path(chat);
        drop(store);
        // The same file, stamped with a newer version.
        let mut document: Document = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        document.version = VERSION + 1;
        let newer = serde_json::to_vec(&document).unwrap();
        fs::write(&path, &newer).unwrap();

        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        assert!(reopened.blocked(chat));
        assert!(reopened.data(chat).is_empty());
        assert!(
            !reopened.aside_path(chat).exists(),
            "nothing was moved aside"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            newer,
            "the newer file is untouched"
        );
        // No confirmation for something not kept: every save path fails, promptly.
        assert!(reopened.save_blocking(chat).is_err());
        let waited =
            tokio::time::timeout(Duration::from_secs(15), reopened.save_and_wait(chat)).await;
        assert!(waited.expect("save_and_wait ends at once").is_err());
        assert_eq!(fs::read(&path).unwrap(), newer);
        drop(reopened);
        // Wrong permissions cannot hide the newer version either: still blocked, still
        // untouched, still nothing moved aside.
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        assert!(
            reopened.blocked(chat),
            "a newer file stays newer under loose permissions"
        );
        assert!(!reopened.aside_path(chat).exists());
        assert_eq!(fs::read(&path).unwrap(), newer);
    }

    #[test]
    fn a_symlink_wrong_permissions_and_an_oversized_file_never_stop_open_or_forget() {
        use std::os::unix::fs::PermissionsExt;
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let target = TargetId::personal(Uuid::new_v4());
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        store.apply_reaction(chat, target, contact, 1, 1).unwrap();
        store.save_blocking(chat).unwrap();
        let path = store.path(chat);
        let aside = store.aside_path(chat);
        let saved = fs::read(&path).unwrap();
        drop(store);

        // A symlink at the chat's name, pointing at a real file elsewhere: never followed.
        // Open moves the link itself aside; the target keeps its content; the chat is fresh.
        let elsewhere = folder.0.join("elsewhere.json");
        fs::write(&elsewhere, &saved).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        assert!(!reopened.blocked(chat) && reopened.data(chat).is_empty());
        assert_eq!(
            fs::read(&elsewhere).unwrap(),
            saved,
            "the link target is untouched"
        );
        assert!(
            fs::symlink_metadata(&aside)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link itself was moved aside"
        );
        // Deleting the chat removes the aside link too, and does not stop on it.
        reopened
            .apply_reaction(chat, target, contact, 2, 1)
            .unwrap();
        reopened.save_blocking(chat).unwrap();
        reopened.forget_blocking(chat).unwrap();
        assert!(!path.exists() && fs::symlink_metadata(&aside).is_err());
        assert_eq!(fs::read(&elsewhere).unwrap(), saved);
        drop(reopened);

        // Wrong permissions, then an oversized file: each is moved aside at open.
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        store.apply_reaction(chat, target, contact, 1, 1).unwrap();
        store.save_blocking(chat).unwrap();
        drop(store);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        assert!(!reopened.blocked(chat) && reopened.data(chat).is_empty());
        assert!(aside.exists());
        drop(reopened);
        fs::write(&path, vec![b'x'; MAX_FILE_BYTES + 1]).unwrap();
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        assert!(!reopened.blocked(chat) && reopened.data(chat).is_empty());
        assert_eq!(
            fs::metadata(&aside).unwrap().len(),
            MAX_FILE_BYTES as u64 + 1
        );
        reopened.forget_blocking(chat).unwrap();
        assert!(!path.exists() && !aside.exists());
    }

    #[test]
    fn reconcile_removes_files_of_chats_the_node_no_longer_knows() {
        let folder = folder();
        let (owner, kept_contact, gone_contact) = (node(), node(), node());
        let (kept, gone) = (ChatId::personal(kept_contact), ChatId::group(gone_contact));
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        for (chat, target) in [
            (kept, TargetId::personal(Uuid::new_v4())),
            (gone, TargetId::group([5; 32])),
        ] {
            store
                .apply_reaction(chat, target, kept_contact, 1, 1)
                .unwrap();
            store.save_blocking(chat).unwrap();
        }
        let (kept_path, gone_path) = (store.path(kept), store.path(gone));
        drop(store);
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        // No groups are known: the unknown group's file goes, the personal chat's stays
        // (personal files are never reconciled, known or not).
        reopened.reconcile(&HashSet::new());
        assert!(kept_path.exists());
        assert!(!gone_path.exists());
        assert!(!reopened.data(kept).is_empty());
        assert!(reopened.data(gone).is_empty());
    }

    #[test]
    fn reconcile_removes_group_aside_only_files_but_never_personal_files() {
        let folder = folder();
        let (owner, contact, group) = (node(), node(), node());
        let (personal, group_chat) = (ChatId::personal(contact), ChatId::group(group));
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        store
            .apply_reaction(personal, TargetId::personal(Uuid::new_v4()), contact, 1, 1)
            .unwrap();
        store.save_blocking(personal).unwrap();
        // A group aside copy with no `.json` beside it (its main file was moved aside and
        // the fresh chat never saved, or the group was forgotten mid-write).
        let aside = store.aside_path(group_chat);
        fs::write(&aside, b"damaged").unwrap();
        let personal_path = store.path(personal);
        drop(store);

        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        // Nobody is known: group files (aside copies included) go, personal files stay —
        // a contact removed from a desktop config keeps their messages and their extras.
        reopened.reconcile(&HashSet::new());
        assert!(
            !aside.exists(),
            "the group's aside-only copy is reconciled away"
        );
        assert!(
            personal_path.exists(),
            "personal extras are never reconciled away"
        );
        assert!(!reopened.data(personal).is_empty());
    }

    #[test]
    fn one_pending_row_per_target_and_the_newest_n_replaces_it() {
        let folder = folder();
        let (owner, contact, peer) = (node(), node(), node());
        let chat = ChatId::group(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let target = TargetId::group([6; 32]);
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        store
            .add_pending(chat, pending(first, target, vec![peer]))
            .unwrap();
        let mut newer = pending(second, target, vec![peer, contact]);
        newer.n = 2;
        store.add_pending(chat, newer).unwrap();
        let rows = store.pending(chat);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].id, second,
            "the newer change replaces the older row"
        );
        assert_eq!(rows[0].awaiting.len(), 2, "its awaiting set starts anew");
        // An older change for the same message does not replace it back.
        store
            .add_pending(chat, pending(Uuid::new_v4(), target, vec![peer]))
            .unwrap();
        assert_eq!(store.pending(chat)[0].id, second);
    }

    #[test]
    fn eviction_drops_aged_tombstones_before_live_reactions_and_young_tombstones_last() {
        let reactor = node();
        let target = |seed: u8| TargetId::personal(Uuid::from_u128(seed as u128 + 1));
        let row = |emoji, at_ms, seed| ReactionRow {
            target: target(seed),
            reactor,
            emoji,
            n: 1,
            at_ms,
        };
        let now = TOMBSTONE_GRACE_MS + 1_000;
        let rows = vec![
            row(1, now - 100, 1), // live, older than the young tombstone
            row(0, 0, 2),         // tombstone older than the grace window
            row(0, now - 100, 3), // young tombstone
            row(2, now - 50, 4),  // newest live reaction
        ];
        assert_eq!(eviction_order(&rows, now), vec![1, 0, 3, 2]);
    }

    #[test]
    fn forget_blocking_reports_what_it_could_not_remove() {
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        store
            .apply_reaction(chat, TargetId::personal(Uuid::new_v4()), contact, 1, 1)
            .unwrap();
        store.save_blocking(chat).unwrap();
        let path = store.path(chat);
        // A non-empty directory in the file's place cannot be unlinked: the forget says
        // so (and still clears the chat in memory, never stopping the caller).
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("inside"), b"x").unwrap();
        assert!(!store.forget_blocking(chat).unwrap());
        assert!(path.exists());
        assert!(store.data(chat).is_empty());
        // Once the obstacle is gone, the same forget reports everything removed.
        fs::remove_file(path.join("inside")).unwrap();
        assert!(store.forget_blocking(chat).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn cap_eviction_never_drops_a_young_tombstone_before_an_older_reaction() {
        let folder = folder();
        let (owner, contact, reactor) = (node(), node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let tombstone_target = TargetId::personal(Uuid::new_v4());
        // A removal first (young tombstone), then live reactions up to the cap: adding one
        // more must evict an older live reaction, not the tombstone.
        store
            .apply_reaction(chat, tombstone_target, reactor, 0, 1)
            .unwrap();
        let mut first_target = None;
        for _ in 0..MAX_REACTIONS - 1 {
            let target = TargetId::personal(Uuid::new_v4());
            first_target.get_or_insert(target);
            store.apply_reaction(chat, target, reactor, 1, 1).unwrap();
        }
        assert_eq!(store.data(chat).reactions.len(), MAX_REACTIONS);
        store
            .apply_reaction(chat, TargetId::personal(Uuid::new_v4()), reactor, 1, 1)
            .unwrap();
        let data = store.data(chat);
        assert_eq!(data.reactions.len(), MAX_REACTIONS);
        assert!(
            data.reactions
                .iter()
                .any(|row| row.target == tombstone_target && row.emoji == 0),
            "the young tombstone survives"
        );
        assert!(
            !data
                .reactions
                .iter()
                .any(|row| row.target == first_target.unwrap()),
            "the oldest live reaction gave way"
        );
    }

    #[test]
    fn forgetting_a_chat_deletes_its_file() {
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        store
            .apply_reaction(chat, TargetId::personal(Uuid::new_v4()), contact, 1, 1)
            .unwrap();
        store.save_blocking(chat).unwrap();
        let path = store.path(chat);
        assert!(path.exists());
        store.forget_blocking(chat).unwrap();
        assert!(!path.exists());
        assert!(store.data(chat).is_empty());
        drop(store);
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        assert!(reopened.data(chat).is_empty() && !reopened.blocked(chat));
    }

    #[test]
    fn worst_case_file_fits_the_limit() {
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let reactor = node();
        for _ in 0..MAX_LINKS {
            store
                .set_reply(
                    chat,
                    LinkRow {
                        own: true,
                        sealed: true,
                        message: TargetId::personal(Uuid::new_v4()),
                        to: TargetId::personal(Uuid::new_v4()),
                        mine: true,
                    },
                )
                .unwrap();
        }
        let mut targets = Vec::new();
        for _ in 0..MAX_REACTIONS {
            let target = TargetId::personal(Uuid::new_v4());
            targets.push(target);
            store
                .apply_reaction(chat, target, reactor, 6, u32::MAX)
                .unwrap();
        }
        let awaiting: Vec<NodeId> = (0..MAX_AWAITING).map(|_| node()).collect();
        for (index, target) in targets.iter().take(MAX_PENDING).enumerate() {
            let mut row = pending(Uuid::new_v4(), *target, awaiting.clone());
            row.first_ms = index as u64;
            row.n = u32::MAX;
            store.add_pending(chat, row).unwrap();
        }
        store.save_blocking(chat).unwrap();
        let len = fs::metadata(store.path(chat)).unwrap().len();
        eprintln!("worst-case chat-extras file: {len} bytes (limit {MAX_FILE_BYTES})");
        assert!(len <= MAX_FILE_BYTES as u64);
        // And it still loads.
        drop(store);
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        assert!(!reopened.blocked(chat));
        assert!(!reopened.data(chat).is_empty());
    }

    #[tokio::test]
    async fn async_saves_merge_and_do_not_write_on_the_async_worker() {
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let target = TargetId::personal(Uuid::new_v4());
        store.apply_reaction(chat, target, contact, 1, 1).unwrap();
        store.save(chat).await.unwrap();
        // The save was asked for, not done: no file yet, nothing written inline here.
        assert!(!store.path(chat).exists());
        assert_eq!(store.writes.load(std::sync::atomic::Ordering::Relaxed), 0);
        // More changes inside the window merge into the one pending save.
        store.apply_reaction(chat, target, contact, 2, 2).unwrap();
        store.save(chat).await.unwrap();
        tokio::time::timeout(Duration::from_secs(15), store.save_and_wait(chat))
            .await
            .expect("the merged save lands")
            .unwrap();
        assert_eq!(store.writes.load(std::sync::atomic::Ordering::Relaxed), 1);
        drop(store);
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        assert_eq!(
            reopened.reactions_for(chat, target)[0].emoji,
            2,
            "the merged save holds the latest change"
        );
    }

    #[test]
    fn filled_to_every_cap_saves_without_dropping_a_row() {
        let folder = folder();
        let (owner, group) = (node(), node());
        let chat = ChatId::group(group);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let target = |index: u32| {
            let mut bytes = [7u8; 32];
            bytes[..4].copy_from_slice(&index.to_be_bytes());
            TargetId::group(bytes)
        };
        for index in 0..MAX_LINKS as u32 {
            store
                .set_reply(
                    chat,
                    LinkRow {
                        own: true,
                        sealed: true,
                        message: target(index),
                        to: target(index + 1_000_000),
                        mine: false,
                    },
                )
                .unwrap();
        }
        let reactor = node();
        for index in 0..MAX_REACTIONS as u32 {
            store
                .apply_reaction(chat, target(index), reactor, 6, u32::MAX)
                .unwrap();
        }
        let awaiting: Vec<NodeId> = (0..MAX_AWAITING).map(|_| node()).collect();
        for index in 0..MAX_PENDING as u32 {
            let mut row = pending(Uuid::new_v4(), target(index), awaiting.clone());
            row.n = u32::MAX;
            row.first_ms = u64::MAX;
            row.next_ms = u64::MAX;
            row.tries = u32::MAX;
            store.add_pending(chat, row).unwrap();
        }
        store.save_blocking(chat).unwrap();
        let len = fs::metadata(store.path(chat)).unwrap().len();
        eprintln!("filled-to-caps chat-extras file: {len} bytes (limit {MAX_FILE_BYTES})");
        assert!(len <= MAX_FILE_BYTES as u64);
        drop(store);
        let reopened = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let data = reopened.data(chat);
        assert_eq!(data.links.len(), MAX_LINKS, "fit dropped links");
        assert_eq!(data.reactions.len(), MAX_REACTIONS, "fit dropped reactions");
        assert_eq!(data.pending.len(), MAX_PENDING, "fit dropped pending sends");
    }

    /// A change that no `save` follows (the reaction pass's expiry check finds nothing and
    /// asks for none) lands after the waiter's write and before the waiter looks: it must not
    /// be left waiting for a write that nobody will make.
    #[tokio::test]
    async fn save_and_wait_ends_when_a_change_without_a_save_follows_its_write() {
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        store
            .apply_reaction(chat, TargetId::personal(Uuid::new_v4()), contact, 1, 1)
            .unwrap();
        // Polled by hand, so that the waiter looks only when the test lets it.
        let mut waiting = std::pin::pin!(store.save_and_wait(chat));
        let first = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(waiting.as_mut(), cx))
        })
        .await;
        assert!(first.is_pending(), "its write is still to come");
        while store.inner.lock().unwrap().scheduled.contains(&chat) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(store.drop_pending_expired(chat, 0, 1), 0);
        tokio::time::timeout(Duration::from_secs(15), waiting)
            .await
            .expect("nobody else saves this chat, so the waiter has to")
            .unwrap();
    }

    #[tokio::test]
    async fn save_and_wait_returns_the_error_when_the_write_fails() {
        use std::os::unix::fs::PermissionsExt;
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        store
            .apply_reaction(chat, TargetId::personal(Uuid::new_v4()), contact, 1, 1)
            .unwrap();
        // No write can land in a read-only directory; waiting must end with that error,
        // not with an endless wait.
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o500)).unwrap();
        let waited = tokio::time::timeout(Duration::from_secs(15), store.save_and_wait(chat)).await;
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o700)).unwrap();
        let waited = waited.expect("save_and_wait must end when the write fails");
        assert!(
            waited.is_err(),
            "the failed write is the result: {waited:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn save_and_wait_ends_with_an_error_when_the_chat_is_forgotten() {
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        store
            .apply_reaction(chat, TargetId::personal(Uuid::new_v4()), contact, 1, 1)
            .unwrap();
        // Hold the scheduled write just before its rename (the guard, and with it the
        // inner lock, is held across that wait), start the forget — it waits for the
        // chat's write lock, in write-lock-then-inner order, so nothing deadlocks — and
        // only then let the write proceed. The write lands first, then the forget
        // removes everything: whether the waiter sees `Ok` (the save linearized first)
        // or the forgotten error is its race to settle; that it ends, and that no file
        // comes back, is not.
        let hold = storage::hold_before_rename::arm(&store.path(chat));
        let waiting = tokio::spawn({
            let store = Arc::clone(&store);
            async move { store.save_and_wait(chat).await }
        });
        tokio::time::timeout(Duration::from_secs(15), hold.wait_arrived())
            .await
            .expect("the write reaches the hold");
        let forgetting = tokio::spawn({
            let store = Arc::clone(&store);
            async move { store.forget(chat).await }
        });
        drop(hold);
        let mut forgetting = forgetting;
        let forgotten = tokio::time::timeout(Duration::from_secs(15), &mut forgetting)
            .await
            .expect("the forget ends (no deadlock with the held write)")
            .expect("the forget task runs")
            .expect("the forget itself");
        assert!(forgotten, "everything was removed");
        let mut waiting = waiting;
        let _ = tokio::time::timeout(Duration::from_secs(15), &mut waiting)
            .await
            .expect("save_and_wait must end when the chat is forgotten");
        assert!(!store.path(chat).exists(), "no file came back");
    }

    #[tokio::test]
    async fn a_scheduled_save_cannot_resurrect_a_forgotten_chat() {
        let folder = folder();
        let (owner, contact) = (node(), node());
        let chat = ChatId::personal(contact);
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        store
            .apply_reaction(chat, TargetId::personal(Uuid::new_v4()), contact, 1, 1)
            .unwrap();
        store.save(chat).await.unwrap();
        store.forget(chat).await.unwrap();
        // Past the merge window: the scheduled task ran and found nothing to write.
        tokio::time::sleep(MERGE_WINDOW + Duration::from_millis(300)).await;
        assert!(!store.path(chat).exists());
    }

    /// A received link is kept as first saved, and never stands in the way of, or replaces,
    /// the link of a sent message with the same id.
    #[test]
    fn received_links_are_insert_only_and_apart_from_sent_ones() {
        let row = |message: Uuid, to: Uuid, own: bool| LinkRow {
            message: TargetId::personal(message),
            to: TargetId::personal(to),
            mine: false,
            own,
            sealed: false,
        };
        let (folder, owner) = (folder(), node());
        let chat = ChatId::personal(node());
        let store = ChatExtras::open(folder.0.clone(), owner).unwrap();
        let (id, one, two) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        assert!(store.set_reply(chat, row(id, one, true)).unwrap());
        assert!(store.set_reply(chat, row(id, two, false)).unwrap());
        assert!(!store.set_reply(chat, row(id, one, false)).unwrap());
        let links = store.data(chat).links;
        assert_eq!(links, [row(id, one, true), row(id, two, false)]);
        validate_chat(chat, &store.data(chat)).unwrap();
    }
}
