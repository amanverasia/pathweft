//! E-121 local pairing (`PWP1`) and the shared single-use invite ledger.
//!
//! Pure node orchestration over the wire formats in `pathweft_core::pair`:
//! frame discrimination, strict 1-hop transport allow-list and rate cap, the
//! durable `<state>/pair-invites.json` consumption ledger shared with internet
//! invitations, Phone A durable pending state, Phone B durable `Finishing`
//! state, replay/collision/rotation rules, and the one-sided repair fast-path.
//!
//! All state transitions run synchronously under `PairRuntime::op` with no
//! await while a lock is held; network sends happen only after locks drop.

use super::*;
use crate::PairSource;
use pathweft_core::{
    internet::records::TransportDescriptor,
    pair::{
        INVITE_LINK_PREFIX, NearbyInvite, PairAck, PairChallenge, PairConfirm, PairFrameKind,
        PairRequest, Pwp1Frame, clean_own_name, confirm_tag, format_match_code, match_code,
        request_tag, tag_eq, verify_match_code_digits,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    net::IpAddr,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
    time::Instant,
};

// ---- Timing and bounds --------------------------------------------------------

const PAIR_FILE_VERSION: u32 = storage::version::PAIR;
const LEDGER_LIMIT: usize = 256 * 1024;
const PENDING_LIMIT: usize = 256 * 1024;
const FINISHING_LIMIT: usize = 256 * 1024;
const MAX_LEDGER_ENTRIES: usize = 128;
const MAX_SEEN_REQUESTS: usize = 16;
const MAX_PENDING_ENTRIES: usize = 8;
const MAX_SUPERSEDED_ENTRIES: usize = 32;
const MAX_FINISHING_ENTRIES: usize = 8;
const MAX_ONE_SIDED_ENTRIES: usize = 32;
const MAX_FAR_COMPLETED_ENTRIES: usize = 32;
const MAX_RATE_LINKS: usize = 64;

const FOREGROUND_WINDOW_MS: u64 = 120_000;
const GRACE_MS: u64 = 60_000;
const CHECKING_WINDOW_MS: u64 = 120_000;
const FALLBACK_OFFER_MS: u64 = 5_000;
const DIGITS_VISIBLE_MS: u64 = 120_000;
const CHALLENGE_TIMEOUT_MS: u64 = 120_000;
const RETRY_INTERVAL_MS: u64 = 10_000;
const AUTO_FINISH_BACKOFF_START_MS: u64 = 10_000;
const AUTO_FINISH_BACKOFF_MAX_MS: u64 = 3_600_000;
const AUTO_FINISH_SHORT_DUE_MS: u64 = 60_000;
const RATE_WINDOW_MS: u64 = 60_000;
const RATE_MAX_FRAMES: usize = 12;
const INVITE_LIFETIME_MS: u64 = 86_400_000;
const CLOCKLESS_TTL_MS: u64 = 24 * 3600 * 1000;
const RELAY_REVOKE_AFTER_CLOSE_MS: u64 = 15 * 60 * 1000;
const OFFER_LIFETIME_MS: u64 = 86_400_000;
const TRUSTED_WALL_FLOOR_SECS: u64 = 1_577_836_800; // 2020-01-01, same as nearby.rs
const MAX_CLOCK_JUMP_MS: u64 = 120_000;
const MAX_DECLINES: usize = 256;

// ---- Secret wrapper ----------------------------------------------------------

struct PairSecret(zeroize::Zeroizing<[u8; 32]>);

impl PairSecret {
    fn as_array(&self) -> &[u8; 32] {
        &self.0
    }
    fn new(bytes: [u8; 32]) -> Self {
        Self(zeroize::Zeroizing::new(bytes))
    }
}

impl Clone for PairSecret {
    fn clone(&self) -> Self {
        Self::new(*self.0)
    }
}

impl std::fmt::Debug for PairSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl Serialize for PairSecret {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(*self.0))
    }
}

impl<'de> Deserialize<'de> for PairSecret {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 64
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(serde::de::Error::custom("invalid pairing secret"));
        }
        let bytes = hex::decode(&text).map_err(serde::de::Error::custom)?;
        let array: [u8; 32] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("invalid pairing secret"))?;
        Ok(Self::new(array))
    }
}

// ---- Ledger file (<state>/pair-invites.json) ---------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LedgerKind {
    OnScreen,
    RemoteOnly,
    OfflineOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LedgerState {
    Active,
    Consumed,
    Revoked,
    Expired,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SeenRequest {
    pub a_pk: PublicKey,
    pub nonce_a: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LedgerEntry {
    pub invite_id: String,
    pub kind: LedgerKind,
    pub state: LedgerState,
    pub foreground_until_ms: u64,
    pub relay_revoke_at_ms: u64,
    pub challenged_count: u8,
    pub seen_requests: Vec<SeenRequest>,
    pub first_a_pk: Option<PublicKey>,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub consumed_by: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct LedgerFile {
    pub version: u32,
    pub owner: PublicKey,
    pub entries: Vec<LedgerEntry>,
    pub saved_wall_ms: Option<u64>,
}

static LEDGER_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static FORGOTTEN_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
static FAILED_WRITES: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[cfg(test)]
pub(crate) fn fail_next_write(path: &Path) {
    FAILED_WRITES.lock().unwrap().insert(path.to_path_buf());
}

fn fail_write_requested(_path: &Path) -> bool {
    #[cfg(test)]
    {
        FAILED_WRITES.lock().unwrap().remove(_path)
    }
    #[cfg(not(test))]
    {
        false
    }
}

fn ledger_lock_for(path: &Path) -> Arc<Mutex<()>> {
    let mut map = LEDGER_LOCKS.lock().unwrap();
    map.retain(|_, lock| Arc::strong_count(lock) > 1);
    map.entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn read_pair_file<T: serde::de::DeserializeOwned>(path: &Path, limit: usize) -> Result<Option<T>> {
    storage::read_private_json::<T>(path, limit)
}

fn write_pair_file<T: Serialize>(
    path: &Path,
    owner: NodeId,
    value: &T,
    limit: usize,
) -> Result<()> {
    let bytes = pathweft_core::to_zeroizing_json(value)?;
    if fail_write_requested(path) {
        bail!("injected pair state write failure");
    }
    storage::write_private_state(path, owner, &bytes, limit)?;
    Ok(())
}

fn remove_pair_file_checked(path: &Path) -> Result<()> {
    if fail_write_requested(path) {
        bail!("injected pair state write failure");
    }
    match fs::remove_file(path) {
        Ok(()) => {
            if let Some(parent) = path.parent()
                && let Ok(dir) = fs::File::open(parent)
            {
                dir.sync_all()?;
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn ledger_entry_expired(entry: &LedgerEntry, now_ms: u64) -> bool {
    entry.state == LedgerState::Expired
        || (now_ms > 0 && entry.expires_at_ms != 0 && entry.expires_at_ms <= now_ms)
}

fn ledger_entry_consumed(entry: &LedgerEntry) -> bool {
    entry.state == LedgerState::Consumed || entry.consumed_by.is_some()
}

fn ledger_oldest_matching(
    entries: &[LedgerEntry],
    pred: impl Fn(&LedgerEntry) -> bool,
) -> Option<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| pred(entry))
        .min_by_key(|(idx, entry)| (entry.created_at_ms, *idx))
        .map(|(idx, _)| idx)
}

/// Evict one entry when the bounded ledger is full: expired, then unused, then revoked but never
/// consumed, oldest first. Never evicts an unexpired consumed mark.
fn ledger_evict_one(file: &mut LedgerFile, now_ms: u64) -> bool {
    let pos = ledger_oldest_matching(&file.entries, |e| ledger_entry_expired(e, now_ms))
        .or_else(|| {
            ledger_oldest_matching(&file.entries, |e| {
                e.state == LedgerState::Active && !ledger_entry_consumed(e)
            })
        })
        .or_else(|| {
            ledger_oldest_matching(&file.entries, |e| {
                e.state == LedgerState::Revoked && !ledger_entry_consumed(e)
            })
        });
    if let Some(pos) = pos {
        file.entries.remove(pos);
        return true;
    }
    false
}

fn purge_ledger(file: &mut LedgerFile, now_ms: u64, jump_mark_ms: u64) -> bool {
    let before = file.entries.len();
    let mut changed = false;
    if now_ms > 0 {
        // Detect a forward wall-clock jump only via the monotonic-anchored jump_mark(), never by
        // wall time elapsed since the last save, and never freeze saved_wall_ms.
        let jumped =
            jump_mark_ms > 0 && file.saved_wall_ms.is_none_or(|saved| saved < jump_mark_ms);
        if jumped {
            for entry in &mut file.entries {
                if entry.expires_at_ms != 0 {
                    let remaining = match file.saved_wall_ms {
                        Some(saved) => entry.expires_at_ms.saturating_sub(saved),
                        None => entry
                            .expires_at_ms
                            .saturating_sub(entry.created_at_ms)
                            .min(INVITE_LIFETIME_MS),
                    };
                    if remaining > 0 {
                        entry.expires_at_ms = now_ms.saturating_add(remaining);
                    }
                }
            }
            changed = true;
        }
        file.entries
            .retain(|entry| !ledger_entry_expired(entry, now_ms));
        file.saved_wall_ms = Some(now_ms);
    }
    changed |= file.entries.len() != before;
    for entry in &mut file.entries {
        if entry.state == LedgerState::Active
            && entry.kind != LedgerKind::RemoteOnly
            && entry.relay_revoke_at_ms != 0
            && now_ms >= entry.relay_revoke_at_ms
        {
            entry.state = LedgerState::Revoked;
            changed = true;
        }
    }
    while file.entries.len() > MAX_LEDGER_ENTRIES {
        if !ledger_evict_one(file, now_ms) {
            break;
        }
        changed = true;
    }
    changed
}

fn ledger_tx<T>(
    path: &Path,
    owner: PublicKey,
    now_ms: u64,
    jump_mark_ms: u64,
    f: impl FnOnce(&mut LedgerFile) -> Result<(T, bool)>,
) -> Result<T> {
    let lock = ledger_lock_for(path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let existing: Option<LedgerFile> = read_pair_file(path, LEDGER_LIMIT)?;
    let had_file = existing.is_some();
    let mut file = match existing {
        Some(file) => {
            ensure!(
                file.version == PAIR_FILE_VERSION && file.owner == owner,
                "pair invites ledger belongs to another identity or version"
            );
            file
        }
        None => LedgerFile {
            version: PAIR_FILE_VERSION,
            owner,
            entries: Vec::new(),
            saved_wall_ms: None,
        },
    };
    let mut changed = purge_ledger(&mut file, now_ms, jump_mark_ms);
    let (result, write) = f(&mut file)?;
    changed |= write;
    if changed || (had_file && file.entries.is_empty()) {
        if file.entries.is_empty() && had_file {
            remove_pair_file_checked(path)?;
        } else {
            write_pair_file(path, owner.node_id(), &file, LEDGER_LIMIT)?;
        }
    }
    Ok(result)
}

fn ledger_find<'a>(file: &'a mut LedgerFile, invite_id: &[u8; 32]) -> Option<&'a mut LedgerEntry> {
    let hex_id = hex::encode(invite_id);
    file.entries.iter_mut().find(|e| e.invite_id == hex_id)
}

/// Register an on-screen/nearby invite as active in the shared ledger (rotating any earlier
/// local on-screen invite out of `active`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn ledger_register_qr(
    path: &Path,
    owner: PublicKey,
    invite_id: [u8; 32],
    kind: LedgerKind,
    created_ms: u64,
    expires_ms: u64,
    foreground_until_ms: u64,
    now_ms: u64,
    jump_mark_ms: u64,
) -> Result<()> {
    ledger_tx(path, owner, now_ms, jump_mark_ms, move |file| {
        let hex_id = hex::encode(invite_id);
        // H5: an existing invite id is never replaced/re-activated; if it is still Active with
        // the same kind, keep every counter and only extend its window.
        if let Some(entry) = file.entries.iter_mut().find(|e| e.invite_id == hex_id) {
            ensure!(
                entry.state == LedgerState::Active && entry.kind == kind,
                "pairing invite already used"
            );
            let mut changed = false;
            if foreground_until_ms > entry.foreground_until_ms {
                entry.foreground_until_ms = foreground_until_ms;
                changed = true;
            }
            if expires_ms != 0 && expires_ms > entry.expires_at_ms {
                entry.expires_at_ms = expires_ms;
                changed = true;
            }
            return Ok(((), changed));
        }
        if kind != LedgerKind::RemoteOnly {
            for entry in &mut file.entries {
                if entry.state == LedgerState::Active
                    && matches!(entry.kind, LedgerKind::OnScreen | LedgerKind::OfflineOnly)
                {
                    entry.state = LedgerState::Revoked;
                    entry.foreground_until_ms = 0;
                    if entry.kind == LedgerKind::OnScreen {
                        // A replaced on-screen internet code closes its relay inbox at once while
                        // requests received before replacement stay approvable.
                        entry.relay_revoke_at_ms = now_ms;
                    }
                }
            }
        }
        if file.entries.len() >= MAX_LEDGER_ENTRIES && !ledger_evict_one(file, now_ms) {
            bail!("too_many_pairings");
        }
        file.entries.push(LedgerEntry {
            invite_id: hex_id,
            kind,
            state: LedgerState::Active,
            foreground_until_ms,
            relay_revoke_at_ms: if kind == LedgerKind::RemoteOnly {
                created_ms.saturating_add(OFFER_LIFETIME_MS)
            } else {
                0
            },
            challenged_count: 0,
            seen_requests: Vec::new(),
            first_a_pk: None,
            created_at_ms: created_ms,
            expires_at_ms: expires_ms,
            consumed_by: None,
        });
        Ok(((), true))
    })
}

/// N3: on startup every previously open on-screen invite is treated as screen closed at once,
/// starting the 15-minute relay revocation clock instead of leaving it open for 24 h.
pub(crate) fn ledger_startup_close_screens(
    path: &Path,
    owner: PublicKey,
    now_ms: u64,
    jump_mark_ms: u64,
) -> Result<()> {
    if !path.try_exists().unwrap_or(false) {
        return Ok(());
    }
    ledger_tx(path, owner, now_ms, jump_mark_ms, move |file| {
        let mut changed = false;
        for entry in &mut file.entries {
            if entry.kind == LedgerKind::OnScreen
                && entry.state == LedgerState::Active
                && entry.foreground_until_ms != 0
            {
                entry.foreground_until_ms = 0;
                let deadline = now_ms.saturating_add(RELAY_REVOKE_AFTER_CLOSE_MS);
                entry.relay_revoke_at_ms = if entry.relay_revoke_at_ms == 0 {
                    deadline
                } else {
                    entry.relay_revoke_at_ms.min(deadline)
                };
                changed = true;
            }
        }
        Ok(((), changed))
    })
}

pub(crate) fn ledger_screen_closed(
    path: &Path,
    owner: PublicKey,
    invite_id: [u8; 32],
    now_wall_ms: Option<u64>,
    jump_mark_ms: u64,
) -> Result<()> {
    let now_ms = now_wall_ms.unwrap_or(0);
    ledger_tx(path, owner, now_ms, jump_mark_ms, move |file| {
        let Some(entry) = ledger_find(file, &invite_id) else {
            return Ok(((), false));
        };
        if entry.state == LedgerState::Active {
            let mut changed = entry.foreground_until_ms != 0;
            entry.foreground_until_ms = 0;
            if entry.kind == LedgerKind::OnScreen && entry.relay_revoke_at_ms == 0 {
                entry.relay_revoke_at_ms = now_ms.saturating_add(RELAY_REVOKE_AFTER_CLOSE_MS);
                changed = true;
            }
            return Ok(((), changed));
        }
        Ok(((), false))
    })
}

/// Shared with `internet/invites.rs`: approving a `pwi1` request consumes its invite through
/// the same lock and ledger before the `Approval` (`pwa1`) is created.
///
/// M3: the ledger records `consumed_by = request id`, so retrying the same request after a
/// failure/crash succeeds. A request received before an on-screen invite's 15-minute revoke
/// deadline can still be approved (D5).
pub(crate) fn ledger_consume_for_internet(
    path: &Path,
    owner: PublicKey,
    invite_id: [u8; 32],
    request_id: &str,
    received_at_ms: u64,
    now_ms: u64,
    jump_mark_ms: u64,
) -> Result<()> {
    ledger_tx(path, owner, now_ms, jump_mark_ms, move |file| {
        if let Some(entry) = ledger_find(file, &invite_id) {
            if entry.state == LedgerState::Consumed
                && entry.consumed_by.as_deref() == Some(request_id)
            {
                return Ok(((), false));
            }
            let received_before_revoke = entry.kind == LedgerKind::OnScreen
                && entry.relay_revoke_at_ms != 0
                && received_at_ms <= entry.relay_revoke_at_ms
                && matches!(entry.state, LedgerState::Active | LedgerState::Revoked);
            ensure!(
                entry.state == LedgerState::Active || received_before_revoke,
                "invite already used or revoked"
            );
            entry.state = LedgerState::Consumed;
            entry.consumed_by = Some(request_id.to_owned());
            entry.foreground_until_ms = 0;
            return Ok(((), true));
        }
        // An internet invite created before the ledger existed: leave a consumed tombstone so
        // PWP1 can never accept the same invite_id later.
        let hex_id = hex::encode(invite_id);
        if file.entries.len() >= MAX_LEDGER_ENTRIES && !ledger_evict_one(file, now_ms) {
            bail!("too_many_pairings");
        }
        file.entries.push(LedgerEntry {
            invite_id: hex_id,
            kind: LedgerKind::RemoteOnly,
            state: LedgerState::Consumed,
            foreground_until_ms: 0,
            relay_revoke_at_ms: 0,
            challenged_count: 0,
            seen_requests: Vec::new(),
            first_a_pk: None,
            created_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(OFFER_LIFETIME_MS),
            consumed_by: Some(request_id.to_owned()),
        });
        Ok(((), true))
    })
}

pub(crate) fn ledger_entry(
    path: &Path,
    owner: PublicKey,
    invite_id: [u8; 32],
    now_ms: u64,
    jump_mark_ms: u64,
) -> Result<Option<LedgerEntry>> {
    ledger_tx(path, owner, now_ms, jump_mark_ms, move |file| {
        Ok((ledger_find(file, &invite_id).cloned(), false))
    })
}

/// Test only: read the ledger entry for an invite id.
#[cfg(test)]
pub(crate) fn test_ledger_entry(
    path: &Path,
    owner: PublicKey,
    invite_id: [u8; 32],
) -> Option<LedgerEntry> {
    ledger_entry(
        path,
        owner,
        invite_id,
        crate::outbox::now_ms().unwrap_or(0),
        0,
    )
    .ok()?
}

/// True when this internet invite id is an on-screen code in the shared ledger (true for
/// `pair_qr_create` and refreshed codes; false for share links and 0.3.26 links).
pub(crate) fn ledger_invite_on_screen(
    path: &Path,
    owner: PublicKey,
    invite_id: [u8; 32],
    now_ms: u64,
    jump_mark_ms: u64,
) -> bool {
    ledger_tx(path, owner, now_ms, jump_mark_ms, |file| {
        let hex_id = hex::encode(invite_id);
        let on_screen = file
            .entries
            .iter()
            .any(|e| e.invite_id == hex_id && e.kind == LedgerKind::OnScreen);
        Ok((on_screen, false))
    })
    .unwrap_or(false)
}

/// D5: on-screen internet invites whose 15-minute post-close relay window elapsed; their relay
/// inboxes are closed (already-received requests stay approvable).
fn ledger_revoked_on_screen_ids(
    path: &Path,
    owner: PublicKey,
    now_ms: u64,
    jump_mark_ms: u64,
) -> Vec<[u8; 32]> {
    ledger_tx(path, owner, now_ms, jump_mark_ms, |file| {
        let ids = file
            .entries
            .iter()
            .filter(|e| {
                e.kind == LedgerKind::OnScreen
                    && e.state == LedgerState::Revoked
                    && e.relay_revoke_at_ms != 0
            })
            .filter_map(|e| hex::decode(&e.invite_id).ok())
            .filter_map(|b| <[u8; 32]>::try_from(b).ok())
            .collect();
        Ok((ids, false))
    })
    .unwrap_or_default()
}

// ---- Pending file (Phone A) --------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PendingState {
    Checking,
    Challenged,
    Completed,
}

#[derive(Clone, Serialize, Deserialize)]
struct PendingEntry {
    b_pk: PublicKey,
    invite_id: String,
    secret: PairSecret,
    nonce_a: String,
    sent_req_hashes: Vec<String>,
    nonce_b: Option<String>,
    chosen_req_hash: Option<String>,
    match_code: Option<u32>,
    name: String,
    a_name: String,
    a_desc: String,
    also_internet: bool,
    /// Tri-state internet decision for this pairing: `Some(true)` = on, `Some(false)` = explicit
    /// off, `None` = switch not shown (repair/re-scan or legacy record; nothing declined at start).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    internet_choice: Option<bool>,
    /// True when the switch was not shown for a saved-contact repair/re-scan.
    internet_unchanged: bool,
    state: PendingState,
    created_wall_ms: u64,
    expires_wall_ms: u64,
    contact_saved: bool,
    acked: bool,
    /// A newer scan of the same person replaced this open row. It stays hidden from
    /// `pair_status` and does not count toward the scan limit, but a late `PairConfirm` for
    /// this session still completes safely and pins the other phone's contact.
    superseded: bool,
}

/// E-121 far-apart completion not yet acknowledged by `pair_saved`: same `completed`
/// OutgoingRow shape as an in-person completion, durable across restarts.
impl PendingEntry {
    fn internet_choice(&self) -> Option<bool> {
        if let Some(choice) = self.internet_choice {
            Some(choice)
        } else if self.internet_unchanged {
            None
        } else if self.also_internet {
            Some(true)
        } else {
            None
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct FarCompletedEntry {
    invite_id: String,
    public_key: PublicKey,
    name: String,
    created_wall_ms: u64,
    expires_wall_ms: u64,
    contact_saved: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct PendingFile {
    version: u32,
    owner: PublicKey,
    entries: Vec<PendingEntry>,
    far_completed: Vec<FarCompletedEntry>,
    saved_wall_ms: Option<u64>,
}

impl PendingFile {
    fn empty(owner: PublicKey) -> Self {
        Self {
            version: PAIR_FILE_VERSION,
            owner,
            entries: Vec::new(),
            far_completed: Vec::new(),
            saved_wall_ms: None,
        }
    }
    fn load(
        path: &Path,
        owner: PublicKey,
        now_wall_ms: Option<u64>,
        jump_mark_ms: u64,
    ) -> Result<Self> {
        let existed = path.try_exists().unwrap_or(false);
        let mut file: Self = match read_pair_file::<Self>(path, PENDING_LIMIT)? {
            Some(file) => {
                ensure!(
                    file.version == PAIR_FILE_VERSION && file.owner == owner,
                    "pairing pending file belongs to another identity or version"
                );
                file
            }
            None => Self::empty(owner),
        };
        let mut changed = false;
        if let Some(now) = now_wall_ms {
            let restart = file.saved_wall_ms.is_none_or(|saved| saved < jump_mark_ms);
            if restart {
                for entry in &mut file.entries {
                    if !matches!(entry.state, PendingState::Completed) || !entry.contact_saved {
                        entry.created_wall_ms = now;
                        entry.expires_wall_ms = now.saturating_add(INVITE_LIFETIME_MS);
                        changed = true;
                    }
                }
                file.saved_wall_ms = Some(now);
                changed |= existed;
            }
            let before = file.entries.len();
            file.entries.retain(|entry| match entry.state {
                // Saved + acked records may expire; an unsaved record never expires.
                PendingState::Completed => {
                    !(entry.contact_saved && entry.acked && entry.expires_wall_ms <= now)
                }
                PendingState::Checking | PendingState::Challenged => entry.expires_wall_ms > now,
            });
            changed |= file.entries.len() != before;
            while file.entries.len() > MAX_PENDING_ENTRIES {
                // Prefer dropping saved completed ack-cache rows, never an unsaved record.
                if let Some(pos) = file
                    .entries
                    .iter()
                    .position(|e| e.state == PendingState::Completed && e.contact_saved && e.acked)
                {
                    file.entries.remove(pos);
                } else {
                    break;
                }
                changed = true;
            }
            let far_before = file.far_completed.len();
            file.far_completed.retain(|entry| !entry.contact_saved);
            changed |= file.far_completed.len() != far_before;
            while file.far_completed.len() > MAX_FAR_COMPLETED_ENTRIES {
                file.far_completed.remove(0);
                changed = true;
            }
        }
        if changed {
            if file.entries.is_empty() && file.far_completed.is_empty() {
                remove_pair_file_checked(path)?;
            } else {
                file.save(path, owner.node_id())?;
            }
        }
        Ok(file)
    }
    fn save(&self, path: &Path, owner: NodeId) -> Result<()> {
        if self.entries.is_empty() && self.far_completed.is_empty() {
            remove_pair_file_checked(path)?;
            return Ok(());
        }
        write_pair_file(path, owner, self, PENDING_LIMIT)
    }
}

// ---- Finishing file (Phone B) ------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
struct FinishingEntry {
    invite_id: String,
    a_pk: PublicKey,
    secret: PairSecret,
    nonce_a: String,
    nonce_b: String,
    req_hash: String,
    confirm_inner: String,
    also_internet: bool,
    /// Tri-state internet decision for this pairing: `Some(true)` = on, `Some(false)` = explicit
    /// off, `None` = switch not shown (repair/re-scan or legacy record; nothing declined at start).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    internet_choice: Option<bool>,
    name: String,
    contact_saved: bool,
    repair: bool,
    acked: bool,
    one_sided: bool,
    created_wall_ms: u64,
    expires_wall_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct FinishingFile {
    version: u32,
    owner: PublicKey,
    entries: Vec<FinishingEntry>,
    saved_wall_ms: Option<u64>,
}

impl FinishingFile {
    fn empty(owner: PublicKey) -> Self {
        Self {
            version: PAIR_FILE_VERSION,
            owner,
            entries: Vec::new(),
            saved_wall_ms: None,
        }
    }
    fn load(
        path: &Path,
        owner: PublicKey,
        now_wall_ms: Option<u64>,
        jump_mark_ms: u64,
    ) -> Result<Self> {
        let existed = path.try_exists().unwrap_or(false);
        let mut file: Self = match read_pair_file::<Self>(path, FINISHING_LIMIT)? {
            Some(file) => {
                ensure!(
                    file.version == PAIR_FILE_VERSION && file.owner == owner,
                    "pairing finishing file belongs to another identity or version"
                );
                file
            }
            None => Self::empty(owner),
        };
        let mut changed = false;
        if let Some(now) = now_wall_ms {
            let restart = file.saved_wall_ms.is_none_or(|saved| saved < jump_mark_ms);
            if restart {
                for entry in &mut file.entries {
                    if !entry.one_sided && !entry.acked {
                        entry.expires_wall_ms = now.saturating_add(INVITE_LIFETIME_MS);
                        changed = true;
                    }
                }
                file.saved_wall_ms = Some(now);
                changed |= existed;
            }
            let mut keep = Vec::with_capacity(file.entries.len());
            for mut entry in file.entries {
                if entry.acked && entry.contact_saved {
                    changed = true;
                    continue;
                }
                if !entry.acked && !entry.one_sided && entry.expires_wall_ms <= now {
                    // D4: 24 h without an ack: stop retries, keep the contact and a durable
                    // one_sided row until authenticated new traffic or deletion.
                    entry.one_sided = true;
                    changed = true;
                }
                keep.push(entry);
            }
            file.entries = keep;
            while file.entries.iter().filter(|entry| entry.one_sided).count()
                > MAX_ONE_SIDED_ENTRIES
            {
                let Some(pos) = file
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| entry.one_sided)
                    .min_by_key(|(_, entry)| entry.created_wall_ms)
                    .map(|(pos, _)| pos)
                else {
                    break;
                };
                file.entries.remove(pos);
                changed = true;
            }
        }
        if changed {
            if file.entries.is_empty() {
                remove_pair_file_checked(path)?;
            } else {
                file.save(path, owner.node_id())?;
            }
        }
        Ok(file)
    }
    fn save(&self, path: &Path, owner: NodeId) -> Result<()> {
        if self.entries.is_empty() {
            remove_pair_file_checked(path)?;
            return Ok(());
        }
        write_pair_file(path, owner, self, FINISHING_LIMIT)
    }
}

// ---- Durable internet-decline file (D2/F4) -----------------------------------

#[derive(Clone, Serialize, Deserialize)]
struct DeclinesFile {
    version: u32,
    owner: PublicKey,
    entries: Vec<PublicKey>,
    saved_wall_ms: Option<u64>,
}

impl DeclinesFile {
    fn empty(owner: PublicKey) -> Self {
        Self {
            version: PAIR_FILE_VERSION,
            owner,
            entries: Vec::new(),
            saved_wall_ms: None,
        }
    }
    fn load(path: &Path, owner: PublicKey) -> Result<Self> {
        match read_pair_file::<Self>(path, PENDING_LIMIT)? {
            Some(file) => {
                ensure!(
                    file.version == PAIR_FILE_VERSION && file.owner == owner,
                    "pairing decline file belongs to another identity or version"
                );
                Ok(file)
            }
            None => Ok(Self::empty(owner)),
        }
    }
    fn save(&self, path: &Path, owner: NodeId) -> Result<()> {
        if self.entries.is_empty() {
            remove_pair_file_checked(path)?;
            return Ok(());
        }
        write_pair_file(path, owner, self, PENDING_LIMIT)
    }
}

// ---- Durable deleted/blocked marker (crash-safe cleanup) ---------------------

const MAX_FORGOTTEN: usize = 256;

#[derive(Clone, Serialize, Deserialize)]
struct ForgottenFile {
    version: u32,
    owner: PublicKey,
    entries: Vec<NodeId>,
}

impl ForgottenFile {
    fn load(path: &Path, owner: PublicKey) -> Result<Self> {
        match read_pair_file::<Self>(path, PENDING_LIMIT)? {
            Some(file) => {
                ensure!(
                    file.version == PAIR_FILE_VERSION && file.owner == owner,
                    "pairing forgotten file belongs to another identity or version"
                );
                Ok(file)
            }
            None => Ok(Self {
                version: PAIR_FILE_VERSION,
                owner,
                entries: Vec::new(),
            }),
        }
    }
    fn save(&self, path: &Path, owner: NodeId) -> Result<()> {
        if self.entries.is_empty() {
            remove_pair_file_checked(path)?;
            return Ok(());
        }
        write_pair_file(path, owner, self, PENDING_LIMIT)
    }
}

fn forgotten_lock_for(path: &Path) -> Arc<Mutex<()>> {
    let mut map = FORGOTTEN_LOCKS.lock().unwrap();
    map.retain(|_, lock| Arc::strong_count(lock) > 1);
    map.entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn forgotten_add(path: &Path, owner: PublicKey, id: NodeId) -> Result<()> {
    let lock = forgotten_lock_for(path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = ForgottenFile::load(path, owner)?;
    if file.entries.contains(&id) {
        return Ok(());
    }
    if file.entries.len() >= MAX_FORGOTTEN {
        file.entries.remove(0);
    }
    file.entries.push(id);
    file.save(path, owner.node_id())
}

fn forgotten_remove_locked(path: &Path, owner: PublicKey, id: NodeId) -> Result<()> {
    let mut file = ForgottenFile::load(path, owner)?;
    let before = file.entries.len();
    file.entries.retain(|entry| *entry != id);
    if file.entries.len() != before {
        file.save(path, owner.node_id())?;
    }
    Ok(())
}

fn forgotten_remove(path: &Path, owner: PublicKey, id: NodeId) -> Result<()> {
    let lock = forgotten_lock_for(path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    forgotten_remove_locked(path, owner, id)
}

fn forgotten_list(path: &Path, owner: PublicKey) -> Result<Vec<NodeId>> {
    let lock = forgotten_lock_for(path);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    Ok(ForgottenFile::load(path, owner)?.entries)
}

// ---- Ephemeral runtime state -------------------------------------------------

struct QrSession {
    invite_id: [u8; 32],
    secret: PairSecret,
    kind: LedgerKind,
    name: String,
    text: String,
    expires_sec: u64,
    clockless_deadline_mono: Option<u64>,
    screen_open: bool,
    foreground_until_mono: u64,
    closed_at_mono: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum QrCheck {
    Foreground,
    Grace,
    Closed,
    Expired,
}

struct IncomingSession {
    invite_id: [u8; 32],
    req_hash: [u8; 32],
    a_pk: PublicKey,
    nonce_a: [u8; 16],
    nonce_b: [u8; 16],
    secret: PairSecret,
    challenge_inner: [u8; 192],
    session_id: String,
    code: u32,
    name: String,
    a_desc: Vec<u8>,
    wrong_attempts: u8,
    expires_mono: u64,
    link_binding: [u8; 32],
    handle: Option<OutboundHandle>,
}

struct RateBucket {
    at: VecDeque<u64>,
    last_seen: u64,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum SendKey {
    Pending {
        invite_id: [u8; 32],
        binding: [u8; 32],
    },
    Finishing {
        invite_id: [u8; 32],
        nonce_a: [u8; 16],
        binding: [u8; 32],
    },
    Challenge {
        invite_id: [u8; 32],
        nonce_a: [u8; 16],
        binding: [u8; 32],
    },
}

#[derive(Default)]
struct PairCounters {
    rate_dropped: u64,
    invalid_dropped: u64,
    replay_retransmits: u64,
    collisions: u64,
    rotations: u64,
}

#[derive(Clone, Copy)]
struct AutoFinishBackoff {
    next_ms: u64,
    delay_ms: u64,
}

struct PairInner {
    qr: Option<QrSession>,
    incoming: Option<IncomingSession>,
    rate: HashMap<[u8; 32], RateBucket>,
    sent: HashMap<SendKey, u64>,
    digit_visible_until: HashMap<[u8; 32], u64>,
    counters: PairCounters,
    needs_tick: bool,
    has_finishing: bool,
    refresh: bool,
}

pub(crate) struct PairRuntime {
    ledger_path: PathBuf,
    pending_path: PathBuf,
    finishing_path: PathBuf,
    declines_path: PathBuf,
    forgotten_path: PathBuf,
    owner: PublicKey,
    started: Instant,
    boot_base_ms: Option<u64>,
    mono_skew_ms: AtomicU64,
    wall_anchor: Mutex<Option<(u64, u64)>>,
    clock_jump_mark_ms: AtomicU64,
    last_dial_ms: AtomicU64,
    pub(crate) wake: tokio::sync::Notify,
    #[cfg(test)]
    drop_next_send: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_next_qr_rotate: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_next_pin: std::sync::atomic::AtomicBool,
    wall_skew_ms: AtomicI64,
    auto_finish_backoff: Mutex<HashMap<NodeId, AutoFinishBackoff>>,
    #[cfg(test)]
    finish_attempts: AtomicU64,
    #[cfg(test)]
    delete_after_finish_commit: std::sync::atomic::AtomicBool,
    declines_lock: Mutex<()>,
    internet_apply: tokio::sync::Mutex<()>,
    op: Mutex<()>,
    inner: Mutex<PairInner>,
    /// The person's own card name for pairing codes, links and requests. Empty until the app
    /// sets it; never the general node name (which may be a shared default such as "Android").
    card_name: Mutex<String>,
}

fn boot_ms() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: ts is a valid writable timespec; CLOCK_BOOTTIME includes deep sleep.
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } == 0 {
            return Some(
                (ts.tv_sec as u64)
                    .saturating_mul(1000)
                    .saturating_add((ts.tv_nsec as u64) / 1_000_000),
            );
        }
    }
    None
}

impl PairInner {
    fn note_sent(&mut self, key: SendKey, now_ms: u64) {
        self.sent
            .retain(|_, at| now_ms.saturating_sub(*at) < INVITE_LIFETIME_MS);
        if self.sent.len() >= 128
            && !self.sent.contains_key(&key)
            && let Some(old) = self
                .sent
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(key, _)| key.clone())
        {
            self.sent.remove(&old);
        }
        self.sent.insert(key, now_ms);
    }
}

impl PairRuntime {
    pub(crate) fn new(control_socket: &Path, owner: PublicKey) -> Result<Self> {
        Ok(Self {
            ledger_path: storage::state_path(control_socket, ".pair-invites.json")?,
            pending_path: storage::state_path(control_socket, ".pair-pending.json")?,
            finishing_path: storage::state_path(control_socket, ".pair-finishing.json")?,
            declines_path: storage::state_path(control_socket, ".pair-declines.json")?,
            forgotten_path: storage::state_path(control_socket, ".pair-forgotten.json")?,
            owner,
            started: Instant::now(),
            boot_base_ms: boot_ms(),
            mono_skew_ms: AtomicU64::new(0),
            wall_anchor: Mutex::new(None),
            clock_jump_mark_ms: AtomicU64::new(0),
            last_dial_ms: AtomicU64::new(0),
            wake: tokio::sync::Notify::new(),
            #[cfg(test)]
            drop_next_send: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_next_qr_rotate: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_next_pin: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            finish_attempts: AtomicU64::new(0),
            #[cfg(test)]
            delete_after_finish_commit: std::sync::atomic::AtomicBool::new(false),
            wall_skew_ms: AtomicI64::new(0),
            auto_finish_backoff: Mutex::new(HashMap::new()),
            declines_lock: Mutex::new(()),
            internet_apply: tokio::sync::Mutex::new(()),
            op: Mutex::new(()),
            inner: Mutex::new(PairInner {
                qr: None,
                incoming: None,
                rate: HashMap::new(),
                sent: HashMap::new(),
                digit_visible_until: HashMap::new(),
                counters: PairCounters::default(),
                needs_tick: true,
                has_finishing: false,
                refresh: false,
            }),
            card_name: Mutex::new(String::new()),
        })
    }

    fn mono_ms(&self) -> u64 {
        let fallback = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let ms = match (boot_ms(), self.boot_base_ms) {
            (Some(now), Some(base)) if now >= base => now - base,
            _ => fallback,
        };
        ms.saturating_add(self.mono_skew_ms.load(Ordering::Relaxed))
    }

    fn wall_ms(&self) -> Option<u64> {
        let base = crate::outbox::now_ms().ok()?;
        let offset = self.wall_skew_ms.load(Ordering::Relaxed);
        let signed = (base as i128) + (offset as i128);
        if signed < 0 {
            return None;
        }
        let ms = signed.min(u64::MAX as i128) as u64;
        let secs = ms / 1000;
        if !(TRUSTED_WALL_FLOOR_SECS..=u64::from(u32::MAX)).contains(&secs) {
            return None;
        }
        let mono = self.mono_ms();
        let mut anchor = self.wall_anchor.lock().unwrap();
        let jumped = match *anchor {
            Some((aw, am)) => {
                let expected = aw.saturating_add(mono.saturating_sub(am));
                let delta = (ms as i128) - (expected as i128);
                if delta > MAX_CLOCK_JUMP_MS as i128 {
                    *anchor = Some((ms, mono));
                    true
                } else if delta < -(MAX_CLOCK_JUMP_MS as i128) {
                    *anchor = Some((ms, mono));
                    false
                } else {
                    false
                }
            }
            None => {
                *anchor = Some((ms, mono));
                false
            }
        };
        if jumped {
            self.clock_jump_mark_ms.store(ms, Ordering::Relaxed);
        }
        Some(ms)
    }

    fn jump_mark(&self) -> u64 {
        self.clock_jump_mark_ms.load(Ordering::Relaxed)
    }

    fn declines(&self) -> Result<Vec<PublicKey>> {
        let _guard = self.declines_lock.lock().unwrap();
        let file = DeclinesFile::load(&self.declines_path, self.owner)?;
        Ok(file.entries)
    }

    /// Add `pin` to the durable internet-decline queue. Returns `Ok(true)` if newly added.
    fn add_decline(&self, pin: PublicKey) -> Result<bool> {
        let now_wall = self.wall_ms();
        let _guard = self.declines_lock.lock().unwrap();
        let mut file = DeclinesFile::load(&self.declines_path, self.owner)?;
        if file.entries.contains(&pin) {
            return Ok(false);
        }
        if file.entries.len() >= MAX_DECLINES {
            bail!("pair decline list full");
        }
        file.entries.push(pin);
        file.saved_wall_ms = now_wall;
        file.save(&self.declines_path, self.owner.node_id())?;
        Ok(true)
    }

    fn clear_decline(&self, pin: PublicKey) -> Result<()> {
        let _guard = self.declines_lock.lock().unwrap();
        let mut file = DeclinesFile::load(&self.declines_path, self.owner)?;
        let before = file.entries.len();
        file.entries.retain(|key| *key != pin);
        if file.entries.len() != before {
            file.save(&self.declines_path, self.owner.node_id())?;
        }
        Ok(())
    }

    fn rate_allow(&self, binding: &[u8; 32], now_mono: u64) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if inner.rate.len() >= MAX_RATE_LINKS && !inner.rate.contains_key(binding) {
            // Bound the table: drop the least recently seen link.
            if let Some(oldest) = inner
                .rate
                .iter()
                .min_by_key(|(_, bucket)| bucket.last_seen)
                .map(|(key, _)| *key)
            {
                inner.rate.remove(&oldest);
            }
        }
        let bucket = inner.rate.entry(*binding).or_insert_with(|| RateBucket {
            at: VecDeque::new(),
            last_seen: now_mono,
        });
        bucket.last_seen = now_mono;
        while bucket
            .at
            .front()
            .is_some_and(|at| now_mono.saturating_sub(*at) >= RATE_WINDOW_MS)
        {
            bucket.at.pop_front();
        }
        if bucket.at.len() >= RATE_MAX_FRAMES {
            inner.counters.rate_dropped += 1;
            return false;
        }
        bucket.at.push_back(now_mono);
        true
    }

    fn increment_invalid(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.counters.invalid_dropped += 1;
    }
}

impl State {
    fn pair_owner_key(&self) -> PublicKey {
        self.identity.public_key()
    }

    fn pair_now_sec(&self) -> Option<u64> {
        self.pair.wall_ms().map(|ms| ms / 1000)
    }

    fn pair_store(&self) -> Option<crate::internet::transport_store::TransportStore> {
        self.internet_store.lock().unwrap().clone()
    }

    async fn pair_send(&self, handle: &OutboundHandle, frame: Vec<u8>) {
        #[cfg(test)]
        if self.pair.drop_next_send.swap(false, Ordering::Relaxed) {
            return;
        }
        if !handle.is_closed() {
            let _ = handle.queue_frame(frame).await;
        }
    }

    pub(crate) fn pair_jump_mark(&self) -> u64 {
        let _ = self.pair.wall_ms();
        self.pair.jump_mark()
    }

    fn pair_ledger_entry(&self, invite_id: &[u8; 32]) -> Result<Option<LedgerEntry>> {
        let now_ms = self.pair.wall_ms().unwrap_or(0);
        ledger_entry(
            &self.pair.ledger_path,
            self.pair_owner_key(),
            *invite_id,
            now_ms,
            self.pair.jump_mark(),
        )
    }

    // ---- Transport allow-list and sending ------------------------------------

    /// Strict 1-hop allow-list (N5): `nearby_eligible` (Bluetooth, Direct Wi-Fi, local on-link
    /// LAN) on a discovery link, never `other`, fixed/manual routes, public relays or internet
    /// relays. PWP1 is never forwarded.
    /// N5: a LAN peer must actually be on-link (same local subnet or link-local), not merely a
    /// private address, and a manual `link_up` is held to the same rule.
    fn pair_on_link_ip(ip: IpAddr) -> bool {
        #[cfg(test)]
        if ip.is_loopback() {
            return true;
        }
        if ip.is_loopback() {
            return false;
        }
        match ip {
            IpAddr::V4(v4) => {
                if v4.is_link_local() {
                    return true;
                }
                #[cfg(unix)]
                unsafe {
                    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
                    if libc::getifaddrs(&mut list) != 0 {
                        return false;
                    }
                    let mut cur = list;
                    let target = u32::from(v4);
                    let mut found = false;
                    while !cur.is_null() {
                        let ifa = &*cur;
                        if !ifa.ifa_addr.is_null()
                            && !ifa.ifa_netmask.is_null()
                            && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET
                        {
                            let addr = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                            let mask = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                            let a = u32::from(std::net::Ipv4Addr::from(u32::from_be(
                                addr.sin_addr.s_addr,
                            )));
                            let m = u32::from_be(mask.sin_addr.s_addr);
                            if (target & m) == (a & m) {
                                found = true;
                                break;
                            }
                        }
                        cur = (*cur).ifa_next;
                    }
                    libc::freeifaddrs(list);
                    found
                }
                #[cfg(not(unix))]
                false
            }
            IpAddr::V6(v6) => {
                if v6.is_unicast_link_local() {
                    return true;
                }
                #[cfg(unix)]
                unsafe {
                    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
                    if libc::getifaddrs(&mut list) != 0 {
                        return false;
                    }
                    let mut cur = list;
                    let mut found = false;
                    while !cur.is_null() {
                        let ifa = &*cur;
                        if !ifa.ifa_addr.is_null()
                            && !ifa.ifa_netmask.is_null()
                            && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET6
                        {
                            let addr = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                            let mask = &*(ifa.ifa_netmask as *const libc::sockaddr_in6);
                            let a = std::net::Ipv6Addr::from(addr.sin6_addr.s6_addr);
                            let m = mask.sin6_addr.s6_addr;
                            let t = v6.octets();
                            let ao = a.octets();
                            if t.iter()
                                .zip(ao.iter())
                                .zip(m.iter())
                                .all(|((t, a), m)| (t & m) == (a & m))
                            {
                                found = true;
                                break;
                            }
                        }
                        cur = (*cur).ifa_next;
                    }
                    libc::freeifaddrs(list);
                    found
                }
                #[cfg(not(unix))]
                false
            }
        }
    }

    pub(crate) fn pair_link_allowed(
        &self,
        ctx: &LinkContext,
        tcp: Option<DiscoveryTcpArrival>,
    ) -> bool {
        if self.public_relay {
            return false;
        }
        let Some(rt) = &self.discovery else {
            return false;
        };
        let link = ctx
            .discovery_link()
            .or_else(|| tcp.and_then(|arrival| rt.tcp_arrival(arrival)));
        let Some(link) = link else {
            return false;
        };
        let Some(entry) = rt.link_entry(link) else {
            return false;
        };
        let kind = LinkKind::from(entry.kind);
        if !crate::node::nearby::nearby_eligible(kind, Some(&entry)) {
            return false;
        }
        match &entry.target {
            DiscoveryTarget::Adapter { .. } => true,
            DiscoveryTarget::Tcp { address, .. } => Self::pair_on_link_ip(address.ip()),
        }
    }

    fn pair_live_links_now(&self) -> Vec<(LinkId, [u8; 32], OutboundHandle)> {
        let Some(rt) = &self.discovery else {
            return Vec::new();
        };
        let entries = rt.links.lock().unwrap().clone();
        let mut out = Vec::new();
        for entry in entries {
            if self.public_relay
                || !crate::node::nearby::nearby_eligible(LinkKind::from(entry.kind), Some(&entry))
            {
                continue;
            }
            let handle = match &entry.target {
                DiscoveryTarget::Adapter { slot, .. } => {
                    self.links.lookup_adapter(slot, None).ok().flatten()
                }
                DiscoveryTarget::Tcp {
                    address,
                    expected_peer,
                } => self
                    .links
                    .live_tcp(*address, *expected_peer)
                    .or_else(|| self.links.inbound_tcp(address.ip())),
            };
            if let Some(handle) = handle
                && !handle.is_closed()
            {
                out.push((entry.id, *handle.context().binding().as_bytes(), handle));
            }
        }
        out
    }

    /// Live eligible links for sending, dialling local TCP discovery links when not yet open.
    async fn pair_connect_links(&self) -> Vec<(LinkId, [u8; 32], OutboundHandle)> {
        let Some(rt) = &self.discovery else {
            return Vec::new();
        };
        let entries = rt.links.lock().unwrap().clone();
        let mut out = Vec::new();
        for entry in entries {
            if self.public_relay
                || !crate::node::nearby::nearby_eligible(LinkKind::from(entry.kind), Some(&entry))
            {
                continue;
            }
            let handle = match &entry.target {
                DiscoveryTarget::Adapter { slot, .. } => {
                    self.links.lookup_adapter(slot, None).ok().flatten()
                }
                DiscoveryTarget::Tcp {
                    address,
                    expected_peer,
                } => {
                    if let Some(handle) = self
                        .links
                        .live_tcp(*address, *expected_peer)
                        .or_else(|| self.links.inbound_tcp(address.ip()))
                    {
                        Some(handle)
                    } else {
                        self.links.ensure_hop(*address, *expected_peer).await.ok()
                    }
                }
            };
            if let Some(handle) = handle
                && !handle.is_closed()
            {
                out.push((entry.id, *handle.context().binding().as_bytes(), handle));
            }
        }
        out
    }

    // ---- Owner commands --------------------------------------------------------

    pub(super) fn pair_set_own_name(&self, name: &str) -> Result<Value> {
        self.ensure_not_personal("pair contacts")?;
        let cleaned = clean_own_name(name);
        *self.pair.card_name.lock().unwrap() = cleaned.clone();
        if let Ok(runtime) = self.nearby_arc() {
            let mut inner = runtime.inner.lock().unwrap();
            let own = if cleaned.is_empty() {
                None
            } else {
                Some(cleaned.clone())
            };
            let _ = inner.ask.state.set_own_card_name(own);
        }
        Ok(json!({"name": cleaned}))
    }

    fn pair_card_name(&self) -> String {
        clean_own_name(&self.pair.card_name.lock().unwrap())
    }

    #[allow(clippy::too_many_arguments)]
    fn pair_mint_qr_locked(
        &self,
        now_mono: u64,
        _now_wall: Option<u64>,
        kind: LedgerKind,
        invite_id: [u8; 32],
        secret: [u8; 32],
        text: String,
        created_sec: u64,
        expires_sec: u64,
        now_ms: u64,
    ) -> Result<QrSession> {
        let name = self.pair_card_name();
        let expires_at_ms = if expires_sec != 0 {
            expires_sec.saturating_mul(1000)
        } else {
            now_ms.saturating_add(CLOCKLESS_TTL_MS)
        };
        let created_at_ms = if created_sec != 0 {
            created_sec.saturating_mul(1000)
        } else {
            now_ms
        };
        ledger_register_qr(
            &self.pair.ledger_path,
            self.pair_owner_key(),
            invite_id,
            kind,
            created_at_ms,
            expires_at_ms,
            now_ms.saturating_add(FOREGROUND_WINDOW_MS),
            now_ms,
            self.pair.jump_mark(),
        )?;
        Ok(QrSession {
            invite_id,
            secret: PairSecret::new(secret),
            kind,
            name,
            text,
            expires_sec,
            clockless_deadline_mono: (expires_sec == 0)
                .then(|| now_mono.saturating_add(CLOCKLESS_TTL_MS)),
            screen_open: true,
            foreground_until_mono: now_mono.saturating_add(FOREGROUND_WINDOW_MS),
            closed_at_mono: None,
        })
    }

    fn pair_rotate_qr_locked(
        &self,
        now_mono: u64,
        now_wall: Option<u64>,
    ) -> Result<Option<QrSession>> {
        let now_ms = now_wall.unwrap_or(0);
        let invite_id = *random_secret();
        let secret = random_nonzero_secret();
        let created = now_wall.map(|ms| ms / 1000).unwrap_or(0);
        let expires = if created == 0 { 0 } else { created + 86_400 };
        let name = self.pair_card_name();
        let invite = NearbyInvite {
            identity: self.pair_owner_key(),
            invite_id,
            created,
            expires,
            secret: zeroize::Zeroizing::new(secret),
            name,
        };
        let text = invite.export(&self.identity)?.to_string();
        let qr = self.pair_mint_qr_locked(
            now_mono,
            now_wall,
            LedgerKind::OfflineOnly,
            invite_id,
            secret,
            text,
            created,
            expires,
            now_ms,
        )?;
        Ok(Some(qr))
    }

    pub(super) async fn pair_qr_create(&self, internet_invite: Option<&str>) -> Result<Value> {
        self.ensure_not_personal("pair contacts")?;
        let now_mono = self.pair.mono_ms();
        let now_wall = self.pair.wall_ms();
        let now_ms = now_wall.unwrap_or(0);
        let _op = self.pair.op.lock().unwrap();
        let qr = match internet_invite {
            Some(text) => {
                let (invite, secret) =
                    pathweft_core::pair::import_internet_invite_without_clock(text)
                        .map_err(|_| anyhow!("invalid internet invite"))?;
                ensure!(
                    invite.identity == self.pair_owner_key(),
                    "internet invite belongs to another identity"
                );
                ensure!(text.len() <= 4096, "internet invite text too long");
                let created = invite.created;
                let expires = invite.expires;
                self.pair_mint_qr_locked(
                    now_mono,
                    now_wall,
                    LedgerKind::OnScreen,
                    invite.invite_id,
                    *secret,
                    text.to_owned(),
                    created,
                    expires,
                    now_ms,
                )?
            }
            None => loop {
                let invite_id = *random_secret();
                let secret = random_nonzero_secret();
                let created = now_wall.map(|ms| ms / 1000).unwrap_or(0);
                let expires = if created == 0 { 0 } else { created + 86_400 };
                let name = self.pair_card_name();
                let invite = NearbyInvite {
                    identity: self.pair_owner_key(),
                    invite_id,
                    created,
                    expires,
                    secret: zeroize::Zeroizing::new(secret),
                    name,
                };
                let text = invite.export(&self.identity)?.to_string();
                match self.pair_mint_qr_locked(
                    now_mono,
                    now_wall,
                    LedgerKind::OfflineOnly,
                    invite_id,
                    secret,
                    text,
                    created,
                    expires,
                    now_ms,
                ) {
                    Ok(qr) => break qr,
                    Err(error) if error.to_string().contains("already used") => continue,
                    Err(error) => return Err(error),
                }
            },
        };
        let reply = {
            let mut inner = self.pair.inner.lock().unwrap();
            inner.incoming = None;
            inner.refresh = false;
            let mut detail = qr_json(&qr, QrCheck::Foreground, now_mono);
            detail["refresh"] = json!(false);
            inner.qr = Some(qr);
            inner.needs_tick = true;
            detail
        };
        Ok(reply)
    }

    pub(super) async fn pair_scan(
        &self,
        text: &str,
        source: PairSource,
        also_internet: Option<bool>,
    ) -> Result<Value> {
        self.ensure_not_personal("pair contacts")?;
        let now_mono = self.pair.mono_ms();
        let now_wall = self.pair.wall_ms();
        let now_ms = now_wall.unwrap_or(0);

        // Internet invite link: the only internet invite form.
        let is_internet = text.starts_with(INVITE_LINK_PREFIX);
        let (b_pk, invite_id, secret, name, format) = if is_internet {
            let claimed =
                pathweft_core::pair::extract_invite_link_parts(text).and_then(|(_, name)| name);
            let (invite, secret) = pathweft_core::pair::import_internet_invite_without_clock(text)
                .map_err(|_| anyhow!("invalid pairing invite"))?;
            if source == PairSource::Paste {
                return Ok(json!({
                    "kind": "internet_invite",
                    "public_key": invite.identity,
                    "contact": invite.identity.node_id(),
                    "invite_id": hex::encode(invite.invite_id),
                    "relays": invite.relays,
                    "expires": invite.expires,
                    "name": claimed.unwrap_or_default(),
                }));
            }
            (
                invite.identity,
                invite.invite_id,
                *secret,
                claimed.unwrap_or_default(),
                "internet_invite",
            )
        } else {
            let invite = NearbyInvite::import_without_clock(text)?;
            if source == PairSource::Paste {
                bail!("scan_in_person");
            }
            let secret = *invite.secret;
            (
                invite.identity,
                invite.invite_id,
                secret,
                invite.name,
                "nearby_invite",
            )
        };
        ensure!(b_pk != self.pair_owner_key(), "cannot pair with yourself");
        ensure!(!self.is_blocked(&b_pk.node_id()), "person is blocked");
        if let Some(existing) = self.contact(&b_pk.node_id()) {
            ensure!(existing == b_pk, "contact key conflict");
        }
        if secret.iter().all(|b| *b == 0) {
            bail!("pairing secret missing");
        }
        if self.pair_forgotten_set().contains(&b_pk.node_id()) {
            // Finish any interrupted delete cleanup before starting a fresh scan for this key,
            // so a leftover record or stale internet binding can never resurface.
            self.pair_forget_node(b_pk.node_id()).await?;
            self.internet_revoke(b_pk.node_id(), Some(false)).await?;
            let _ = forgotten_remove(&self.pair.forgotten_path, self.pair.owner, b_pk.node_id());
        }

        // LOW b: a repair/re-scan of a saved contact changes internet only when the app
        // sends an explicit switch value (Some(true) or Some(false)); None preserves it.
        let internet_choice = match also_internet {
            Some(value) => Some(value),
            None if self.internet_saved_contact(b_pk) => None,
            None => Some(false),
        };
        let send_internet = internet_choice == Some(true);
        // A's own optional descriptor (only when "Also reach over the internet" is on).
        let a_desc = if send_internet {
            self.pair_descriptor_bytes(b_pk).await
        } else {
            Vec::new()
        };
        let nonce_a = random_nonce16();
        let a_name = self.pair_card_name();

        // Live eligible local links: collect their bindings before saving/sending.
        let links = self.pair_connect_links().await;

        let (frames, detail) = {
            let _op = self.pair.op.lock().unwrap();
            let mut inner = self.pair.inner.lock().unwrap();
            let mut file = PendingFile::load(
                &self.pair.pending_path,
                self.pair_owner_key(),
                now_wall,
                self.pair.jump_mark(),
            )?;
            // H6: drop only Checking records; keep Challenged ones until expiry/cancel.
            file.entries.retain(|entry| {
                matches!(
                    entry.state,
                    PendingState::Challenged | PendingState::Completed
                )
            });
            // A new scan of the same person supersedes older open rows for exactly this key.
            // Keep them hidden so a late PairConfirm still completes safely, but they no
            // longer block a new scan or show as extra rows on the screen.
            for existing in &mut file.entries {
                if existing.b_pk == b_pk
                    && existing.state == PendingState::Challenged
                    && !existing.superseded
                {
                    existing.superseded = true;
                }
            }
            while file.entries.iter().filter(|e| e.superseded).count() > MAX_SUPERSEDED_ENTRIES {
                let Some(pos) = file
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.superseded)
                    .min_by_key(|(_, e)| e.created_wall_ms)
                    .map(|(pos, _)| pos)
                else {
                    break;
                };
                file.entries.remove(pos);
            }
            // Drop oldest saved+acked Completed ack-cache rows first when making room for a scan.
            while file
                .entries
                .iter()
                .filter(|entry| !entry.superseded)
                .count()
                >= MAX_PENDING_ENTRIES
            {
                let Some(pos) = file.entries.iter().position(|entry| {
                    !entry.superseded
                        && entry.state == PendingState::Completed
                        && entry.contact_saved
                        && entry.acked
                }) else {
                    break;
                };
                file.entries.remove(pos);
            }
            if file
                .entries
                .iter()
                .filter(|entry| !entry.superseded)
                .count()
                >= MAX_PENDING_ENTRIES
            {
                bail!("too_many_pairings");
            }
            let mut entry = PendingEntry {
                b_pk,
                invite_id: hex::encode(invite_id),
                secret: PairSecret::new(secret),
                nonce_a: hex::encode(nonce_a),
                sent_req_hashes: Vec::new(),
                nonce_b: None,
                chosen_req_hash: None,
                match_code: None,
                name: name.clone(),
                a_name: a_name.clone(),
                a_desc: hex::encode(&a_desc),
                also_internet: send_internet,
                internet_choice,
                internet_unchanged: internet_choice.is_none(),
                state: PendingState::Checking,
                created_wall_ms: now_ms,
                expires_wall_ms: now_ms.saturating_add(INVITE_LIFETIME_MS),
                contact_saved: false,
                acked: false,
                superseded: false,
            };
            let mut frames = Vec::new();
            for (_, binding, handle) in &links {
                let (req, _req_inner, req_hash) = PairRequest::build(
                    &self.identity,
                    &b_pk,
                    invite_id,
                    &secret,
                    nonce_a,
                    a_name.clone(),
                    a_desc.clone(),
                    binding,
                )?;
                let hash_hex = hex::encode(req_hash);
                if !entry.sent_req_hashes.contains(&hash_hex) {
                    entry.sent_req_hashes.push(hash_hex);
                }
                let frame = req.seal_frame(b_pk, &secret, binding)?;
                inner.note_sent(
                    SendKey::Pending {
                        invite_id,
                        binding: *binding,
                    },
                    now_mono,
                );
                frames.push((handle.clone(), frame));
            }
            // Save BEFORE the first PairRequest leaves (F1 / repair fast-path).
            file.entries.push(entry);
            file.saved_wall_ms = now_wall;
            file.save(&self.pair.pending_path, self.identity.id())?;
            let detail = pending_json(
                file.entries.last().unwrap(),
                self.pair_owner_key(),
                now_mono,
                now_wall,
                None,
            );
            inner.needs_tick = true;
            (frames, detail)
        };
        self.pair.wake.notify_one();
        for (handle, frame) in frames {
            self.pair_send(&handle, frame).await;
        }
        Ok(json!({
            "kind": "pairing",
            "format": format,
            "invite_id": hex::encode(invite_id),
            "contact": b_pk.node_id(),
            "public_key": b_pk,
            "name": name,
            "outgoing": detail,
        }))
    }

    pub(super) async fn pair_status(&self, qr_visible: bool) -> Result<Value> {
        let forgotten = self.pair_forgotten_set();
        let finishing_internet: Vec<Value> = self.pair_finishing_internet_json(&forgotten).await?;
        let now_mono = self.pair.mono_ms();
        let now_wall = self.pair.wall_ms();
        let now_ms = now_wall.unwrap_or(0);
        // Check far-apart completed rows against the internet store BEFORE taking pair locks,
        // so an extra row left by a crash before store save never prompts the app to save an
        // unapproved contact.
        let far_candidates: Vec<(PublicKey, [u8; 32])> = {
            let _op = self.pair.op.lock().unwrap();
            PendingFile::load(
                &self.pair.pending_path,
                self.pair_owner_key(),
                now_wall,
                self.pair.jump_mark(),
            )?
            .far_completed
            .into_iter()
            .filter(|entry| {
                let id = entry.public_key.node_id();
                !entry.contact_saved && !self.is_blocked(&id) && !forgotten.contains(&id)
            })
            .filter_map(|entry| {
                let invite_id: [u8; 32] = hex::decode(&entry.invite_id).ok()?.try_into().ok()?;
                Some((entry.public_key, invite_id))
            })
            .collect()
        };
        let confirmed_far: HashSet<(PublicKey, [u8; 32])> = if !far_candidates.is_empty()
            && let Some(store) = self.pair_store()
        {
            let now_sec = crate::outbox::now_ms().map(|ms| ms / 1000).unwrap_or(0);
            store
                .far_completed_confirmed(far_candidates, now_sec)
                .await
                .unwrap_or_default()
                .into_iter()
                .collect()
        } else {
            HashSet::new()
        };
        let _op = self.pair.op.lock().unwrap();
        let mut inner = self.pair.inner.lock().unwrap();

        let challenge_timeout = inner
            .incoming
            .as_ref()
            .is_some_and(|session| now_mono >= session.expires_mono);
        if challenge_timeout {
            inner.incoming = None;
        }

        let mut closed_now = None;
        let qr_json_value = match inner.qr.as_mut() {
            Some(qr) => {
                let was_open = qr.screen_open;
                let check = qr_accept_state(qr, now_mono, now_wall, now_ms);
                if was_open && !qr.screen_open {
                    closed_now = Some((qr.invite_id, qr.closed_at_mono.unwrap_or(now_mono)));
                }
                if check == QrCheck::Closed || check == QrCheck::Expired {
                    None
                } else {
                    // Only qr_visible:true extends the foreground window (contract).
                    if qr_visible && check == QrCheck::Foreground {
                        qr.foreground_until_mono = now_mono.saturating_add(FOREGROUND_WINDOW_MS);
                    }
                    Some(qr_json(qr, check, now_mono))
                }
            }
            None => None,
        };
        if let Some((invite_id, closed_mono)) = closed_now {
            let _ = ledger_screen_closed(
                &self.pair.ledger_path,
                self.pair_owner_key(),
                invite_id,
                close_wall_ms(now_mono, now_wall, closed_mono),
                self.pair.jump_mark(),
            );
        }
        let incoming_json = inner
            .incoming
            .as_ref()
            .filter(|session| {
                let id = session.a_pk.node_id();
                !self.is_blocked(&id) && !forgotten.contains(&id)
            })
            .map(|session| {
                json!({
                    "session_id": session.session_id,
                    "invite_id": hex::encode(session.invite_id),
                    "req_hash": hex::encode(session.req_hash),
                    "public_key": session.a_pk,
                    "contact": session.a_pk.node_id(),
                    "name": session.name,
                    "code": pathweft_core::verification_code(&self.pair_owner_key(), &session.a_pk)
                        .unwrap_or_default(),
                    "wrong_attempts": session.wrong_attempts,
                    "expires_in_ms": session.expires_mono.saturating_sub(now_mono),
                })
            });

        let pending = PendingFile::load(
            &self.pair.pending_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let mut outgoing = Value::Null;
        let mut completed = Vec::new();
        let mut saved_names = Vec::new();
        for entry in &pending.entries {
            let id = entry.b_pk.node_id();
            if self.is_blocked(&id) || forgotten.contains(&id) {
                continue;
            }
            let invite_id: Option<[u8; 32]> = hex::decode(&entry.invite_id)
                .ok()
                .and_then(|b| b.try_into().ok());
            let deadline = invite_id.and_then(|id| inner.digit_visible_until.get(&id).copied());
            let value = pending_json(entry, self.pair_owner_key(), now_mono, now_wall, deadline);
            if entry.state == PendingState::Completed {
                // Saved completed rows are kept only for answering a lost PairAck again. A name
                // still on file lets an updated app fill in a contact saved without one.
                if !entry.contact_saved {
                    completed.push(value);
                } else if !entry.name.is_empty() && self.contact(&id) == Some(entry.b_pk) {
                    saved_names.push(json!({
                        "public_key": entry.b_pk,
                        "name": entry.name,
                    }));
                }
            } else if !entry.superseded {
                // The newest open scan is the one the screen shows; older Challenged rows
                // stay hidden and valid for a late PairConfirm.
                outgoing = value;
            }
        }
        for entry in &pending.far_completed {
            let id = entry.public_key.node_id();
            if entry.contact_saved || self.is_blocked(&id) || forgotten.contains(&id) {
                continue;
            }
            let invite_id: Option<[u8; 32]> = hex::decode(&entry.invite_id)
                .ok()
                .and_then(|b| b.try_into().ok());
            if invite_id.is_some_and(|inv| confirmed_far.contains(&(entry.public_key, inv))) {
                completed.push(far_completed_json(entry, self.pair_owner_key(), now_wall));
            }
        }
        let finishing_file = FinishingFile::load(
            &self.pair.finishing_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let mut finishing = Vec::new();
        let mut one_sided = Vec::new();
        for entry in &finishing_file.entries {
            let id = entry.a_pk.node_id();
            if self.is_blocked(&id) || forgotten.contains(&id) {
                continue;
            }
            if entry.contact_saved
                && !entry.name.is_empty()
                && self.contact(&id) == Some(entry.a_pk)
            {
                saved_names.push(json!({
                    "public_key": entry.a_pk,
                    "name": entry.name,
                }));
            }
            if entry.one_sided {
                one_sided.push(json!({
                    "contact": entry.a_pk.node_id(),
                    "public_key": entry.a_pk,
                    "name": entry.name,
                    "since": entry.created_wall_ms / 1000,
                    "contact_saved": entry.contact_saved,
                }));
            } else {
                finishing.push(json!({
                    "invite_id": entry.invite_id,
                    "contact": entry.a_pk.node_id(),
                    "public_key": entry.a_pk,
                    "name": entry.name,
                    "since": entry.created_wall_ms / 1000,
                    "contact_saved": entry.contact_saved,
                }));
            }
        }
        let counters = PairCounters {
            rate_dropped: inner.counters.rate_dropped,
            invalid_dropped: inner.counters.invalid_dropped,
            replay_retransmits: inner.counters.replay_retransmits,
            collisions: inner.counters.collisions,
            rotations: inner.counters.rotations,
        };
        let _ = now_ms;
        Ok(json!({
            "qr": qr_json_value,
            "refresh": inner.refresh,
            "incoming": incoming_json,
            "outgoing": outgoing,
            "completed": completed,
            "finishing": finishing,
            "one_sided": one_sided,
            "finishing_internet": finishing_internet,
            "saved_names": saved_names,
            "rate_dropped": counters.rate_dropped,
            "invalid_dropped": counters.invalid_dropped,
            "replay_retransmits": counters.replay_retransmits,
            "collisions": counters.collisions,
            "rotations": counters.rotations,
        }))
    }

    pub(super) async fn pair_decide(
        &self,
        session_id: &str,
        digits: &str,
        also_internet: Option<bool>,
        name: Option<&str>,
    ) -> Result<Value> {
        self.ensure_not_personal("pair contacts")?;
        let now_mono = self.pair.mono_ms();
        let now_wall = self.pair.wall_ms();
        let now_ms = now_wall.unwrap_or(0);

        // Phase 1: verify the locked slot and typed digits; count wrong entries (N7).
        let plan = {
            let _op = self.pair.op.lock().unwrap();
            let mut inner = self.pair.inner.lock().unwrap();
            let Some(session) = inner.incoming.as_ref() else {
                bail!("no active pairing session");
            };
            if now_mono >= session.expires_mono {
                inner.incoming = None;
                bail!("pairing session timed out");
            }
            if !ct_eq_str(&session.session_id, session_id) {
                bail!("wrong pairing session");
            }
            if !verify_match_code_digits(session.code, digits) {
                let expired = if let Some(session) = inner.incoming.as_mut() {
                    session.wrong_attempts = session.wrong_attempts.saturating_add(1);
                    session.wrong_attempts >= 5
                } else {
                    true
                };
                if expired {
                    inner.incoming = None;
                    bail!("too many wrong digits; pairing session closed");
                }
                bail!("wrong digits");
            }
            if self.is_blocked(&session.a_pk.node_id()) {
                inner.incoming = None;
                bail!("person is blocked");
            }
            DecidePlan {
                invite_id: session.invite_id,
                req_hash: session.req_hash,
                a_pk: session.a_pk,
                nonce_a: session.nonce_a,
                nonce_b: session.nonce_b,
                secret: session.secret.clone(),
                name: name
                    .map(clean_own_name)
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| session.name.clone()),
                a_desc: session.a_desc.clone(),
                link_binding: session.link_binding,
                handle: session.handle.clone(),
            }
        };

        // Pre-checks before consuming the invite or writing Finishing.
        {
            if self.is_blocked(&plan.a_pk.node_id()) {
                bail!("person is blocked");
            }
            let existing = self.contact(&plan.a_pk.node_id());
            if let Some(existing) = existing {
                ensure!(existing == plan.a_pk, "contact key conflict");
            } else {
                ensure!(
                    self.contacts.read().unwrap().len() < MAX_CONTACTS,
                    "too many contacts"
                );
            }
            let finishing = FinishingFile::load(
                &self.pair.finishing_path,
                self.pair_owner_key(),
                now_wall,
                self.pair.jump_mark(),
            )?;
            let already = finishing
                .entries
                .iter()
                .any(|entry| entry.a_pk == plan.a_pk);
            let active_finishing = finishing
                .entries
                .iter()
                .filter(|entry| !entry.one_sided)
                .count();
            ensure!(
                already || active_finishing < MAX_FINISHING_ENTRIES,
                "too many finishing records"
            );
        }

        let internet_choice = match also_internet {
            Some(value) => Some(value),
            None if self.internet_saved_contact(plan.a_pk) => None,
            None => Some(false),
        };
        let send_internet = internet_choice == Some(true);
        // Phase 2: build our optional descriptor when "Also reach over the internet" is on (F4).
        let b_desc = if send_internet {
            self.pair_descriptor_bytes(plan.a_pk).await
        } else {
            Vec::new()
        };

        // Phase 3: commit under the pair lock, re-checking the exact session and digits.
        let action = {
            let _op = self.pair.op.lock().unwrap();
            let mut inner = self.pair.inner.lock().unwrap();
            let Some(session) = inner.incoming.as_ref() else {
                bail!("no active pairing session");
            };
            if now_mono >= session.expires_mono {
                inner.incoming = None;
                bail!("pairing session timed out");
            }
            if !ct_eq_str(&session.session_id, session_id)
                || session.invite_id != plan.invite_id
                || session.req_hash != plan.req_hash
            {
                bail!("pairing session changed");
            }
            if !verify_match_code_digits(session.code, digits) {
                bail!("wrong digits");
            }
            if self.is_blocked(&plan.a_pk.node_id()) {
                inner.incoming = None;
                bail!("person is blocked");
            }
            // M4: check contacts capacity/conflict again at commit.
            if let Some(existing) = self.contact(&plan.a_pk.node_id()) {
                ensure!(existing == plan.a_pk, "contact key conflict");
            } else {
                ensure!(
                    self.contacts.read().unwrap().len() < MAX_CONTACTS,
                    "too many contacts"
                );
            }
            // 1. Single-transaction consumption in the shared ledger.
            ledger_tx(
                &self.pair.ledger_path,
                self.pair_owner_key(),
                now_ms,
                self.pair.jump_mark(),
                move |file| {
                    let entry = ledger_find(file, &plan.invite_id)
                        .ok_or_else(|| anyhow!("pairing invite is not in the ledger"))?;
                    ensure!(
                        entry.state == LedgerState::Active,
                        "pairing invite already used or revoked"
                    );
                    entry.state = LedgerState::Consumed;
                    entry.consumed_by = Some("pair".to_owned());
                    Ok(((), true))
                },
            )?;

            // 2. Build the inner PairConfirm plaintext.
            let (_, confirm_inner) = PairConfirm::build(
                &self.identity,
                &plan.a_pk,
                plan.invite_id,
                plan.req_hash,
                plan.nonce_b,
                b_desc,
            )?;

            // 3. Persist Finishing BEFORE the first PairConfirm leaves (F2). M5: replace the
            // record for this same A_pk; never evict another person's Finishing record.
            let mut finishing = FinishingFile::load(
                &self.pair.finishing_path,
                self.pair_owner_key(),
                now_wall,
                self.pair.jump_mark(),
            )?;
            let existing_same = finishing
                .entries
                .iter()
                .any(|entry| entry.a_pk == plan.a_pk);
            let active_finishing = finishing
                .entries
                .iter()
                .filter(|entry| !entry.one_sided)
                .count();
            if !existing_same && active_finishing >= MAX_FINISHING_ENTRIES {
                return Err(anyhow!("too many finishing records"));
            }
            finishing.entries.retain(|entry| entry.a_pk != plan.a_pk);
            finishing.entries.push(FinishingEntry {
                invite_id: hex::encode(plan.invite_id),
                a_pk: plan.a_pk,
                secret: plan.secret.clone(),
                nonce_a: hex::encode(plan.nonce_a),
                nonce_b: hex::encode(plan.nonce_b),
                req_hash: hex::encode(plan.req_hash),
                confirm_inner: hex::encode(confirm_inner),
                also_internet: send_internet,
                internet_choice,
                name: plan.name.clone(),
                contact_saved: false,
                repair: false,
                acked: false,
                one_sided: false,
                created_wall_ms: now_ms,
                expires_wall_ms: now_ms.saturating_add(INVITE_LIFETIME_MS),
            });
            // H4/D2/M5: write the internet decline FIRST; if Finishing then fails, take the
            // decline back (if newly added) so a crash between writes never loses "internet: off".
            let explicit_off = internet_choice == Some(false);
            let decline_added = if explicit_off {
                match self.pair.add_decline(plan.a_pk) {
                    Ok(added) => added,
                    Err(_) => {
                        inner.qr = None;
                        return Err(anyhow!("could not save internet decline"));
                    }
                }
            } else {
                false
            };
            finishing.saved_wall_ms = now_wall;
            if finishing
                .save(&self.pair.finishing_path, self.identity.id())
                .is_err()
            {
                if decline_added {
                    let _ = self.pair.clear_decline(plan.a_pk);
                }
                inner.qr = None;
                return Err(anyhow!("could not save finishing state"));
            }
            inner.has_finishing = true;

            // 4. Pin A live, holding `blocks` ONLY for the block check and in-memory insertion
            // (never across file writes, discovery.engine or emit). `pair.op` serializes against
            // a concurrent contact_block's pair_forget_node cleanup.
            #[cfg(test)]
            let pin_fails = self.pair.fail_next_pin.swap(false, Ordering::Relaxed);
            #[cfg(not(test))]
            let pin_fails = false;
            let insert_result = {
                let blocks = self.blocks.lock().unwrap();
                if blocks.contains(&plan.a_pk.node_id()) {
                    Err(anyhow!("person is blocked"))
                } else if pin_fails {
                    Err(anyhow!("could not pin contact"))
                } else {
                    self.add_contact_insert_locked(plan.a_pk)
                }
            };
            let added = match insert_result {
                Ok(added) => added,
                Err(error) => {
                    finishing.entries.retain(|e| e.a_pk != plan.a_pk);
                    let _ = finishing.save(&self.pair.finishing_path, self.identity.id());
                    if decline_added {
                        let _ = self.pair.clear_decline(plan.a_pk);
                    }
                    inner.has_finishing = !finishing.entries.is_empty();
                    if error.to_string().contains("blocked") {
                        inner.incoming = None;
                    }
                    inner.qr = None;
                    return Err(error);
                }
            };
            if send_internet {
                let _ = self.pair.clear_decline(plan.a_pk);
            }

            // M1: after the pin nothing may return an error. If the new QR fails, qr = None
            // and refresh stays set; the Finishing record and decline revoke still happen.
            let old_was_internet = inner
                .qr
                .as_ref()
                .is_some_and(|qr| qr.kind == LedgerKind::OnScreen);
            inner.incoming = None;
            #[cfg(test)]
            let rotate_fails = self.pair.fail_next_qr_rotate.swap(false, Ordering::Relaxed);
            #[cfg(not(test))]
            let rotate_fails = false;
            let rotated = if rotate_fails {
                Err(anyhow!("injected QR rotation failure"))
            } else {
                self.pair_rotate_qr_locked(now_mono, now_wall)
            };
            match rotated {
                Ok(Some(new_qr)) => {
                    inner.qr = Some(new_qr);
                    if old_was_internet {
                        inner.refresh = true;
                    }
                }
                _ => {
                    inner.qr = None;
                    inner.refresh = true;
                }
            }
            // 6. Prepare a freshly sealed PairConfirm with the arriving link's binding.
            let frame = PairConfirm::seal_inner(
                &confirm_inner,
                plan.a_pk,
                &plan.invite_id,
                plan.secret.as_array(),
                &plan.nonce_a,
                &plan.link_binding,
            )
            .ok();
            if frame.is_some() {
                inner.note_sent(
                    SendKey::Finishing {
                        invite_id: plan.invite_id,
                        nonce_a: plan.nonce_a,
                        binding: plan.link_binding,
                    },
                    now_mono,
                );
            }
            inner.needs_tick = true;
            DecideAction {
                frame,
                handle: plan.handle,
                a_pk: plan.a_pk,
                a_desc: plan.a_desc,
                internet_choice,
                contact: plan.a_pk.node_id(),
                added,
            }
        };
        self.add_contact_finish(action.a_pk, action.added, false);
        self.pair.wake.notify_one();

        // H4/D2/M4/low b: an explicit on clears setup_stop and any pending decline for this
        // exact key before any descriptor import; explicit off applies the decline; None
        // (switch not shown on a saved-contact repair/re-scan) leaves internet unchanged.
        match action.internet_choice {
            Some(true) => {
                let _apply = self.pair.internet_apply.lock().await;
                let _ = self.pair.clear_decline(action.a_pk);
                if let Some(store) = self.pair_store() {
                    let now_sec = now_wall.unwrap_or(0) / 1000;
                    let _ = store.pair_consent_on(action.a_pk).await;
                    if !action.a_desc.is_empty() {
                        let _ = store
                            .pair_import_descriptor_bytes(
                                action.a_pk,
                                action.a_desc,
                                false,
                                now_sec,
                            )
                            .await;
                    }
                }
            }
            Some(false) => self.pair_apply_declines_for(Some(action.a_pk)).await,
            None => {}
        }
        if let (Some(frame), Some(handle)) = (action.frame, action.handle)
            && !self.is_blocked(&action.contact)
        {
            self.pair_send(&handle, frame).await;
        }
        Ok(json!({
            "approved": true,
            "finishing": true,
            "contact": action.contact,
            "public_key": action.a_pk,
            "also_internet": action.internet_choice == Some(true),
        }))
    }

    async fn pair_apply_declines_for(&self, only: Option<PublicKey>) {
        let _apply = self.pair.internet_apply.lock().await;
        let list = match self.pair.declines() {
            Ok(list) => list,
            Err(_) => return,
        };
        let Some(store) = self.pair_store() else {
            return;
        };
        for pin in list {
            if only.is_some_and(|only| only != pin) {
                continue;
            }
            if store.pair_decline_internet(pin).await.is_ok() {
                let _ = self.pair.clear_decline(pin);
            }
        }
    }

    pub(crate) async fn pair_apply_declines(&self) {
        self.pair_apply_declines_for(None).await;
    }

    pub(super) fn pair_cancel(
        &self,
        session_id: Option<&str>,
        invite_id: Option<&str>,
        qr: bool,
    ) -> Result<Value> {
        if usize::from(session_id.is_some()) + usize::from(invite_id.is_some()) + usize::from(qr)
            != 1
        {
            bail!("bad_payload");
        }
        let now_mono = self.pair.mono_ms();
        let now_wall = self.pair.wall_ms();
        let _op = self.pair.op.lock().unwrap();
        let mut inner = self.pair.inner.lock().unwrap();

        if qr {
            let Some(qr) = inner.qr.as_mut() else {
                return Ok(json!({"cancelled": null}));
            };
            let id = qr.invite_id;
            qr.screen_open = false;
            qr.closed_at_mono = Some(now_mono);
            qr.foreground_until_mono = 0;
            let _ = ledger_screen_closed(
                &self.pair.ledger_path,
                self.pair_owner_key(),
                id,
                now_wall,
                self.pair.jump_mark(),
            );
            inner.incoming = None;
            inner.needs_tick = true;
            self.pair.wake.notify_one();
            return Ok(json!({"cancelled": "qr_closed", "invite_id": hex::encode(id)}));
        }

        if let Some(sid) = session_id
            && inner
                .incoming
                .as_ref()
                .is_some_and(|s| ct_eq_str(&s.session_id, sid))
        {
            inner.incoming = None;
            inner.needs_tick = true;
            self.pair.wake.notify_one();
            return Ok(json!({"cancelled": "incoming"}));
        }

        let mut pending = PendingFile::load(
            &self.pair.pending_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let before = pending.entries.len();
        if let Some(sid) = session_id {
            pending.entries.retain(|entry| {
                if entry.state != PendingState::Challenged {
                    return true;
                }
                let chosen = entry
                    .chosen_req_hash
                    .as_deref()
                    .and_then(|hash| hex::decode(hash).ok())
                    .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok());
                let matches = match chosen {
                    Some(req_hash) => {
                        let mut raw = Vec::with_capacity(64);
                        raw.extend_from_slice(&hex::decode(&entry.invite_id).unwrap_or_default());
                        raw.extend_from_slice(&req_hash);
                        ct_eq_str(&hex::encode(raw), sid)
                    }
                    None => false,
                };
                !matches
            });
        } else if let Some(id) = invite_id {
            pending
                .entries
                .retain(|entry| entry.state == PendingState::Completed || entry.invite_id != id);
        }
        let removed = before - pending.entries.len();
        if removed > 0 {
            pending.save(&self.pair.pending_path, self.identity.id())?;
            inner.needs_tick = true;
            self.pair.wake.notify_one();
            return Ok(json!({"cancelled": "outgoing", "count": removed}));
        }
        Ok(json!({"cancelled": null}))
    }

    pub(super) fn pair_saved(&self, public_key: PublicKey) -> Result<Value> {
        // Saving a far-apart contact makes its internet_only temporary pin a normal saved
        // contact at once (H7 and repair follow from internet_only no longer containing it).
        {
            let mut temporary = self.internet_only.lock().unwrap();
            let id = public_key.node_id();
            if self.contact(&id) == Some(public_key) {
                temporary.remove(&id);
            }
        }
        let now_wall = self.pair.wall_ms();
        let _op = self.pair.op.lock().unwrap();
        let mut pending = PendingFile::load(
            &self.pair.pending_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let mut pending_changed = false;
        for entry in &mut pending.entries {
            if entry.state == PendingState::Completed
                && entry.b_pk == public_key
                && !entry.contact_saved
            {
                entry.contact_saved = true;
                pending_changed = true;
            }
        }
        // A's saved Completed record is kept until its normal expiry so a lost PairAck can
        // still be answered; pair_status hides it. Far-apart completed rows are removed now.
        let before_far = pending.far_completed.len();
        for entry in &mut pending.far_completed {
            if entry.public_key == public_key {
                entry.contact_saved = true;
            }
        }
        pending.far_completed.retain(|entry| !entry.contact_saved);
        pending_changed |= pending.far_completed.len() != before_far;
        if pending_changed {
            pending.saved_wall_ms = now_wall;
            pending.save(&self.pair.pending_path, self.identity.id())?;
        }

        let mut finishing = FinishingFile::load(
            &self.pair.finishing_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let before = finishing.entries.len();
        let mut finishing_changed = false;
        for entry in &mut finishing.entries {
            if entry.a_pk == public_key && !entry.contact_saved {
                entry.contact_saved = true;
                finishing_changed = true;
            }
        }
        finishing
            .entries
            .retain(|entry| !(entry.acked && entry.contact_saved));
        finishing_changed |= finishing.entries.len() != before;
        if finishing_changed {
            finishing.saved_wall_ms = now_wall;
            finishing.save(&self.pair.finishing_path, self.identity.id())?;
        }
        Ok(json!({"saved": true}))
    }

    // ---- E-121 far-apart (shared link, pending/ready/finishing rows) --------------------

    async fn pair_finishing_internet_json(
        &self,
        forgotten: &HashSet<NodeId>,
    ) -> Result<Vec<Value>> {
        let Some(store) = self.pair_store() else {
            return Ok(Vec::new());
        };
        let now = crate::outbox::now_ms().map(|ms| ms / 1000).unwrap_or(0);
        let rows = store
            .finishing_internet_rows(now)
            .await
            .map_err(|_| anyhow!("store_failed"))?;
        Ok(rows
            .into_iter()
            .filter(|row| {
                let id = row.public_key.node_id();
                !self.is_blocked(&id) && !forgotten.contains(&id)
            })
            .map(|row| {
                json!({
                    "invite_id": hex::encode(row.invite_id),
                    "contact": row.public_key.node_id(),
                    "public_key": row.public_key,
                    "name": row.name,
                    "since": row.since,
                    "status": "waiting_for_other_phone",
                })
            })
            .collect())
    }

    /// D5: close relay inboxes of on-screen internet invites whose 15-minute window elapsed.
    async fn pair_close_revoked_inboxes(&self) {
        let Some(store) = self.pair_store() else {
            return;
        };
        let now_ms = self
            .pair
            .wall_ms()
            .or_else(|| crate::outbox::now_ms().ok())
            .unwrap_or(0);
        let ids = ledger_revoked_on_screen_ids(
            &self.pair.ledger_path,
            self.pair_owner_key(),
            now_ms,
            self.pair.jump_mark(),
        );
        if ids.is_empty() {
            return;
        }
        let _ = store.close_invite_inboxes(&ids, now_ms / 1000).await;
    }

    pub(super) async fn pair_share_link_create(&self, note: Option<&str>) -> Result<Value> {
        self.ensure_not_personal("pair contacts")?;
        if note.is_some_and(|n| n.len() > 512) {
            bail!("bad_payload");
        }
        let Some(store) = self.pair_store() else {
            bail!("internet_off");
        };
        let policy = store.offer_policy();
        if !policy.ready || policy.advertised.is_empty() {
            bail!("internet_off");
        }
        let now_ms = self.pair.wall_ms().unwrap_or(crate::outbox::now_ms()?);
        let now = now_ms / 1000;
        let created = match store.invite_create(policy.advertised, 86_400, now).await {
            Ok(created) => created,
            Err(error)
                if crate::internet::transport_store::TransportStore::is_not_enrolled(&error) =>
            {
                bail!("internet_off");
            }
            Err(_) => bail!("store_failed"),
        };
        let Some((body, _)) = pathweft_core::pair::extract_invite_link_parts(created.text.as_str())
            .map(|(body, name)| (body.to_owned(), name))
        else {
            let _ = store.invite_revoke(created.id, now).await;
            return Err(anyhow!("store_failed"));
        };
        let name = self.pair_card_name();
        let link = pathweft_core::pair::build_internet_link(&body, &name);
        if let Err(error) = ledger_register_qr(
            &self.pair.ledger_path,
            self.pair_owner_key(),
            created.id,
            LedgerKind::RemoteOnly,
            now_ms,
            created.expires.saturating_mul(1000),
            0,
            now_ms,
            self.pair.jump_mark(),
        ) {
            let _ = store.invite_revoke(created.id, now).await;
            return Err(error);
        }
        let mut result = json!({
            "invite_id": hex::encode(created.id),
            "text": link,
            "name": name,
            "kind": "remote_only",
            "expires": created.expires,
            "qr": [],
        });
        if let Some(note) = note {
            result["note"] = json!(note);
        }
        Ok(result)
    }

    pub(super) async fn internet_pending_outgoing(&self) -> Result<Value> {
        let now = crate::outbox::now_ms().map(|ms| ms / 1000).unwrap_or(0);
        let rows = if let Some(store) = self.pair_store() {
            store
                .pending_outgoing(now)
                .await
                .map_err(|_| anyhow!("failed"))?
        } else {
            crate::internet::invites::PendingOutgoing {
                pending: Vec::new(),
                ready: Vec::new(),
                finishing: Vec::new(),
            }
        };
        let pending: Vec<Value> = rows
            .pending
            .iter()
            .map(|row| {
                json!({
                    "invite_id": hex::encode(row.invite_id),
                    "contact": row.public_key.node_id(),
                    "public_key": row.public_key,
                    "name": row.name,
                    "code": row.code,
                    "relays": row.relays,
                    "expires": row.expires,
                    "status": "waiting_for_approval",
                })
            })
            .collect();
        let ready: Vec<Value> = rows
            .ready
            .iter()
            .map(|row| {
                json!({
                    "invite_id": hex::encode(row.invite_id),
                    "contact": row.public_key.node_id(),
                    "public_key": row.public_key,
                    "name": row.name,
                    "code": row.code,
                    "expires": row.expires,
                    "already_contact": row.already_contact,
                    "status": "ready_to_finish",
                })
            })
            .collect();
        let finishing: Vec<Value> = rows
            .finishing
            .iter()
            .map(|row| {
                json!({
                    "invite_id": hex::encode(row.invite_id),
                    "contact": row.public_key.node_id(),
                    "public_key": row.public_key,
                    "name": row.name,
                    "since": row.since,
                    "status": "waiting_for_other_phone",
                })
            })
            .collect();
        Ok(json!({
            "pending": pending,
            "ready": ready,
            "finishing": finishing,
        }))
    }

    /// One node tick for automatic finishes: retries every send-consent Approval that is still
    /// stored as ready, without waiting for a screen or a status poll. Returns true while at least
    /// one row still needs a retry. With `notify`, announces the fallback card once (startup).
    async fn pair_finish_auto_pins(
        self: &Arc<Self>,
        store: &crate::internet::transport_store::TransportStore,
        now: u64,
        notify: bool,
    ) -> bool {
        let Ok(pins) = store.auto_ready_pins(now).await else {
            return false;
        };
        let now_mono = self.pair.mono_ms();
        let pin_ids: HashSet<NodeId> = pins.iter().map(|pin| pin.node_id()).collect();
        self.pair
            .auto_finish_backoff
            .lock()
            .unwrap()
            .retain(|id, _| pin_ids.contains(id));
        let forgotten = self.pair_forgotten_set();
        let mut retry_soon = false;
        for pin in pins {
            let id = pin.node_id();
            if let Some(next) = self.auto_finish_backoff_next(id)
                && now_mono < next
            {
                retry_soon |= next.saturating_sub(now_mono) <= AUTO_FINISH_SHORT_DUE_MS;
                continue;
            }
            match self.internet_pending_finish(pin).await {
                Ok(_) => {
                    self.auto_finish_backoff_clear(id);
                }
                Err(error) => {
                    // Still ready: keep retrying a transient failure; a person must decide
                    // (blocked, forgotten, full contact list, expired/unknown) does not.
                    if self.internet_blocked(id) || forgotten.contains(&id) {
                        self.auto_finish_backoff_clear(id);
                        continue;
                    }
                    let Ok((invite_id, name, _)) = store.ready_info(pin, now).await else {
                        self.auto_finish_backoff_clear(id);
                        continue;
                    };
                    let permanent = matches!(
                        error.to_string().as_str(),
                        "blocked_or_conflict"
                            | "too_many_contacts"
                            | "not_on"
                            | "expired"
                            | "unknown_pending"
                    );
                    if permanent {
                        self.auto_finish_backoff_clear(id);
                    } else {
                        let next = self.auto_finish_backoff_failed(id, now_mono);
                        retry_soon |= next.saturating_sub(now_mono) <= AUTO_FINISH_SHORT_DUE_MS;
                    }
                    if notify {
                        self.emit_internet_pending_ready(pin, invite_id, &name);
                    }
                }
            }
        }
        retry_soon
    }

    fn auto_finish_backoff_next(&self, id: NodeId) -> Option<u64> {
        self.pair
            .auto_finish_backoff
            .lock()
            .unwrap()
            .get(&id)
            .map(|entry| entry.next_ms)
    }

    fn auto_finish_backoff_failed(&self, id: NodeId, now_mono: u64) -> u64 {
        let mut map = self.pair.auto_finish_backoff.lock().unwrap();
        let delay = match map.get(&id) {
            Some(entry) if now_mono >= entry.next_ms => entry
                .delay_ms
                .saturating_mul(2)
                .min(AUTO_FINISH_BACKOFF_MAX_MS),
            Some(entry) => entry.delay_ms,
            None => AUTO_FINISH_BACKOFF_START_MS,
        };
        let next_ms = now_mono.saturating_add(delay);
        map.insert(
            id,
            AutoFinishBackoff {
                next_ms,
                delay_ms: delay,
            },
        );
        next_ms
    }

    fn auto_finish_backoff_clear(&self, id: NodeId) {
        self.pair.auto_finish_backoff.lock().unwrap().remove(&id);
    }

    /// D-142: finish approved requests that carry the person's send consent without another tap.
    /// Reuses internet_pending_finish (same pin, durable completed row, store transaction, event).
    /// Also repairs a crash after the internet store committed the finish but before the pin and
    /// event: the durable unsaved completed row says so, and a saved row is never re-emitted.
    pub(crate) async fn pair_auto_finish_ready(self: &Arc<Self>) {
        let Some(store) = self.pair_store() else {
            return;
        };
        let now = crate::outbox::now_ms().map(|ms| ms / 1000).unwrap_or(0);
        self.pair_finish_auto_pins(&store, now, true).await;
        let forgotten = self.pair_forgotten_set();
        // Crash repair: a finish already committed to the internet store (phase Accepted) but
        // whose in-memory pin/event may have been lost. Only unsaved durable completed rows count.
        let far_rows: Vec<(PublicKey, [u8; 32], String)> = {
            let now_wall = self.pair.wall_ms();
            let _op = self.pair.op.lock().unwrap();
            match PendingFile::load(
                &self.pair.pending_path,
                self.pair_owner_key(),
                now_wall,
                self.pair.jump_mark(),
            ) {
                Ok(file) => file
                    .far_completed
                    .iter()
                    .filter(|entry| !entry.contact_saved)
                    .filter_map(|entry| {
                        let invite_id: [u8; 32] =
                            hex::decode(&entry.invite_id).ok()?.try_into().ok()?;
                        Some((entry.public_key, invite_id, entry.name.clone()))
                    })
                    .collect(),
                Err(_) => Vec::new(),
            }
        };
        if far_rows.is_empty() {
            return;
        }
        let Ok(accepted) = store.auto_accepted_pins(now).await else {
            return;
        };
        for (pin, invite_id, name) in far_rows {
            if !accepted.iter().any(|(p, i)| *p == pin && *i == invite_id) {
                continue;
            }
            let id = pin.node_id();
            if self.internet_blocked(id) || forgotten.contains(&id) {
                continue;
            }
            let confirmed = store
                .far_completed_confirmed(vec![(pin, invite_id)], now)
                .await
                .unwrap_or_default();
            if confirmed.is_empty() {
                continue;
            }
            if self.internet_pair_finishing(pin).is_err() {
                continue;
            }
            self.emit_internet_finished(pin, invite_id, &name);
            self.queue_finish_receipt(pin, invite_id);
        }
    }

    /// Retry an automatic finish whose Approval is already stored (for example after a transient
    /// store failure). Driven by the pairing worker, never by an open page.
    pub(crate) async fn pair_retry_auto_finish(self: &Arc<Self>) -> bool {
        let Some(store) = self.pair_store() else {
            return false;
        };
        let now = crate::outbox::now_ms().map(|ms| ms / 1000).unwrap_or(0);
        self.pair_finish_auto_pins(&store, now, false).await
    }

    /// Wake the pairing worker so a failed automatic finish is tried again promptly.
    pub(crate) fn wake_pair_auto_finish(&self) {
        self.pair.wake.notify_one();
    }

    fn emit_internet_finished(&self, public_key: PublicKey, invite_id: [u8; 32], name: &str) {
        self.emit(
            "pair_completed",
            json!({
                "contact": public_key.node_id(),
                "public_key": public_key,
                "name": name,
                "also_internet": true,
                "role": "a",
                "kind": "internet_finished",
                "invite_id": hex::encode(invite_id),
            }),
        );
    }

    /// Authenticated confirmation traffic (a receipt on the active internet route) clears
    /// Maya's FinishingInternet on her first real contact packet.
    fn queue_finish_receipt(self: &Arc<Self>, public_key: PublicKey, invite_id: [u8; 32]) {
        let state = self.clone();
        let receipt = self
            .identity
            .seal(
                public_key,
                Payload::Receipt {
                    message_id: finish_receipt_id(invite_id),
                },
            )
            .ok();
        if let Some(receipt) = receipt
            && !self.queue_internet_direct(receipt.clone())
        {
            tokio::spawn(async move {
                for _ in 0..60 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    if state.queue_internet_direct(receipt.clone()) {
                        break;
                    }
                }
            });
        }
    }

    pub(crate) async fn internet_pending_finish(
        self: &Arc<Self>,
        public_key: PublicKey,
    ) -> Result<Value> {
        #[cfg(test)]
        self.pair.finish_attempts.fetch_add(1, Ordering::Relaxed);
        let Some(store) = self.pair_store() else {
            bail!("not_on");
        };
        let id = public_key.node_id();
        let forgotten = self
            .pair_forgotten_set_checked()
            .map_err(|_| anyhow!("store_failed"))?;
        if self.is_blocked(&id) || forgotten.contains(&id) {
            bail!("blocked_or_conflict");
        }
        self.internet_pin_check(public_key)?;
        let now = crate::outbox::now_ms().map(|ms| ms / 1000).unwrap_or(0);
        let (invite_id, name, _until) = match store.ready_info(public_key, now).await {
            Ok(row) => row,
            Err(error) => return Err(map_finish_error(error)),
        };
        // M7: write the durable completed row BEFORE the internet store step. A crash may
        // leave an extra row (never a missing one); startup never turns a row into a contact.
        let row_created = self
            .pair_internet_completed_started(public_key, invite_id, &name, now)
            .map_err(|_| anyhow!("store_failed"))?;
        let (invite_id, name, _until) = match store.finish_pending(public_key, now).await {
            Ok(row) => row,
            Err(error) => {
                if row_created {
                    let applied = store
                        .snapshot(now)
                        .await
                        .map(|snap| {
                            snap.bindings
                                .iter()
                                .any(|b| b.remote.identity == public_key)
                        })
                        .unwrap_or(false);
                    if !applied {
                        let _ = self.pair_internet_completed_remove(public_key, invite_id);
                    }
                }
                return Err(map_finish_error(error));
            }
        };
        #[cfg(test)]
        if self
            .pair
            .delete_after_finish_commit
            .swap(false, Ordering::Relaxed)
        {
            let _ = self.contact_forget(id).await;
        }
        let bound = match store.snapshot(now).await {
            Ok(snap) => snap
                .bindings
                .iter()
                .any(|binding| binding.remote.identity == public_key),
            // The finish is already committed; returning here would leave the person missing until a restart.
            Err(_) => true,
        };
        if !bound {
            if row_created {
                let _ = self.pair_internet_completed_remove(public_key, invite_id);
            }
            bail!("blocked_or_conflict");
        }
        self.internet_pair_finishing(public_key)
            .map_err(|error| anyhow!("{}", error))?;
        self.auto_finish_backoff_clear(id);
        self.emit_internet_finished(public_key, invite_id, &name);
        self.queue_finish_receipt(public_key, invite_id);
        Ok(json!({
            "connected": true,
            "contact": id,
            "public_key": public_key,
        }))
    }

    pub(super) async fn internet_pending_cancel(&self, public_key: PublicKey) -> Result<Value> {
        let Some(store) = self.pair_store() else {
            bail!("not_on");
        };
        let id = public_key.node_id();
        let now = crate::outbox::now_ms().map(|ms| ms / 1000).unwrap_or(0);
        match store.cancel_pending(public_key, now).await {
            Ok(invite_id) => {
                let _ = self.pair_internet_completed_remove(public_key, invite_id);
                self.auto_finish_backoff_clear(id);
                Ok(json!({
                    "cancelled": true,
                    "contact": id,
                    "public_key": public_key,
                }))
            }
            Err(error) => {
                let text = error.to_string();
                for code in ["not_cancellable", "unknown_pending"] {
                    if text == code {
                        bail!("{code}");
                    }
                }
                if crate::internet::transport_store::TransportStore::is_not_enrolled(&error) {
                    bail!("not_on");
                }
                bail!("store_unavailable")
            }
        }
    }

    /// Durable far-apart completed row until `pair_saved` (M7). Written before the internet
    /// store step: a crash may leave an extra row, never a missing one; startup never turns a
    /// row into a contact by itself.
    pub(crate) fn pair_internet_completed_started(
        &self,
        public_key: PublicKey,
        invite_id: [u8; 32],
        name: &str,
        now_sec: u64,
    ) -> Result<bool> {
        let now_wall = self.pair.wall_ms();
        let created_ms = now_wall.unwrap_or(now_sec.saturating_mul(1000));
        let hex_id = hex::encode(invite_id);
        let _op = self.pair.op.lock().unwrap();
        let mut pending = PendingFile::load(
            &self.pair.pending_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        if pending
            .far_completed
            .iter()
            .any(|entry| entry.public_key == public_key && entry.invite_id == hex_id)
        {
            return Ok(false);
        }
        while pending.far_completed.len() >= MAX_FAR_COMPLETED_ENTRIES {
            pending.far_completed.remove(0);
        }
        pending.far_completed.push(FarCompletedEntry {
            invite_id: hex_id,
            public_key,
            name: name.to_owned(),
            created_wall_ms: created_ms,
            expires_wall_ms: created_ms.saturating_add(INVITE_LIFETIME_MS),
            contact_saved: false,
        });
        pending.saved_wall_ms = now_wall;
        pending.save(&self.pair.pending_path, self.identity.id())?;
        Ok(true)
    }

    pub(crate) fn pair_internet_completed_remove(
        &self,
        public_key: PublicKey,
        invite_id: [u8; 32],
    ) -> Result<()> {
        let now_wall = self.pair.wall_ms();
        let hex_id = hex::encode(invite_id);
        let _op = self.pair.op.lock().unwrap();
        let mut pending = PendingFile::load(
            &self.pair.pending_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let before = pending.far_completed.len();
        pending
            .far_completed
            .retain(|entry| !(entry.public_key == public_key && entry.invite_id == hex_id));
        if pending.far_completed.len() != before {
            pending.save(&self.pair.pending_path, self.identity.id())?;
        }
        Ok(())
    }

    pub(crate) fn pair_mark_forgotten(&self, id: NodeId) -> Result<()> {
        self.auto_finish_backoff_clear(id);
        forgotten_add(&self.pair.forgotten_path, self.pair.owner, id)
    }

    pub(crate) fn pair_clear_forgotten(&self, id: NodeId) -> Result<()> {
        let _ = forgotten_remove(&self.pair.forgotten_path, self.pair.owner, id);
        Ok(())
    }

    pub(crate) fn pair_clear_forgotten_if_unblocked(&self, id: NodeId) -> Result<()> {
        let lock = forgotten_lock_for(&self.pair.forgotten_path);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_blocked(&id) {
            return Ok(());
        }
        let _ = forgotten_remove_locked(&self.pair.forgotten_path, self.pair.owner, id);
        Ok(())
    }

    pub(crate) fn pair_forgotten_set_checked(&self) -> Result<HashSet<NodeId>> {
        Ok(forgotten_list(&self.pair.forgotten_path, self.pair.owner)?
            .into_iter()
            .collect())
    }

    pub(crate) fn pair_forgotten_set(&self) -> HashSet<NodeId> {
        self.pair_forgotten_set_checked().unwrap_or_default()
    }

    /// Finish any interrupted block/delete cleanup once the internet store attaches.
    pub(crate) async fn pair_sweep_forgotten_internet(&self) {
        let list = match forgotten_list(&self.pair.forgotten_path, self.pair.owner) {
            Ok(list) => list,
            Err(_) => return,
        };
        for id in list {
            let blocked = self.is_blocked(&id);
            let pair_ok = self.pair_forget_node(id).await.is_ok();
            let internet_ok = self.internet_revoke(id, Some(blocked)).await.is_ok();
            if pair_ok && internet_ok {
                let _ = forgotten_remove(&self.pair.forgotten_path, self.pair.owner, id);
            }
        }
    }

    pub(crate) async fn pair_forget_node(&self, id: NodeId) -> Result<()> {
        self.auto_finish_backoff_clear(id);
        // Try every cleanup step even when one fails; return the first error.
        // Callers (contact_block/contact_forget) clear the forgotten marker only after every
        // cleanup step — including internet_revoke — has succeeded.
        let now_wall = self.pair.wall_ms();
        let mut first_error: Option<anyhow::Error> = None;
        {
            let _op = self.pair.op.lock().unwrap();
            if !self.is_blocked(&id) {
                let mut inner = self.pair.inner.lock().unwrap();
                if inner
                    .incoming
                    .as_ref()
                    .is_some_and(|session| session.a_pk.node_id() == id)
                {
                    inner.incoming = None;
                }
            }
            match PendingFile::load(
                &self.pair.pending_path,
                self.pair_owner_key(),
                now_wall,
                self.pair.jump_mark(),
            ) {
                Ok(mut pending) => {
                    let before = pending.entries.len();
                    pending.entries.retain(|entry| entry.b_pk.node_id() != id);
                    let far_before = pending.far_completed.len();
                    pending
                        .far_completed
                        .retain(|entry| entry.public_key.node_id() != id);
                    if (pending.entries.len() != before
                        || pending.far_completed.len() != far_before)
                        && let Err(error) =
                            pending.save(&self.pair.pending_path, self.identity.id())
                    {
                        first_error.get_or_insert(error);
                    }
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
            match FinishingFile::load(
                &self.pair.finishing_path,
                self.pair_owner_key(),
                now_wall,
                self.pair.jump_mark(),
            ) {
                Ok(mut finishing) => {
                    let before = finishing.entries.len();
                    finishing.entries.retain(|entry| entry.a_pk.node_id() != id);
                    if finishing.entries.len() != before {
                        if let Err(error) =
                            finishing.save(&self.pair.finishing_path, self.identity.id())
                        {
                            first_error.get_or_insert(error);
                        } else {
                            self.pair.inner.lock().unwrap().has_finishing =
                                !finishing.entries.is_empty();
                        }
                    }
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
            // Drop any durable internet decline for this deleted key too.
            {
                let _declines = self.pair.declines_lock.lock().unwrap();
                match DeclinesFile::load(&self.pair.declines_path, self.pair.owner) {
                    Ok(mut declines) => {
                        let before = declines.entries.len();
                        declines.entries.retain(|key| key.node_id() != id);
                        if declines.entries.len() != before
                            && let Err(error) =
                                declines.save(&self.pair.declines_path, self.identity.id())
                        {
                            first_error.get_or_insert(error);
                        }
                    }
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }
        }
        // Internet records (pending/ready/finishing/exchanges/invite requests). A never-enrolled
        // store has nothing to forget and succeeds; any other error is store_failed.
        if let Some(store) = self.pair_store() {
            let now = crate::outbox::now_ms().map(|ms| ms / 1000).unwrap_or(0);
            if store.forget_pair_contact(id, now).await.is_err() {
                first_error.get_or_insert_with(|| anyhow!("store_failed"));
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(())
    }

    async fn pair_descriptor_bytes(&self, pin: PublicKey) -> Vec<u8> {
        let Some(store) = self.pair_store() else {
            return Vec::new();
        };
        let now_sec = match self.pair_now_sec() {
            Some(now) => now,
            None => return Vec::new(),
        };
        store
            .pair_descriptor_bytes(pin, now_sec)
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    }
}

impl FinishingEntry {
    fn nonce_b_bytes(&self) -> Option<[u8; 16]> {
        hex::decode(&self.nonce_b).ok()?.try_into().ok()
    }
}

struct DecidePlan {
    invite_id: [u8; 32],
    req_hash: [u8; 32],
    a_pk: PublicKey,
    nonce_a: [u8; 16],
    nonce_b: [u8; 16],
    secret: PairSecret,
    name: String,
    a_desc: Vec<u8>,
    link_binding: [u8; 32],
    handle: Option<OutboundHandle>,
}

struct DecideAction {
    frame: Option<Vec<u8>>,
    handle: Option<OutboundHandle>,
    a_pk: PublicKey,
    a_desc: Vec<u8>,
    internet_choice: Option<bool>,
    contact: NodeId,
    added: bool,
}

struct PairAction {
    reply: Option<Vec<u8>>,
    handle: Option<OutboundHandle>,
    events: Vec<(&'static str, Value)>,
    import_desc: Option<(PublicKey, Vec<u8>, bool)>,
    decline_internet: Option<PublicKey>,
    consent_on: Option<PublicKey>,
}

impl PairAction {
    fn empty() -> Self {
        Self {
            reply: None,
            handle: None,
            events: Vec::new(),
            import_desc: None,
            decline_internet: None,
            consent_on: None,
        }
    }
}

/// Deterministic receipt id for the far-apart finish confirmation so Maya's node can
/// recognise it as authenticated completion traffic for that FinishingInternet invite.
pub(crate) fn finish_receipt_id(invite_id: [u8; 32]) -> Uuid {
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&invite_id[..16]);
    Uuid::from_bytes(bytes)
}

fn map_finish_error(error: anyhow::Error) -> anyhow::Error {
    let text = error.to_string();
    for code in [
        "not_ready",
        "expired",
        "unknown_pending",
        "blocked_or_conflict",
        "too_many_contacts",
    ] {
        if text == code {
            return anyhow!("{code}");
        }
    }
    if crate::internet::transport_store::TransportStore::is_not_enrolled(&error) {
        return anyhow!("not_on");
    }
    anyhow!("store_unavailable")
}

fn random_nonce16() -> [u8; 16] {
    let bytes = random_secret();
    let mut out = [0_u8; 16];
    out.copy_from_slice(&bytes[..16]);
    out
}

fn random_nonzero_secret() -> [u8; 32] {
    loop {
        let bytes = *random_secret();
        if bytes.iter().any(|b| *b != 0) {
            return bytes;
        }
    }
}

fn qr_accept_state(
    qr: &mut QrSession,
    now_mono: u64,
    now_wall: Option<u64>,
    _now_ms: u64,
) -> QrCheck {
    if qr.expires_sec != 0
        && let Some(now_ms) = now_wall
        && now_ms >= qr.expires_sec.saturating_mul(1000)
    {
        return QrCheck::Expired;
    }
    if qr
        .clockless_deadline_mono
        .is_some_and(|deadline| now_mono >= deadline)
    {
        return QrCheck::Expired;
    }
    if qr.screen_open {
        if now_mono <= qr.foreground_until_mono {
            return QrCheck::Foreground;
        }
        qr.screen_open = false;
        qr.closed_at_mono = Some(qr.foreground_until_mono);
    }
    match qr.closed_at_mono {
        Some(closed) if now_mono <= closed.saturating_add(GRACE_MS) => QrCheck::Grace,
        _ => QrCheck::Closed,
    }
}

fn close_wall_ms(now_mono: u64, now_wall: Option<u64>, closed_mono: u64) -> Option<u64> {
    let now_wall = now_wall?;
    let elapsed = now_mono.saturating_sub(closed_mono);
    Some(now_wall.saturating_sub(elapsed))
}

fn qr_json(qr: &QrSession, check: QrCheck, now_mono: u64) -> Value {
    json!({
        "invite_id": hex::encode(qr.invite_id),
        "text": qr.text,
        "name": qr.name,
        "kind": qr.kind,
        "expires": qr.expires_sec,
        "accepting": matches!(check, QrCheck::Foreground | QrCheck::Grace),
        "foreground": check == QrCheck::Foreground,
        "grace_remaining_ms": qr
            .closed_at_mono
            .map(|closed| closed.saturating_add(GRACE_MS).saturating_sub(now_mono))
            .unwrap_or(0),
        "foreground_remaining_ms": qr.foreground_until_mono.saturating_sub(now_mono),
    })
}

fn far_completed_json(entry: &FarCompletedEntry, owner: PublicKey, now_wall: Option<u64>) -> Value {
    json!({
        "state": "completed",
        "invite_id": entry.invite_id,
        "public_key": entry.public_key,
        "contact": entry.public_key.node_id(),
        "name": entry.name,
        "code": pathweft_core::verification_code(&owner, &entry.public_key).unwrap_or_default(),
        "session_id": null,
        "match_code": null,
        "digits_visible": false,
        "digits_remaining_ms": 0,
        "also_internet": true,
        "checking_can_fallback": false,
        "checking_expired": false,
        "contact_saved": entry.contact_saved,
        "req_hash_count": 0,
        "expires_in_ms": entry.expires_wall_ms.saturating_sub(now_wall.unwrap_or(0)),
    })
}

fn pending_json(
    entry: &PendingEntry,
    owner: PublicKey,
    now_mono: u64,
    now_wall: Option<u64>,
    digit_deadline_mono: Option<u64>,
) -> Value {
    let session_id = match (&entry.chosen_req_hash, entry.state) {
        (Some(req_hash), PendingState::Challenged | PendingState::Completed) => {
            let mut raw = Vec::with_capacity(64);
            raw.extend_from_slice(&hex::decode(&entry.invite_id).unwrap_or_default());
            raw.extend_from_slice(&hex::decode(req_hash).unwrap_or_default());
            Some(hex::encode(raw))
        }
        _ => None,
    };
    // The 120 s display timer only hides the digits; it never discards the session (F1).
    let digits_remaining_ms = digit_deadline_mono
        .map(|until| until.saturating_sub(now_mono))
        .unwrap_or(0);
    let digits_visible = entry.state == PendingState::Challenged && digits_remaining_ms > 0;
    let match_code = if digits_visible {
        entry.match_code.map(format_match_code)
    } else {
        None
    };
    let checking_age_ms = now_wall
        .map(|now| now.saturating_sub(entry.created_wall_ms))
        .unwrap_or(0);
    json!({
        "state": entry.state,
        "invite_id": entry.invite_id,
        "public_key": entry.b_pk,
        "contact": entry.b_pk.node_id(),
        "name": entry.name,
        "code": pathweft_core::verification_code(&owner, &entry.b_pk).unwrap_or_default(),
        "session_id": session_id,
        "match_code": match_code,
        "digits_visible": digits_visible,
        "digits_remaining_ms": digits_remaining_ms,
        "also_internet": entry.also_internet,
        "checking_can_fallback": entry.state == PendingState::Checking
            && checking_age_ms >= FALLBACK_OFFER_MS,
        "checking_expired": entry.state == PendingState::Checking
            && checking_age_ms >= CHECKING_WINDOW_MS,
        "contact_saved": entry.contact_saved,
        "req_hash_count": entry.sent_req_hashes.len(),
        "expires_in_ms": entry.expires_wall_ms.saturating_sub(now_wall.unwrap_or(0)),
    })
}

fn ct_eq_str(a: &str, b: &str) -> bool {
    a.len() == b.len() && constant_time_eq::constant_time_eq(a.as_bytes(), b.as_bytes())
}

struct QrCandidate {
    qr: QrSession,
    created_ms: u64,
    expires_ms: u64,
    foreground_until_ms: u64,
}

impl State {
    fn pair_qr_candidate(&self, now_mono: u64, now_wall: Option<u64>) -> Result<QrCandidate> {
        let now_ms = now_wall.unwrap_or(0);
        let invite_id = *random_secret();
        let secret = random_nonzero_secret();
        let created = now_wall.map(|ms| ms / 1000).unwrap_or(0);
        let expires = if created == 0 { 0 } else { created + 86_400 };
        let name = self.pair_card_name();
        let invite = NearbyInvite {
            identity: self.pair_owner_key(),
            invite_id,
            created,
            expires,
            secret: zeroize::Zeroizing::new(secret),
            name: name.clone(),
        };
        let text = invite.export(&self.identity)?.to_string();
        let created_ms = if created != 0 { created * 1000 } else { now_ms };
        let expires_ms = if expires != 0 {
            expires * 1000
        } else {
            now_ms.saturating_add(CLOCKLESS_TTL_MS)
        };
        Ok(QrCandidate {
            qr: QrSession {
                invite_id,
                secret: PairSecret::new(secret),
                kind: LedgerKind::OfflineOnly,
                name,
                text,
                expires_sec: expires,
                clockless_deadline_mono: (expires == 0)
                    .then(|| now_mono.saturating_add(CLOCKLESS_TTL_MS)),
                screen_open: true,
                foreground_until_mono: now_mono.saturating_add(FOREGROUND_WINDOW_MS),
                closed_at_mono: None,
            },
            created_ms,
            expires_ms,
            foreground_until_ms: now_ms.saturating_add(FOREGROUND_WINDOW_MS),
        })
    }

    fn ledger_rotate_to(
        file: &mut LedgerFile,
        candidate: &QrCandidate,
        old_invite_id: [u8; 32],
        old_state: LedgerState,
        now_ms: u64,
    ) -> bool {
        if let Some(old) = ledger_find(file, &old_invite_id) {
            old.state = old_state;
            old.foreground_until_ms = 0;
            if old.kind == LedgerKind::OnScreen && old.relay_revoke_at_ms == 0 {
                old.relay_revoke_at_ms = now_ms;
            }
            if old_state == LedgerState::Consumed && old.consumed_by.is_none() {
                old.consumed_by = Some("pair".to_owned());
            }
        }
        let hex_id = hex::encode(candidate.qr.invite_id);
        file.entries.retain(|e| e.invite_id != hex_id);
        if file.entries.len() >= MAX_LEDGER_ENTRIES && !ledger_evict_one(file, now_ms) {
            return false;
        }
        file.entries.push(LedgerEntry {
            invite_id: hex_id,
            kind: candidate.qr.kind,
            state: LedgerState::Active,
            foreground_until_ms: candidate.foreground_until_ms,
            relay_revoke_at_ms: 0,
            challenged_count: 0,
            seen_requests: Vec::new(),
            first_a_pk: None,
            created_at_ms: candidate.created_ms,
            expires_at_ms: candidate.expires_ms,
            consumed_by: None,
        });
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReqDecision {
    Collision(bool),
    Repair,
    Rotate(bool),
    Challenge,
    Drop,
}

impl State {
    pub(crate) async fn pair_ingress_frame(
        &self,
        bytes: &[u8],
        ctx: &LinkContext,
        tcp: Option<DiscoveryTcpArrival>,
    ) -> Result<()> {
        if !self.pair_link_allowed(ctx, tcp) {
            return Ok(());
        }
        let binding = *ctx.binding().as_bytes();
        let now_mono = self.pair.mono_ms();
        if !self.pair.rate_allow(&binding, now_mono) {
            return Ok(());
        }
        let frame = match Pwp1Frame::decode(bytes) {
            Ok(frame) => frame,
            Err(_) => {
                self.pair.increment_invalid();
                return Ok(());
            }
        };
        let ctx_handle = self.links.reply_handle(ctx);
        let action = match frame.kind {
            PairFrameKind::Request => self.pair_on_request(&frame, binding, ctx_handle.clone()),
            PairFrameKind::Challenge => self.pair_on_challenge(&frame, binding),
            PairFrameKind::Confirm => self.pair_on_confirm(&frame, binding, ctx_handle.clone()),
            PairFrameKind::Ack => self.pair_on_ack(&frame, binding),
        };
        let action = match action {
            Ok(action) => action,
            Err(_) => {
                self.pair.increment_invalid();
                return Ok(());
            }
        };
        if action.consent_on.is_some() || action.import_desc.is_some() {
            let _apply = self.pair.internet_apply.lock().await;
            if let Some(pin) = action.consent_on {
                // M4/low b: explicit new decision on clears setup_stop and pending decline for
                // this exact key before any descriptor import.
                let _ = self.pair.clear_decline(pin);
                if let Some(store) = self.pair_store() {
                    let _ = store.pair_consent_on(pin).await;
                }
            }
            if let Some(store) = self.pair_store() {
                let now_sec = self.pair_now_sec().unwrap_or(0);
                if let Some((pin, bytes, approve)) = action.import_desc
                    && let Err(_error) = store
                        .pair_import_descriptor_bytes(pin, bytes, approve, now_sec)
                        .await
                {
                    // D-90 policy may hold it for consent; the local pairing is still done.
                }
            }
        }
        if let Some(pin) = action.decline_internet
            && self.pair_store().is_some()
        {
            self.pair_apply_declines_for(Some(pin)).await;
        }
        if let Some(frame) = action.reply
            && let Some(handle) = action.handle.or(ctx_handle)
        {
            self.pair_send(&handle, frame).await;
        }
        for (name, details) in action.events {
            self.emit(name, details);
        }
        Ok(())
    }

    fn pair_on_request(
        &self,
        frame: &Pwp1Frame,
        binding: [u8; 32],
        ctx_handle: Option<OutboundHandle>,
    ) -> Result<PairAction> {
        if frame.kind != PairFrameKind::Request {
            return Ok(PairAction::empty());
        }
        let now_mono = self.pair.mono_ms();
        let now_wall = self.pair.wall_ms();
        let now_ms = now_wall.unwrap_or(0);
        let _op = self.pair.op.lock().unwrap();
        let mut inner = self.pair.inner.lock().unwrap();

        // 1. Active, non-remote_only foreground (or 60 s grace) on-screen QR.
        let (invite_id, secret, check, newly_closed, qr_kind) = {
            let Some(qr) = inner.qr.as_mut() else {
                return Ok(PairAction::empty());
            };
            let was_open = qr.screen_open;
            let check = qr_accept_state(qr, now_mono, now_wall, now_ms);
            let newly_closed =
                (was_open && !qr.screen_open).then_some(qr.closed_at_mono.unwrap_or(now_mono));
            let invite_id = qr.invite_id;
            let secret = qr.secret.clone();
            let qr_kind = qr.kind;
            // Remote-only entries can never be in `inner.qr`, but keep the check explicit.
            if qr.kind == LedgerKind::RemoteOnly {
                return Ok(PairAction::empty());
            }
            (invite_id, secret, check, newly_closed, qr_kind)
        };
        let old_was_internet = qr_kind == LedgerKind::OnScreen;
        if let Some(closed_mono) = newly_closed {
            let _ = ledger_screen_closed(
                &self.pair.ledger_path,
                self.pair_owner_key(),
                invite_id,
                close_wall_ms(now_mono, now_wall, closed_mono),
                self.pair.jump_mark(),
            );
        }
        if matches!(check, QrCheck::Expired | QrCheck::Closed) {
            inner.qr = None;
            return Ok(PairAction::empty());
        }
        // 1b. Unified ledger must still say active (not consumed over pwi1 or revoked).
        match self.pair_ledger_entry(&invite_id)? {
            Some(entry) if entry.state == LedgerState::Active => {}
            _ => return Ok(PairAction::empty()),
        }

        // 2. O(1) link-bound request tag before any asymmetric decryption.
        let expected_tag = request_tag(&invite_id, secret.as_array(), &binding)?;
        if !tag_eq(&frame.tag, &expected_tag) {
            return Ok(PairAction::empty());
        }

        // 3. Open and strictly decode the 768-byte inner payload.
        let (req, req_hash) = match PairRequest::open_frame(&self.identity, frame) {
            Ok(value) => value,
            Err(_) => {
                inner.counters.invalid_dropped += 1;
                return Ok(PairAction::empty());
            }
        };
        if req.invite_id != invite_id {
            return Ok(PairAction::empty());
        }

        // 4. Blocked or self.
        let b_pk = self.pair_owner_key();
        if req.a_pk == b_pk || self.is_blocked(&req.a_pk.node_id()) {
            return Ok(PairAction::empty());
        }
        if let Some(existing) = self.contact(&req.a_pk.node_id())
            && existing != req.a_pk
        {
            return Ok(PairAction::empty());
        }

        // 5. Ledger state and replay dedup before proof verification. Only a request with
        // a valid qr_proof AND sig_A can change anything below.
        let entry = match self.pair_ledger_entry(&invite_id)? {
            Some(entry) if entry.state == LedgerState::Active => entry,
            _ => return Ok(PairAction::empty()),
        };
        let nonce_a_hex = hex::encode(req.nonce_a);
        let is_seen = entry
            .seen_requests
            .iter()
            .any(|seen| seen.a_pk == req.a_pk && ct_eq_str(&seen.nonce_a, &nonce_a_hex));
        let current_matches = inner.incoming.as_ref().is_some_and(|session| {
            session.invite_id == invite_id
                && session.a_pk == req.a_pk
                && session.nonce_a == req.nonce_a
                && now_mono < session.expires_mono
        });
        if is_seen && !current_matches {
            // Declined, closed after 5 wrong digits, timed out or rotated: silent drop.
            return Ok(PairAction::empty());
        }

        // 6. qr_proof (constant time) then sig_A over this exact link's binding.
        if req.verify(&b_pk, secret.as_array(), &binding).is_err() {
            inner.counters.invalid_dropped += 1;
            return Ok(PairAction::empty());
        }

        // Replay of B's currently locked challenged session: re-seal the EXACT stored challenge
        // plaintext afresh with this link's tag; never re-roll nonce_B and never count twice.
        if is_seen && current_matches {
            let (challenge_inner, session_nonce_a) = match inner.incoming.as_ref() {
                Some(session) => (session.challenge_inner, session.nonce_a),
                None => return Ok(PairAction::empty()),
            };
            let sealed = PairChallenge::seal_inner(
                &challenge_inner,
                req.a_pk,
                &invite_id,
                secret.as_array(),
                &session_nonce_a,
                &binding,
            )?;
            inner.counters.replay_retransmits += 1;
            inner.note_sent(
                SendKey::Challenge {
                    invite_id,
                    nonce_a: session_nonce_a,
                    binding,
                },
                now_mono,
            );
            return Ok(PairAction {
                reply: Some(sealed),
                handle: ctx_handle,
                events: Vec::new(),
                import_desc: None,
                decline_internet: None,
                consent_on: None,
            });
        }

        // 8. Two-phone collision, repair fast-path, same-peer rescan and challenge.
        let a_id = req.a_pk.node_id();
        let pinned = self.contact(&a_id) == Some(req.a_pk)
            && !self.internet_only.lock().unwrap().contains(&a_id);
        let candidate = self.pair_qr_candidate(now_mono, now_wall)?;
        let nonce_b = random_nonce16();
        let repair_ok = if pinned {
            let finishing = FinishingFile::load(
                &self.pair.finishing_path,
                self.pair_owner_key(),
                now_wall,
                self.pair.jump_mark(),
            )?;
            finishing.entries.iter().any(|e| e.a_pk == req.a_pk)
                || finishing.entries.iter().filter(|e| !e.one_sided).count() < MAX_FINISHING_ENTRIES
        } else {
            false
        };
        let decision_result = ledger_tx(
            &self.pair.ledger_path,
            self.pair_owner_key(),
            now_ms,
            self.pair.jump_mark(),
            |file| {
                let Some(e) = ledger_find(file, &invite_id) else {
                    return Ok((ReqDecision::Drop, false));
                };
                if e.state != LedgerState::Active {
                    return Ok((ReqDecision::Drop, false));
                }
                let actually_collision = match e.first_a_pk {
                    Some(first) => first != req.a_pk,
                    None => {
                        e.first_a_pk = Some(req.a_pk);
                        false
                    }
                };
                if actually_collision {
                    let rotated = Self::ledger_rotate_to(
                        file,
                        &candidate,
                        invite_id,
                        LedgerState::Consumed,
                        now_ms,
                    );
                    return Ok((ReqDecision::Collision(rotated), true));
                }
                if pinned {
                    // One-sided repair fast-path: no challenge, no prompt, no descriptors.
                    // The ledger write and Finishing save happen together in the Repair arm
                    // so a failed save leaves the old QR valid and unconsumed.
                    return Ok((
                        if repair_ok {
                            ReqDecision::Repair
                        } else {
                            ReqDecision::Drop
                        },
                        false,
                    ));
                }
                // Record (A_pk, nonce_A) only for a fully proven, fresh request.
                if e.seen_requests.len() >= MAX_SEEN_REQUESTS {
                    let end = e.seen_requests.len() - (MAX_SEEN_REQUESTS - 1);
                    e.seen_requests.drain(..end);
                }
                if !e
                    .seen_requests
                    .iter()
                    .any(|s| s.a_pk == req.a_pk && ct_eq_str(&s.nonce_a, &nonce_a_hex))
                {
                    e.seen_requests.push(SeenRequest {
                        a_pk: req.a_pk,
                        nonce_a: nonce_a_hex.clone(),
                    });
                }
                if e.challenged_count >= 3 {
                    let rotated = Self::ledger_rotate_to(
                        file,
                        &candidate,
                        invite_id,
                        LedgerState::Revoked,
                        now_ms,
                    );
                    return Ok((ReqDecision::Rotate(rotated), true));
                }
                e.challenged_count = e.challenged_count.saturating_add(1);
                Ok((ReqDecision::Challenge, true))
            },
        );
        let decision = match decision_result {
            Ok(decision) => decision,
            Err(error) => {
                // LOW: close the first prompt even if the collision ledger write fails.
                if entry.first_a_pk.is_some_and(|first| first != req.a_pk) {
                    inner.incoming = None;
                    inner.needs_tick = true;
                }
                return Err(error);
            }
        };

        match decision {
            ReqDecision::Drop => Ok(PairAction::empty()),
            ReqDecision::Collision(rotated) => {
                let new_invite_id = rotated.then(|| hex::encode(candidate.qr.invite_id));
                inner.qr = rotated.then_some(candidate.qr);
                inner.refresh |= old_was_internet || !rotated;
                inner.incoming = None;
                inner.counters.collisions += 1;
                inner.needs_tick = true;
                self.emit(
                    "pair_two_phones_collision",
                    json!({
                        "invite_id": hex::encode(invite_id),
                        "new_invite_id": new_invite_id,
                    }),
                );
                let events: Vec<(&'static str, Value)> = Vec::new();
                Ok(PairAction {
                    reply: None,
                    handle: None,
                    events,
                    import_desc: None,
                    decline_internet: None,
                    consent_on: None,
                })
            }
            ReqDecision::Rotate(rotated) => {
                let new_id = rotated.then(|| hex::encode(candidate.qr.invite_id));
                inner.qr = rotated.then_some(candidate.qr);
                inner.refresh |= old_was_internet || !rotated;
                inner.incoming = None;
                inner.counters.rotations += 1;
                inner.needs_tick = true;
                self.emit(
                    "pair_code_rotated",
                    json!({
                        "invite_id": hex::encode(invite_id),
                        "new_invite_id": new_id,
                        "reason": "attempts",
                    }),
                );
                Ok(PairAction::empty())
            }
            ReqDecision::Repair => {
                let (_confirm, confirm_inner) = PairConfirm::build(
                    &self.identity,
                    &req.a_pk,
                    invite_id,
                    req_hash,
                    nonce_b,
                    Vec::new(),
                )?;
                // Persist Finishing first; a failed save leaves the old QR valid and unconsumed.
                let mut finishing = FinishingFile::load(
                    &self.pair.finishing_path,
                    self.pair_owner_key(),
                    now_wall,
                    self.pair.jump_mark(),
                )?;
                // LOW a: never replace a genuinely unsaved non-repair Finishing record with a
                // repair-only one, and never turn a saved contact's repair record into a
                // restorable one (even after two repair scans) or alter its internet choice.
                let prev_unsaved = finishing
                    .entries
                    .iter()
                    .find(|entry| entry.a_pk == req.a_pk && !entry.repair && !entry.contact_saved)
                    .cloned();
                finishing.entries.retain(|entry| entry.a_pk != req.a_pk);
                if finishing
                    .entries
                    .iter()
                    .filter(|entry| !entry.one_sided)
                    .count()
                    >= MAX_FINISHING_ENTRIES
                {
                    return Ok(PairAction::empty());
                }
                let (also_internet, internet_choice, repair, name) = match prev_unsaved {
                    Some(prev) => (
                        prev.also_internet,
                        prev.internet_choice,
                        false,
                        if prev.name.is_empty() {
                            req.a_name.clone()
                        } else {
                            prev.name
                        },
                    ),
                    None => (false, None, true, req.a_name.clone()),
                };
                finishing.entries.push(FinishingEntry {
                    invite_id: hex::encode(invite_id),
                    a_pk: req.a_pk,
                    secret: secret.clone(),
                    nonce_a: hex::encode(req.nonce_a),
                    nonce_b: hex::encode(nonce_b),
                    req_hash: hex::encode(req_hash),
                    confirm_inner: hex::encode(confirm_inner),
                    also_internet,
                    internet_choice,
                    name,
                    contact_saved: false,
                    repair,
                    acked: false,
                    one_sided: false,
                    created_wall_ms: now_ms,
                    expires_wall_ms: now_ms.saturating_add(INVITE_LIFETIME_MS),
                });
                finishing.saved_wall_ms = now_wall;
                if finishing
                    .save(&self.pair.finishing_path, self.identity.id())
                    .is_err()
                {
                    return Ok(PairAction::empty());
                }
                let ledger_result = ledger_tx(
                    &self.pair.ledger_path,
                    self.pair_owner_key(),
                    now_ms,
                    self.pair.jump_mark(),
                    |file| {
                        let Some(e) = ledger_find(file, &invite_id) else {
                            bail!("pairing invite is not in the ledger");
                        };
                        ensure!(e.state == LedgerState::Active, "pairing invite inactive");
                        if e.first_a_pk.is_none() {
                            e.first_a_pk = Some(req.a_pk);
                        }
                        if e.seen_requests.len() >= MAX_SEEN_REQUESTS {
                            let end = e.seen_requests.len() - (MAX_SEEN_REQUESTS - 1);
                            e.seen_requests.drain(..end);
                        }
                        if !e
                            .seen_requests
                            .iter()
                            .any(|s| s.a_pk == req.a_pk && ct_eq_str(&s.nonce_a, &nonce_a_hex))
                        {
                            e.seen_requests.push(SeenRequest {
                                a_pk: req.a_pk,
                                nonce_a: nonce_a_hex.clone(),
                            });
                        }
                        let rotated = Self::ledger_rotate_to(
                            file,
                            &candidate,
                            invite_id,
                            LedgerState::Consumed,
                            now_ms,
                        );
                        Ok((rotated, true))
                    },
                );
                let Ok(rotated) = ledger_result else {
                    // Undo the Finishing record; old QR remains valid and unconsumed.
                    finishing.entries.retain(|entry| {
                        !(entry.a_pk == req.a_pk && entry.invite_id == hex::encode(invite_id))
                    });
                    let _ = finishing.save(&self.pair.finishing_path, self.identity.id());
                    return Ok(PairAction::empty());
                };
                inner.qr = rotated.then_some(candidate.qr);
                inner.refresh |= old_was_internet || !rotated;
                inner.incoming = None;
                inner.has_finishing = true;
                inner.needs_tick = true;
                let sealed = PairConfirm::seal_inner(
                    &confirm_inner,
                    req.a_pk,
                    &invite_id,
                    secret.as_array(),
                    &req.nonce_a,
                    &binding,
                )
                .ok();
                if sealed.is_some() {
                    inner.note_sent(
                        SendKey::Finishing {
                            invite_id,
                            nonce_a: req.nonce_a,
                            binding,
                        },
                        now_mono,
                    );
                }
                self.pair.wake.notify_one();
                Ok(PairAction {
                    reply: sealed,
                    handle: ctx_handle,
                    events: Vec::new(),
                    import_desc: None,
                    decline_internet: None,
                    consent_on: None,
                })
            }
            ReqDecision::Challenge => {
                let (chal, chal_inner) =
                    PairChallenge::build(&self.identity, &req.a_pk, invite_id, req_hash, nonce_b)?;
                let _ = chal;
                let code = match_code(
                    secret.as_array(),
                    &invite_id,
                    &b_pk,
                    &req.a_pk,
                    &req_hash,
                    &nonce_b,
                )?;
                let session_id = {
                    let mut raw = Vec::with_capacity(64);
                    raw.extend_from_slice(&invite_id);
                    raw.extend_from_slice(&req_hash);
                    hex::encode(raw)
                };
                let challenged_count = self
                    .pair_ledger_entry(&invite_id)?
                    .map(|entry| entry.challenged_count)
                    .unwrap_or(1);
                inner.incoming = Some(IncomingSession {
                    invite_id,
                    req_hash,
                    a_pk: req.a_pk,
                    nonce_a: req.nonce_a,
                    nonce_b,
                    secret: secret.clone(),
                    challenge_inner: chal_inner,
                    session_id: session_id.clone(),
                    code,
                    name: req.a_name.clone(),
                    a_desc: req.a_desc.clone(),
                    wrong_attempts: 0,
                    expires_mono: now_mono.saturating_add(CHALLENGE_TIMEOUT_MS),
                    link_binding: binding,
                    handle: ctx_handle.clone(),
                });
                let sealed = PairChallenge::seal_inner(
                    &chal_inner,
                    req.a_pk,
                    &invite_id,
                    secret.as_array(),
                    &req.nonce_a,
                    &binding,
                )?;
                inner.note_sent(
                    SendKey::Challenge {
                        invite_id,
                        nonce_a: req.nonce_a,
                        binding,
                    },
                    now_mono,
                );
                inner.needs_tick = true;
                self.emit(
                    "pair_request_received",
                    json!({
                        "session_id": session_id,
                        "invite_id": hex::encode(invite_id),
                        "contact": req.a_pk.node_id(),
                        "public_key": req.a_pk,
                        "name": req.a_name,
                        "challenged_count": challenged_count,
                    }),
                );
                self.pair.wake.notify_one();
                let events: Vec<(&'static str, Value)> = Vec::new();
                Ok(PairAction {
                    reply: Some(sealed),
                    handle: ctx_handle,
                    events,
                    import_desc: None,
                    decline_internet: None,
                    consent_on: None,
                })
            }
        }
    }

    fn pair_on_challenge(&self, frame: &Pwp1Frame, binding: [u8; 32]) -> Result<PairAction> {
        if frame.kind != PairFrameKind::Challenge {
            return Ok(PairAction::empty());
        }
        let now_mono = self.pair.mono_ms();
        let now_wall = self.pair.wall_ms();
        let _op = self.pair.op.lock().unwrap();
        let mut inner = self.pair.inner.lock().unwrap();
        let mut pending = PendingFile::load(
            &self.pair.pending_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let a_pk = self.pair_owner_key();

        // Find the pending scan whose secret/nonce_A/link binding matches the tag (F2).
        let mut matched: Option<usize> = None;
        for (index, entry) in pending.entries.iter().enumerate() {
            if entry.state == PendingState::Completed {
                continue;
            }
            let invite_id: [u8; 32] = match hex::decode(&entry.invite_id)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(id) => id,
                None => continue,
            };
            let nonce_a: [u8; 16] = match hex::decode(&entry.nonce_a)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(nonce) => nonce,
                None => continue,
            };
            let tag = pathweft_core::pair::challenge_tag(
                &invite_id,
                entry.secret.as_array(),
                &nonce_a,
                &binding,
            )?;
            if tag_eq(&frame.tag, &tag) {
                matched = Some(index);
                break;
            }
        }
        let Some(index) = matched else {
            return Ok(PairAction::empty());
        };
        let challenge = match PairChallenge::open_frame(&self.identity, frame) {
            Ok(challenge) => challenge,
            Err(_) => {
                inner.counters.invalid_dropped += 1;
                return Ok(PairAction::empty());
            }
        };
        let entry = &mut pending.entries[index];
        let invite_id: [u8; 32] = hex::decode(&entry.invite_id)?.try_into().unwrap();
        if challenge.invite_id != invite_id {
            return Ok(PairAction::empty());
        }
        let req_hash_hex = hex::encode(challenge.req_hash);
        // F3: accept any req_hash sent during this scan.
        if !entry.sent_req_hashes.contains(&req_hash_hex) {
            return Ok(PairAction::empty());
        }
        if challenge.verify(&entry.b_pk, &a_pk).is_err() {
            inner.counters.invalid_dropped += 1;
            return Ok(PairAction::empty());
        }
        if self.is_blocked(&entry.b_pk.node_id()) {
            return Ok(PairAction::empty());
        }
        let code = match_code(
            entry.secret.as_array(),
            &invite_id,
            &entry.b_pk,
            &a_pk,
            &challenge.req_hash,
            &challenge.nonce_b,
        )?;
        let nonce_b_hex = hex::encode(challenge.nonce_b);
        match entry.state {
            PendingState::Checking => {
                entry.state = PendingState::Challenged;
                entry.chosen_req_hash = Some(req_hash_hex.clone());
                entry.nonce_b = Some(nonce_b_hex);
                entry.match_code = Some(code);
                let mut raw = Vec::with_capacity(64);
                raw.extend_from_slice(&invite_id);
                raw.extend_from_slice(&challenge.req_hash);
                let session_id = hex::encode(raw);
                let name = entry.name.clone();
                let b_pk = entry.b_pk;
                let also_internet = entry.also_internet;
                // F1: durably save {B_pk, invite_id, secret, nonce_A, sent req_hashes, nonce_B}
                // BEFORE the 6 digits are shown.
                pending.save(&self.pair.pending_path, self.identity.id())?;
                inner
                    .digit_visible_until
                    .retain(|_, until| *until > now_mono);
                if inner.digit_visible_until.len() >= 32 {
                    inner.digit_visible_until.clear();
                }
                inner
                    .digit_visible_until
                    .insert(invite_id, now_mono.saturating_add(DIGITS_VISIBLE_MS));
                self.emit(
                    "pair_challenge_ready",
                    json!({
                        "session_id": session_id,
                        "invite_id": hex::encode(invite_id),
                        "contact": b_pk.node_id(),
                        "public_key": b_pk,
                        "name": name,
                        "digits_visible_ms": DIGITS_VISIBLE_MS,
                        "also_internet": also_internet,
                    }),
                );
                let events: Vec<(&'static str, Value)> = Vec::new();
                Ok(PairAction {
                    events,
                    ..PairAction::empty()
                })
            }
            PendingState::Challenged => {
                // B never re-rolls nonce_B; a duplicate challenge changes nothing.
                if entry.nonce_b.as_deref() != Some(nonce_b_hex.as_str()) {
                    return Ok(PairAction::empty());
                }
                Ok(PairAction::empty())
            }
            PendingState::Completed => Ok(PairAction::empty()),
        }
    }

    fn pair_on_confirm(
        &self,
        frame: &Pwp1Frame,
        binding: [u8; 32],
        ctx_handle: Option<OutboundHandle>,
    ) -> Result<PairAction> {
        if frame.kind != PairFrameKind::Confirm {
            return Ok(PairAction::empty());
        }
        let now_mono = self.pair.mono_ms();
        let now_wall = self.pair.wall_ms();
        let _op = self.pair.op.lock().unwrap();
        let mut inner = self.pair.inner.lock().unwrap();
        let mut pending = PendingFile::load(
            &self.pair.pending_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let a_pk = self.pair_owner_key();

        let mut matched: Option<usize> = None;
        for (index, entry) in pending.entries.iter().enumerate() {
            let invite_id: [u8; 32] = match hex::decode(&entry.invite_id)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(id) => id,
                None => continue,
            };
            let nonce_a: [u8; 16] = match hex::decode(&entry.nonce_a)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(nonce) => nonce,
                None => continue,
            };
            let tag = confirm_tag(&invite_id, entry.secret.as_array(), &nonce_a, &binding)?;
            if tag_eq(&frame.tag, &tag) {
                matched = Some(index);
                break;
            }
        }
        let Some(index) = matched else {
            return Ok(PairAction::empty());
        };
        let confirm = match PairConfirm::open_frame(&self.identity, frame) {
            Ok(confirm) => confirm,
            Err(_) => {
                inner.counters.invalid_dropped += 1;
                return Ok(PairAction::empty());
            }
        };
        let entry = &mut pending.entries[index];
        let invite_id: [u8; 32] = hex::decode(&entry.invite_id)?.try_into().unwrap();
        if confirm.invite_id != invite_id {
            return Ok(PairAction::empty());
        }
        // F3: accept any req_hash sent during that scan.
        let req_hash_hex = hex::encode(confirm.req_hash);
        if !entry.sent_req_hashes.contains(&req_hash_hex) {
            return Ok(PairAction::empty());
        }
        // The 120 s digit timer NEVER discards late PairConfirm retries (F1).
        let nonce_b_hex = hex::encode(confirm.nonce_b);
        match entry.state {
            PendingState::Challenged => {
                if entry.nonce_b.as_deref() != Some(nonce_b_hex.as_str()) {
                    return Ok(PairAction::empty());
                }
            }
            PendingState::Checking => {
                // One-sided repair fast-path has no PairChallenge: accept its fresh nonce_B.
                entry.nonce_b = Some(nonce_b_hex.clone());
                entry.chosen_req_hash = Some(req_hash_hex.clone());
            }
            PendingState::Completed => {
                if entry.nonce_b.as_deref() != Some(nonce_b_hex.as_str()) {
                    return Ok(PairAction::empty());
                }
            }
        }
        if confirm.verify(&entry.b_pk, &a_pk).is_err() {
            inner.counters.invalid_dropped += 1;
            return Ok(PairAction::empty());
        }
        let b_pk = entry.b_pk;
        let effective_choice = match entry.internet_choice() {
            Some(value) => Some(value),
            None if self.internet_saved_contact(b_pk) => None,
            None => Some(false),
        };
        if self.is_blocked(&b_pk.node_id()) {
            return Ok(PairAction::empty());
        }
        let secret = entry.secret.clone();
        let nonce_a: [u8; 16] = hex::decode(&entry.nonce_a)?.try_into().unwrap();
        let nonce_b: [u8; 16] = hex::decode(&nonce_b_hex)?.try_into().unwrap();
        let ack = PairAck {
            invite_id,
            nonce_a,
            nonce_b,
        };
        let ack_frame = ack.seal_frame(b_pk, secret.as_array(), &binding)?;

        if entry.state == PendingState::Completed {
            // LOW: never re-ack a Completed record when the contact no longer exists, and
            // never mutate declines or import descriptors on an ack-cache replay.
            if self.contact(&b_pk.node_id()) != Some(b_pk) {
                return Ok(PairAction::empty());
            }
            // Idempotent re-ack within the ack cache: no duplicate contact or alert.
            return Ok(PairAction {
                reply: Some(ack_frame),
                handle: ctx_handle,
                events: Vec::new(),
                import_desc: None,
                decline_internet: None,
                consent_on: None,
            });
        }
        let also_internet = effective_choice == Some(true);
        let explicit_off = effective_choice == Some(false);
        // H3/D3: only examine B_desc when our switch is on; a bad descriptor is ignored.
        let import_desc = if also_internet && !confirm.b_desc.is_empty() {
            match self.pair_now_sec() {
                Some(now_sec) => match TransportDescriptor::decode(&confirm.b_desc, now_sec) {
                    Ok(d) if d.identity == b_pk && d.target == a_pk.node_id() => {
                        Some((b_pk, confirm.b_desc.clone(), false))
                    }
                    _ => None,
                },
                None => None,
            }
        } else {
            None
        };

        // Pre-check contact capacity/conflict before changing durable state.
        if let Some(existing) = self.contact(&b_pk.node_id()) {
            if existing != b_pk {
                return Ok(PairAction::empty());
            }
        } else if self.contacts.read().unwrap().len() >= MAX_CONTACTS {
            return Ok(PairAction::empty());
        }

        // H4/D2: durably record the internet decline BEFORE pinning only when the user was
        // shown the switch and set it off.
        let decline_added = if explicit_off {
            match self.pair.add_decline(b_pk) {
                Ok(added) => added,
                Err(_) => return Ok(PairAction::empty()),
            }
        } else {
            false
        };
        let name = entry.name.clone();
        entry.state = PendingState::Completed;
        entry.acked = true;
        entry.chosen_req_hash = Some(req_hash_hex);
        entry.nonce_b = Some(nonce_b_hex);
        if entry.match_code.is_none() {
            entry.match_code = Some(match_code(
                secret.as_array(),
                &invite_id,
                &b_pk,
                &a_pk,
                &confirm.req_hash,
                &nonce_b,
            )?);
        }
        // H2: only the app's pair_saved sets contact_saved; A never sets it itself.
        entry.contact_saved = false;
        entry.expires_wall_ms = entry
            .expires_wall_ms
            .max(now_wall.unwrap_or(0).saturating_add(INVITE_LIFETIME_MS));
        if let Err(error) = pending.save(&self.pair.pending_path, self.identity.id()) {
            if decline_added {
                let _ = self.pair.clear_decline(b_pk);
            }
            return Err(error);
        }
        #[cfg(test)]
        let pin_fails = self.pair.fail_next_pin.swap(false, Ordering::Relaxed);
        #[cfg(not(test))]
        let pin_fails = false;
        // Hold `blocks` ONLY for the block check and in-memory insertion (never across file I/O,
        // discovery.engine or emit). `pair.op` serializes against contact_block's pair cleanup.
        let insert_result = {
            let blocks = self.blocks.lock().unwrap();
            if blocks.contains(&b_pk.node_id()) {
                Err(anyhow!("person is blocked"))
            } else if pin_fails {
                Err(anyhow!("could not pin contact"))
            } else {
                self.add_contact_insert_locked(b_pk)
            }
        };
        let Ok(added) = insert_result else {
            // Roll back the Completed record (and any newly added decline) so a failed pin or
            // concurrent block cannot leave a false completion or stray decline.
            pending
                .entries
                .retain(|entry| !(entry.b_pk == b_pk && entry.invite_id == hex::encode(invite_id)));
            let _ = pending.save(&self.pair.pending_path, self.identity.id());
            if decline_added {
                let _ = self.pair.clear_decline(b_pk);
            }
            return Ok(PairAction::empty());
        };
        if also_internet {
            let _ = self.pair.clear_decline(b_pk);
        }
        inner.digit_visible_until.remove(&invite_id);
        inner.needs_tick = true;
        drop(inner);
        drop(_op);
        self.add_contact_finish(b_pk, added, false);
        self.pair.wake.notify_one();
        let events = vec![(
            "pair_completed",
            json!({
                "contact": b_pk.node_id(),
                "public_key": b_pk,
                "name": name,
                "also_internet": also_internet,
                "role": "a",
                "kind": "local",
            }),
        )];
        let _ = now_mono;
        Ok(PairAction {
            reply: (!self.is_blocked(&b_pk.node_id())).then_some(ack_frame),
            handle: ctx_handle,
            events,
            import_desc,
            decline_internet: explicit_off.then_some(b_pk),
            consent_on: also_internet.then_some(b_pk),
        })
    }

    fn pair_on_ack(&self, frame: &Pwp1Frame, binding: [u8; 32]) -> Result<PairAction> {
        if frame.kind != PairFrameKind::Ack {
            return Ok(PairAction::empty());
        }
        let now_wall = self.pair.wall_ms();
        let _op = self.pair.op.lock().unwrap();
        let mut inner = self.pair.inner.lock().unwrap();
        let mut finishing = FinishingFile::load(
            &self.pair.finishing_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let mut matched: Option<usize> = None;
        for (index, entry) in finishing.entries.iter().enumerate() {
            let invite_id: [u8; 32] = match hex::decode(&entry.invite_id)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(id) => id,
                None => continue,
            };
            let nonce_a: [u8; 16] = match hex::decode(&entry.nonce_a)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(nonce) => nonce,
                None => continue,
            };
            let Some(nonce_b) = entry.nonce_b_bytes() else {
                continue;
            };
            let tag = pathweft_core::pair::ack_tag(
                &invite_id,
                entry.secret.as_array(),
                &nonce_a,
                &nonce_b,
                &binding,
            )?;
            if tag_eq(&frame.tag, &tag) {
                matched = Some(index);
                break;
            }
        }
        let Some(index) = matched else {
            return Ok(PairAction::empty());
        };
        let ack = match PairAck::open_frame(&self.identity, frame) {
            Ok(ack) => ack,
            Err(_) => {
                inner.counters.invalid_dropped += 1;
                return Ok(PairAction::empty());
            }
        };
        let entry = finishing.entries[index].clone();
        let invite_id: [u8; 32] = hex::decode(&entry.invite_id)?.try_into().unwrap();
        let nonce_a: [u8; 16] = hex::decode(&entry.nonce_a)?.try_into().unwrap();
        let nonce_b = entry.nonce_b_bytes().ok_or_else(|| anyhow!("bad nonce"))?;
        if ack.invite_id != invite_id || ack.nonce_a != nonce_a || ack.nonce_b != nonce_b {
            return Ok(PairAction::empty());
        }
        // M4: a block stops completion from an ack.
        if self.is_blocked(&entry.a_pk.node_id()) {
            return Ok(PairAction::empty());
        }
        let was_acked = entry.acked;
        let mut remove = false;
        let mut need_save = false;
        {
            let current = &mut finishing.entries[index];
            if !current.one_sided {
                current.acked = true;
                if current.contact_saved {
                    remove = true;
                } else {
                    need_save = true;
                }
            } else if current.contact_saved {
                // D4: one_sided stays durable until authenticated traffic or deletion.
                need_save = true;
            }
        }
        if remove {
            finishing.entries.remove(index);
            need_save = true;
        }
        if need_save {
            finishing.saved_wall_ms = now_wall;
            finishing.save(&self.pair.finishing_path, self.identity.id())?;
        }
        inner.has_finishing = !finishing.entries.is_empty();
        inner.sent.retain(
            |key, _| !matches!(key, SendKey::Finishing { invite_id: id, .. } if *id == invite_id),
        );
        inner.needs_tick = true;
        if !was_acked {
            self.emit(
                "pair_completed",
                json!({
                    "contact": entry.a_pk.node_id(),
                    "public_key": entry.a_pk,
                    "name": entry.name,
                    "also_internet": entry.also_internet,
                    "role": "b",
                    "kind": "local_finished",
                }),
            );
        }
        let events: Vec<(&'static str, Value)> = Vec::new();
        Ok(PairAction {
            events,
            ..PairAction::empty()
        })
    }
}

impl State {
    pub(crate) async fn pair_tick(self: &Arc<Self>) -> bool {
        let retry_auto = self.pair_retry_auto_finish().await;
        self.pair_close_revoked_inboxes().await;
        if self
            .pair
            .declines()
            .map(|list| !list.is_empty())
            .unwrap_or(false)
        {
            self.pair_apply_declines_for(None).await;
        }
        let now_mono = self.pair.mono_ms();
        let now_wall = self.pair.wall_ms();
        let now_ms = now_wall.unwrap_or(0);
        let has_work = self
            .pair_tick_prepare(now_mono, now_wall, now_ms)
            .unwrap_or(false);
        if !has_work {
            return retry_auto;
        }
        // M8: dial only when a send is due; first try already-live links.
        let live = self.pair_live_links_now();
        if !live.is_empty() {
            let frames = self
                .pair_tick_frames(now_mono, now_wall, now_ms, &live)
                .unwrap_or_default();
            if !frames.is_empty() {
                for (handle, frame) in frames {
                    self.pair_send(&handle, frame).await;
                }
                return true;
            }
        }
        let last_dial = self.pair.last_dial_ms.load(Ordering::Relaxed);
        let due_dial = last_dial == 0 || now_mono.saturating_sub(last_dial) >= RETRY_INTERVAL_MS;
        if !due_dial {
            return true;
        }
        self.pair.last_dial_ms.store(now_mono, Ordering::Relaxed);
        let links = self.pair_connect_links().await;
        if links.is_empty() {
            return true;
        }
        let frames = self
            .pair_tick_frames(now_mono, now_wall, now_ms, &links)
            .unwrap_or_default();
        for (handle, frame) in frames {
            self.pair_send(&handle, frame).await;
        }
        true
    }

    fn pair_tick_prepare(&self, now_mono: u64, now_wall: Option<u64>, now_ms: u64) -> Result<bool> {
        let _op = self.pair.op.lock().unwrap();
        let mut inner = self.pair.inner.lock().unwrap();
        if !inner.needs_tick && inner.qr.is_none() && inner.incoming.is_none() {
            return Ok(false);
        }
        // Expire the timed-out challenge slot (already counted toward rotation on challenge).
        if inner
            .incoming
            .as_ref()
            .is_some_and(|session| now_mono >= session.expires_mono)
        {
            inner.incoming = None;
        }
        // Foreground deadline / grace expiry and relay revocation clock.
        let mut closed_invite = None;
        if let Some(qr) = inner.qr.as_mut() {
            let was_open = qr.screen_open;
            match qr_accept_state(qr, now_mono, now_wall, now_ms) {
                QrCheck::Expired | QrCheck::Closed => {
                    if was_open || qr.closed_at_mono.is_some() {
                        closed_invite = Some((qr.invite_id, qr.closed_at_mono));
                    }
                    inner.qr = None;
                }
                QrCheck::Grace => {
                    if was_open && !qr.screen_open {
                        closed_invite = Some((qr.invite_id, qr.closed_at_mono));
                    }
                }
                QrCheck::Foreground => {}
            }
        }
        if let Some((invite_id, closed_mono)) = closed_invite {
            let _ = ledger_screen_closed(
                &self.pair.ledger_path,
                self.pair_owner_key(),
                invite_id,
                close_wall_ms(now_mono, now_wall, closed_mono.unwrap_or(now_mono)),
                self.pair.jump_mark(),
            );
        }
        // M8: a ledger error must not stop the retries.
        let _ = ledger_tx(
            &self.pair.ledger_path,
            self.pair_owner_key(),
            now_ms,
            self.pair.jump_mark(),
            |_| Ok(((), false)),
        );
        let pending = PendingFile::load(
            &self.pair.pending_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let finishing = FinishingFile::load(
            &self.pair.finishing_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        inner.has_finishing = !finishing.entries.is_empty();
        let pending_work = pending.entries.iter().any(|entry| {
            entry.state == PendingState::Checking
                && !self.is_blocked(&entry.b_pk.node_id())
                && now_wall.is_none_or(|now| {
                    now.saturating_sub(entry.created_wall_ms) < CHECKING_WINDOW_MS
                })
        });
        let finishing_work = finishing.entries.iter().any(|entry| {
            !entry.acked
                && !entry.one_sided
                && self.contact(&entry.a_pk.node_id()) == Some(entry.a_pk)
                && !self.is_blocked(&entry.a_pk.node_id())
        });
        let challenge_work = inner.incoming.as_ref().is_some_and(|session| {
            !self.is_blocked(&session.a_pk.node_id()) && now_mono < session.expires_mono
        });
        if !challenge_work && inner.incoming.is_some() {
            inner.incoming = None;
        }
        let has_work = pending_work || finishing_work || challenge_work;
        inner.needs_tick = has_work;
        Ok(has_work)
    }

    fn pair_tick_frames(
        &self,
        now_mono: u64,
        now_wall: Option<u64>,
        _now_ms: u64,
        links: &[(LinkId, [u8; 32], OutboundHandle)],
    ) -> Result<Vec<(OutboundHandle, Vec<u8>)>> {
        let _op = self.pair.op.lock().unwrap();
        let mut inner = self.pair.inner.lock().unwrap();
        let mut pending = PendingFile::load(
            &self.pair.pending_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let finishing = FinishingFile::load(
            &self.pair.finishing_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        )?;
        let mut frames = Vec::new();

        // Phone A retries PairRequest on newly formed eligible links while CheckingLocal.
        let mut pending_changed = false;
        for entry in &mut pending.entries {
            if entry.state != PendingState::Checking || self.is_blocked(&entry.b_pk.node_id()) {
                continue;
            }
            if let Some(now) = now_wall
                && now.saturating_sub(entry.created_wall_ms) >= CHECKING_WINDOW_MS
            {
                continue;
            }
            let invite_id: [u8; 32] = match hex::decode(&entry.invite_id)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(id) => id,
                None => continue,
            };
            let nonce_a: [u8; 16] = match hex::decode(&entry.nonce_a)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(nonce) => nonce,
                None => continue,
            };
            let a_desc = hex::decode(&entry.a_desc).unwrap_or_default();
            for (_, binding, handle) in links {
                let key = SendKey::Pending {
                    invite_id,
                    binding: *binding,
                };
                let due = inner
                    .sent
                    .get(&key)
                    .is_none_or(|last| now_mono.saturating_sub(*last) >= RETRY_INTERVAL_MS);
                if !due {
                    continue;
                }
                let (req, _inner, req_hash) = PairRequest::build(
                    &self.identity,
                    &entry.b_pk,
                    invite_id,
                    entry.secret.as_array(),
                    nonce_a,
                    entry.a_name.clone(),
                    a_desc.clone(),
                    binding,
                )?;
                let hash_hex = hex::encode(req_hash);
                if !entry.sent_req_hashes.contains(&hash_hex) {
                    entry.sent_req_hashes.push(hash_hex);
                    pending_changed = true;
                }
                let frame = req.seal_frame(entry.b_pk, entry.secret.as_array(), binding)?;
                inner.note_sent(key, now_mono);
                frames.push((handle.clone(), frame));
            }
        }
        if pending_changed {
            // Persist every sent req_hash BEFORE any frame leaves (F3).
            if pending
                .save(&self.pair.pending_path, self.identity.id())
                .is_err()
            {
                return Ok(Vec::new());
            }
        }

        // Phone B retries Finishing PairConfirm for up to 24 h, freshly sealed per link.
        for entry in &finishing.entries {
            if entry.acked
                || entry.one_sided
                || self.is_blocked(&entry.a_pk.node_id())
                || self.contact(&entry.a_pk.node_id()) != Some(entry.a_pk)
            {
                continue;
            }
            let invite_id: [u8; 32] = match hex::decode(&entry.invite_id)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(id) => id,
                None => continue,
            };
            let nonce_a: [u8; 16] = match hex::decode(&entry.nonce_a)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(nonce) => nonce,
                None => continue,
            };
            let confirm_inner: [u8; 768] = match hex::decode(&entry.confirm_inner)
                .ok()
                .and_then(|b| b.try_into().ok())
            {
                Some(inner) => inner,
                None => continue,
            };
            for (_, binding, handle) in links {
                let key = SendKey::Finishing {
                    invite_id,
                    nonce_a,
                    binding: *binding,
                };
                let due = inner
                    .sent
                    .get(&key)
                    .is_none_or(|last| now_mono.saturating_sub(*last) >= RETRY_INTERVAL_MS);
                if !due {
                    continue;
                }
                let frame = PairConfirm::seal_inner(
                    &confirm_inner,
                    entry.a_pk,
                    &invite_id,
                    entry.secret.as_array(),
                    &nonce_a,
                    binding,
                )?;
                inner.note_sent(key, now_mono);
                frames.push((handle.clone(), frame));
            }
        }

        // Phone B retries the locked PairChallenge plaintext (fresh seal, same nonce_B).
        if let Some(session) = inner.incoming.as_ref()
            && !self.is_blocked(&session.a_pk.node_id())
        {
            let invite_id = session.invite_id;
            let nonce_a = session.nonce_a;
            let a_pk = session.a_pk;
            let secret = session.secret.clone();
            let challenge_inner = session.challenge_inner;
            for (_, binding, handle) in links {
                let key = SendKey::Challenge {
                    invite_id,
                    nonce_a,
                    binding: *binding,
                };
                let due = inner
                    .sent
                    .get(&key)
                    .is_none_or(|last| now_mono.saturating_sub(*last) >= RETRY_INTERVAL_MS);
                if !due {
                    continue;
                }
                let frame = PairChallenge::seal_inner(
                    &challenge_inner,
                    a_pk,
                    &invite_id,
                    secret.as_array(),
                    &nonce_a,
                    binding,
                )?;
                inner.note_sent(key, now_mono);
                frames.push((handle.clone(), frame));
            }
        }
        Ok(frames)
    }

    pub(crate) async fn open_pair(self: &Arc<Self>) -> Result<()> {
        let now_wall = self.pair.wall_ms();
        let now_ms = now_wall.unwrap_or(0);
        if ledger_startup_close_screens(
            &self.pair.ledger_path,
            self.pair_owner_key(),
            now_ms,
            self.pair.jump_mark(),
        )
        .is_err()
        {
            self.emit("pair_state_error", json!({"file": "ledger"}));
        }
        let forgotten: HashSet<NodeId> =
            match forgotten_list(&self.pair.forgotten_path, self.pair.owner) {
                Ok(list) => list.into_iter().collect(),
                Err(_) => {
                    self.emit("pair_state_error", json!({"file": "forgotten"}));
                    HashSet::new()
                }
            };
        let blocked: HashSet<NodeId> = self.blocks.lock().unwrap().list().into_iter().collect();
        let sweep: HashSet<NodeId> = blocked.union(&forgotten).copied().collect();
        let mut has_finishing = false;
        match FinishingFile::load(
            &self.pair.finishing_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        ) {
            Ok(mut file) => {
                if !sweep.is_empty() {
                    let before = file.entries.len();
                    file.entries
                        .retain(|entry| !sweep.contains(&entry.a_pk.node_id()));
                    if file.entries.len() != before
                        && file
                            .save(&self.pair.finishing_path, self.identity.id())
                            .is_err()
                    {
                        self.emit("pair_state_error", json!({"file": "finishing"}));
                    }
                }
                has_finishing = !file.entries.is_empty();
                for entry in &file.entries {
                    // D2 crash repair: a Finishing record from a pairing with an explicit
                    // "internet: off" choice must still apply the durable internet decline once;
                    // omitted/legacy (None) or repair records never trigger a decline.
                    if !entry.repair
                        && entry.internet_choice == Some(false)
                        && self.pair.add_decline(entry.a_pk).is_err()
                    {
                        self.emit("pair_state_error", json!({"file": "declines"}));
                    }
                    // H1/H2/H7 + M3: never restore a repair record, a blocked/forgotten key or
                    // a contact the app already saved; a deleted person never comes back from a
                    // leftover record after the internet cleanup failed.
                    let id = entry.a_pk.node_id();
                    if !entry.repair
                        && !entry.contact_saved
                        && !sweep.contains(&id)
                        && self.contact(&id).is_none()
                    {
                        let _ = self.add_contact(entry.a_pk);
                    }
                }
            }
            Err(_) => self.emit("pair_state_error", json!({"file": "finishing"})),
        }
        match PendingFile::load(
            &self.pair.pending_path,
            self.pair_owner_key(),
            now_wall,
            self.pair.jump_mark(),
        ) {
            Ok(mut file) => {
                if !sweep.is_empty() {
                    let before = file.entries.len();
                    let far_before = file.far_completed.len();
                    file.entries
                        .retain(|entry| !sweep.contains(&entry.b_pk.node_id()));
                    file.far_completed
                        .retain(|entry| !sweep.contains(&entry.public_key.node_id()));
                    if (file.entries.len() != before || file.far_completed.len() != far_before)
                        && file
                            .save(&self.pair.pending_path, self.identity.id())
                            .is_err()
                    {
                        self.emit("pair_state_error", json!({"file": "pending"}));
                    }
                }
                for entry in &file.entries {
                    let id = entry.b_pk.node_id();
                    if entry.state == PendingState::Completed
                        && !entry.contact_saved
                        && !sweep.contains(&id)
                        && self.contact(&id).is_none()
                    {
                        let _ = self.add_contact(entry.b_pk);
                    }
                }
                // Far-apart completed rows are restored for pair_status (after confirming with
                // the internet store) and never make a contact by themselves.
            }
            Err(_) => self.emit("pair_state_error", json!({"file": "pending"})),
        }
        if !sweep.is_empty() {
            let _declines = self.pair.declines_lock.lock().unwrap();
            match DeclinesFile::load(&self.pair.declines_path, self.pair.owner) {
                Ok(mut declines) => {
                    let before = declines.entries.len();
                    declines
                        .entries
                        .retain(|key| !sweep.contains(&key.node_id()));
                    if declines.entries.len() != before
                        && declines
                            .save(&self.pair.declines_path, self.identity.id())
                            .is_err()
                    {
                        self.emit("pair_state_error", json!({"file": "declines"}));
                    }
                }
                Err(_) => self.emit("pair_state_error", json!({"file": "declines"})),
            }
        }
        let _ = ledger_tx(
            &self.pair.ledger_path,
            self.pair_owner_key(),
            now_ms,
            self.pair.jump_mark(),
            |_| Ok(((), false)),
        );
        let mut inner = self.pair.inner.lock().unwrap();
        inner.needs_tick = true;
        inner.has_finishing = has_finishing;
        Ok(())
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn spawn_pair_worker(self: &Arc<Self>) {
        self.spawn_pair_worker_with(RETRY_INTERVAL_MS);
    }

    pub(crate) fn spawn_pair_worker_with(self: &Arc<Self>, interval_ms: u64) {
        let state = self.clone();
        let mut shutdown = self.links.shutdown_receiver();
        tokio::spawn(async move {
            let interval = Duration::from_millis(interval_ms.max(1));
            let mut delay = interval;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = state.pair.wake.notified() => {}
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                }
                let work = state.pair_tick().await;
                // M8: sleep until the next send is due; idle polls wait much longer.
                delay = if work {
                    interval
                } else {
                    Duration::from_secs(60)
                };
            }
        });
    }

    /// Any real authenticated contact traffic from `key` (chat text, forward-secrecy hello, or
    /// receipt) completes Phone B's durable local `Finishing` and Maya's far-apart
    /// `FinishingInternet` state (F5). Callers must never pass PWP1, Introduction or
    /// pairing/invite traffic.
    pub(crate) async fn pair_real_contact_traffic(&self, key: PublicKey, via: &'static str) {
        let now_wall = self.pair.wall_ms();
        let removed = {
            let _op = self.pair.op.lock().unwrap();
            let mut inner = self.pair.inner.lock().unwrap();
            let mut completed = Vec::new();
            if inner.has_finishing
                && let Ok(mut finishing) = FinishingFile::load(
                    &self.pair.finishing_path,
                    self.pair_owner_key(),
                    now_wall,
                    self.pair.jump_mark(),
                )
            {
                let mut touched_ids = Vec::new();
                let mut keep = Vec::with_capacity(finishing.entries.len());
                for mut entry in finishing.entries {
                    if entry.a_pk != key {
                        keep.push(entry);
                        continue;
                    }
                    let was_acked = entry.acked;
                    let was_one_sided = entry.one_sided;
                    touched_ids.push(entry.invite_id.clone());
                    if !was_acked {
                        completed.push((
                            entry.invite_id.clone(),
                            entry.name.clone(),
                            entry.also_internet,
                        ));
                    }
                    if was_one_sided {
                        // D4/M6: traffic clears a saved one-sided row; an unsaved one stays
                        // visible until the app calls pair_saved (never silently lost).
                        entry.acked = true;
                        if !entry.contact_saved {
                            keep.push(entry);
                        }
                        continue;
                    }
                    entry.acked = true;
                    if entry.contact_saved {
                        // acked and saved: remove.
                    } else {
                        // H2: unsaved record stays until the app calls pair_saved.
                        keep.push(entry);
                    }
                }
                finishing.entries = keep;
                if !touched_ids.is_empty() {
                    let _ = finishing.save(&self.pair.finishing_path, self.identity.id());
                    inner.has_finishing = !finishing.entries.is_empty();
                    inner.sent.retain(|key, _| {
                        !matches!(key, SendKey::Finishing { invite_id, .. }
                            if touched_ids.iter().any(|id| id == &hex::encode(invite_id)))
                    });
                    inner.needs_tick = true;
                    if inner.has_finishing {
                        self.pair.wake.notify_one();
                    }
                }
            }
            completed
        };
        for (invite_id, name, also_internet) in removed {
            self.emit(
                "pair_completed",
                json!({
                    "contact": key.node_id(),
                    "public_key": key,
                    "name": name,
                    "also_internet": also_internet,
                    "role": "b",
                    "kind": "local_finished",
                    "via": via,
                    "invite_id": invite_id,
                }),
            );
        }
        // Far-apart: Maya's Waiting for Ravi's phone clears on the first real packet from Ravi.
        if let Some(store) = self.pair_store() {
            let now = crate::outbox::now_ms().map(|ms| ms / 1000).unwrap_or(0);
            if let Ok(Some(row)) = store.finishing_internet_complete(key, now).await {
                self.emit(
                    "pair_completed",
                    json!({
                        "contact": key.node_id(),
                        "public_key": key,
                        "name": row.name,
                        "also_internet": true,
                        "role": "b",
                        "kind": "internet_finished",
                        "via": via,
                        "invite_id": hex::encode(row.invite_id),
                    }),
                );
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn bump_forwarded_for_test(&self) {
        self.counters.forwarded.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn pair_finish_attempts_for_test(&self) -> u64 {
        self.pair.finish_attempts.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn pair_delete_after_finish_commit_for_test(&self) {
        self.pair
            .delete_after_finish_commit
            .store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn pair_pass_time(&self, ms: u64) {
        self.pair.mono_skew_ms.fetch_add(ms, Ordering::Relaxed);
        self.pair
            .wall_skew_ms
            .fetch_add(ms as i64, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn pair_set_wall_skew(&self, offset_ms: i64) {
        self.pair.wall_skew_ms.store(offset_ms, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) async fn pair_tick_now(self: &Arc<Self>) {
        self.pair_tick().await;
    }

    #[cfg(test)]
    pub(crate) fn pair_drop_next_send(&self) {
        self.pair.drop_next_send.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn pair_fail_next_qr_rotate(&self) {
        self.pair.fail_next_qr_rotate.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn pair_fail_next_pin(&self) {
        self.pair.fail_next_pin.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn pair_seed_decline_for_test(&self, pin: PublicKey) -> Result<()> {
        self.pair.add_decline(pin).map(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn pair_on_link_ip_for_test(ip: IpAddr) -> bool {
        Self::pair_on_link_ip(ip)
    }

    #[cfg(test)]
    pub(crate) fn pair_start_worker_for_test(self: &Arc<Self>, interval_ms: u64) {
        self.spawn_pair_worker_with(interval_ms);
    }
}
