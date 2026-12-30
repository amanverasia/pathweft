//! Nearby public channel in the node (design G part 4, sections A5-A9, as revised by
//! the two reviews of parts 3-4): the `PWN1` frames of the spreading core over bound
//! discovery links *that are protected links*, a separate in-memory link key for
//! neighbour proofs, the sealed local state, and the owner commands of
//! `docs/nearby-node-contract.md`.
//!
//! Lock order (B1): the Nearby inner lock and the discovery engine lock are never held
//! together. Snapshot one, drop it, then take the other.
//!
//! Everything here is behind the one `nearby` config switch. With it off no runtime is
//! opened, no greeting carries the Nearby sign (core `Discovery`), and no Nearby frame
//! is sent or accepted. Nearby never travels on a plain link.

use super::*;
use pathweft_core::discovery::{Code, LinkId, LinkKind, SodiumRandom};
use pathweft_core::link::LinkBinding;
use pathweft_core::nearby::{
    DayIdentityManager, MessageId, NearbyError, NearbyMessage, RULES_VERSION, author_signs,
    next_local_4am, validate_name,
};
use pathweft_core::spread::{
    Clock, ExportedMessage, Input, LinkMedium, NeighbourKey, Output, Refusal, Spread, SpreadFrame,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Weak;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

const NEARBY_FILE_VERSION: u8 = 1;
const NEARBY_STATE_LIMIT: usize = 2 * 1024 * 1024;
/// A save at most every 5 minutes (and at stop); never on an async worker (E-45).
const SAVE_INTERVAL_MS: u64 = 300_000;
/// The least time between two writes for what the person did themselves.
const OWN_SAVE_SPACING_MS: u64 = 1_000;
const LINK_KEY_UPTIME_ROTATE_MS: u64 = 24 * 60 * 60 * 1000;
const STATE_LABEL: &[u8] = b"pathweft/nearby-state/v1";

/// Magic of the neighbour proof frame, sent inside the protected link before any
/// `PWN1` frame and only to a neighbour whose greeting carried the Nearby sign.
const PROOF_MAGIC: &[u8; 4] = b"PWNK";
const PROOF_VERSION: u8 = 1;
const PROOF_DOMAIN: &[u8] = b"pathweft/nearby-neighbour/v1";
const PROOF_KEY_DOMAIN: &[u8] = b"pathweft/nearby-neighbour-key/v1";
/// magic(4) + version(1) + sender code(16) + link public key(64) + signature(64).
const PROOF_BYTES: usize = 4 + 1 + 16 + 64 + 64;
/// At most one proof signature check per link in this span (A5), on top of the
/// identical-proof cache.
const PROOF_VERIFY_SPACING_MS: u64 = 3_000;
/// How long a neighbour key that went down on a link blocks a *different* key there.
const KEY_CHURN_WAIT_MS: u64 = 60_000;
/// Bounded per-link writer channel (B2): frames past this are dropped and lapse.
const WRITER_CHANNEL: usize = 64;
/// PWN1 frames buffered before NeighbourUp, per link (A6).
const PENDING_PER_LINK: usize = 16;

/// The wall clock counts as trusted only in a sane modern range: a device with no
/// working clock boots near the epoch (or before 2020), and such a clock must never
/// restore saved Nearby state or sign messages. Hosts with a real clock pass this.
const TRUSTED_WALL_FLOOR_SECS: u64 = 1_577_836_800; // 2020-01-01

fn wall_now_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
}

fn trusted_wall_secs(wall_ms: Option<u64>) -> Option<u64> {
    wall_ms
        .map(|ms| ms / 1000)
        .filter(|secs| *secs >= TRUSTED_WALL_FLOOR_SECS && *secs <= u64::from(u32::MAX))
}

/// The pure half of sender resolution (4): exactly one candidate whose peer
/// code and local address IP both match.
fn resolve_sender_candidate(
    candidates: &[(LinkId, Option<Code>, Option<IpAddr>)],
    sender: Code,
    ip: IpAddr,
) -> Option<LinkId> {
    let mut found: Option<LinkId> = None;
    for (link, peer, addr_ip) in candidates {
        let Some(addr_ip) = addr_ip else { continue };
        if *peer == Some(sender)
            && addr_ip.to_canonical() == ip.to_canonical()
            && local_address(*addr_ip)
        {
            if found.is_some() {
                return None;
            }
            found = Some(*link);
        }
    }
    found
}

fn local_address(ip: IpAddr) -> bool {
    // Loopback counts as local only in tests (4): the test helper for
    // 127.0.0.1 must not make a shipped node treat loopback as a LAN address.
    #[cfg(test)]
    if ip.is_loopback() {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => {
            // 100.64.0.0/10 (CGNAT, includes Tailscale 100.x) is not local here.
            !(v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
                && (v4.is_private() || v4.is_link_local())
        }
        IpAddr::V6(v6) => {
            // Tailscale's fd7a:115c:a1e0::/48 is not local here either.
            let seg = v6.segments();
            !(seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0)
                && (v6.is_unicast_link_local() || seg[0] & 0xfe00 == 0xfc00)
        }
    }
}

/// Which discovery links may carry Nearby (A9): encrypted Bluetooth, Wi-Fi and direct
/// Wi-Fi links that discovery made, with a private or link-local address on TCP links.
/// Never `other`, never a fixed or public remote address, never Tailscale/CGNAT
/// ranges. Adapter (radio) links have no address to check and are local by construction.
pub(super) fn nearby_eligible(kind: LinkKind, entry: Option<&DiscoveryLinkEntry>) -> bool {
    if kind == LinkKind::Other {
        return false;
    }
    match entry.map(|e| &e.target) {
        Some(DiscoveryTarget::Adapter { .. }) => true,
        Some(DiscoveryTarget::Tcp { address, .. }) => local_address(address.ip()),
        None => false,
    }
}

pub(super) fn err(text: &'static str) -> anyhow::Error {
    anyhow::anyhow!(text)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BlockedAuthor {
    pub(super) author: String,
    pub(super) name: Option<String>,
    pub(super) signs: Option<String>,
    /// Older blocks have the smaller number: the first to make room in a full list.
    #[serde(default)]
    pub(super) order: u64,
    /// Seconds counted since this author was last heard from (`age_blocks`).
    #[serde(default)]
    pub(super) quiet_secs: u64,
}

/// The most that one look at the wall clock adds to a block's quiet time, so that
/// setting the clock forward once cannot make a blocked author look long gone.
const QUIET_STEP_MAX_SECS: u64 = 3600;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlainMessage {
    wire_hex: String,
    hops: u8,
    age_secs: u16,
    own: bool,
    passed_on: bool,
    shown_wall_secs: Option<u64>,
    seq: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlainState {
    version: u8,
    saved_at_ms: Option<u64>,
    next_seq: u64,
    read_seq: u64,
    day_keys_hex: String,
    name_day_changed: bool,
    messages: Vec<PlainMessage>,
    seen: Vec<String>,
    blocked: Vec<BlockedAuthor>,
    #[serde(default, with = "storage::base64_bytes")]
    pub(super) ask_state: Vec<u8>,
    #[serde(default)]
    pub(super) ask_revision: u64,
    #[serde(default)]
    pub(super) ask_peer_day_ends: Vec<nearby_ask::PlainPeerDayEnd>,
    #[serde(default)]
    pub(super) ask_carried: Vec<nearby_ask::PlainAskCarried>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StateFile {
    version: u8,
    owner: NodeId,
    #[serde(with = "storage::base64_bytes")]
    sealed: Vec<u8>,
}

/// One item for a link's writer task (B2): proof frames and Ask-to-chat frames ride the
/// same low queue as channel frames, in order, without reporting channel `Written`.
pub(super) enum WriterItem {
    Proof(Vec<u8>),
    AskFrame(Vec<u8>),
    Frame(u64, Vec<u8>),
}

struct UpNeighbour {
    key: NeighbourKey,
    own_code: Code,
    peer_code: Code,
    /// Connection identity (from our live handle's session binding): a replaced
    /// protected connection is a new neighbour session even when the link
    /// codes stay, so the writer ends and a fresh proof is needed (1).
    conn: u64,
}

/// Whether the link key is due for a change. With a trusted clock at the 04:00 after
/// the last change (`expires_at_secs`); without one after 24 hours of running.
fn link_key_change_due(
    wall_secs: Option<u64>,
    expires_at_secs: u64,
    mono_ms: u64,
    changed_at_ms: u64,
) -> bool {
    match wall_secs {
        Some(now) => now >= expires_at_secs,
        None => mono_ms.saturating_sub(changed_at_ms) >= LINK_KEY_UPTIME_ROTATE_MS,
    }
}

/// Identity of one protected connection on a link, derived from its session
/// binding. Both ends derive the same value for the same connection, and a
/// reconnect (new handshake, same link) derives a different one.
fn conn_of(binding: &LinkBinding) -> u64 {
    let bytes = binding.as_bytes();
    u64::from_be_bytes(bytes[..8].try_into().unwrap())
}

pub(super) struct NearbyInner {
    pub(super) spread: Spread,
    pub(super) days: DayIdentityManager,
    pub(super) ask: nearby_ask::AskNodeState,
    /// The link key (A1): a fresh random identity, memory only, never saved, replaced
    /// at every process start and at each 04:00 day change. Neighbour keys are derived
    /// from neighbours' link public keys, proved with these.
    link_identity: Arc<Identity>,
    link_expires_at: u64,
    link_expiry_by_tick: bool,
    link_generation: u64,
    /// Mono time of the last link-key rotation (item 10): without a trusted
    /// clock the key still rotates after 24 hours of running.
    link_rotated_at_ms: u64,
    /// Day-key bytes read from disk but not restored (no trusted clock). Kept verbatim
    /// so a later save never throws the keys away.
    pub(super) saved_day_keys: Option<Zeroizing<Vec<u8>>>,
    pub(super) days_authoritative: bool,
    pub(super) file_saved_at_ms: Option<u64>,
    seq_by_id: HashMap<MessageId, u64>,
    next_seq: u64,
    read_seq: u64,
    max_seq_given: u64,
    pub(super) blocked: BTreeMap<String, BlockedAuthor>,
    /// The wall clock at the last count of quiet time, and what was counted since
    /// the blocks were last marked for saving.
    quiet_seen_wall: Option<u64>,
    quiet_unsaved: u64,
    up: HashMap<LinkId, UpNeighbour>,
    proof_keys: HashMap<(LinkId, u64), (NeighbourKey, Code, Code)>,
    proof_seen: HashMap<(LinkId, u64), [u8; 32]>,
    proof_seen_at: HashMap<(LinkId, u64), u64>,
    proof_sent_for: HashMap<LinkId, (Code, Code)>,
    proof_sent_at: HashMap<LinkId, u64>,
    last_verify_at: HashMap<LinkId, u64>,
    /// Last neighbour key that was up on each link and when it went down (mono ms).
    last_down: HashMap<LinkId, (NeighbourKey, u64)>,
    pending_frames: HashMap<LinkId, VecDeque<Vec<u8>>>,
    writers: HashMap<(LinkId, u64), tokio::sync::mpsc::Sender<WriterItem>>,
    pub(super) name_day_changed: bool,
    pub(super) day_signs_seen: Option<String>,
    pub(super) dirty: bool,
    pub(super) dirty_seq: u64,
    /// The `dirty_seq` the file on disk covers.
    pub(super) saved_seq: u64,
    pub(super) saving: bool,
    pub(super) last_save_ms: u64,
    pub(super) last_fail_ms: u64,
    pub(super) fail_count: u64,
}

impl NearbyInner {
    pub(super) fn mark_dirty(&mut self) {
        self.dirty = true;
        self.dirty_seq = self.dirty_seq.saturating_add(1);
    }

    /// Count the time blocked authors have not been heard from: what the wall clock
    /// moved since the last look, but never more than an hour a look.
    pub(super) fn age_blocks(&mut self, now_secs: u64) {
        let last = self.quiet_seen_wall.replace(now_secs);
        let passed = last
            .map_or(0, |last| now_secs.saturating_sub(last))
            .min(QUIET_STEP_MAX_SECS);
        if self.blocked.is_empty() {
            self.quiet_unsaved = 0;
            return;
        }
        for entry in self.blocked.values_mut() {
            entry.quiet_secs = entry.quiet_secs.saturating_add(passed);
        }
        self.quiet_unsaved = self.quiet_unsaved.saturating_add(passed);
        if self.quiet_unsaved >= QUIET_STEP_MAX_SECS {
            self.quiet_unsaved = 0;
            self.mark_dirty();
        }
    }

    /// A note or an Ask step from `author` arrived, shown or not. The author bytes are
    /// not verified here: a forged one can only make a block stay.
    pub(super) fn note_heard(&mut self, class: u8, wire: &[u8]) {
        if self.blocked.is_empty() {
            return;
        }
        let start = if class == pathweft_core::spread::CLASS_ASK {
            1
        } else {
            2
        };
        let Some(author) = wire
            .get(start..start + 64)
            .and_then(|bytes| <&[u8; 64]>::try_from(bytes).ok())
            .and_then(|bytes| PublicKey::from_bytes(bytes).ok())
        else {
            return;
        };
        if let Some(entry) = self.blocked.get_mut(&author.to_string())
            && entry.quiet_secs > 0
        {
            entry.quiet_secs = 0;
            self.mark_dirty();
        }
    }

    /// Whether a save is due at `mono_ms`. Pure check (2): `saving` is only set
    /// by [`NearbyInner::begin_save`] when this returns true, so a not-due tick
    /// can never wedge the regular save off for good.
    fn save_due(&self, mono_ms: u64) -> bool {
        if !self.dirty || self.saving {
            return false;
        }
        let backoff = (5_000u64 << self.fail_count.min(6)).min(SAVE_INTERVAL_MS);
        // After a failure only the backoff counts: a start whose first save fails has no
        // last save, and must not try again on every tick.
        if self.fail_count > 0 {
            mono_ms.wrapping_sub(self.last_fail_ms) >= backoff
        } else {
            mono_ms.wrapping_sub(self.last_save_ms) >= SAVE_INTERVAL_MS
        }
    }

    fn begin_save(&mut self, mono_ms: u64) -> bool {
        if self.save_due(mono_ms) {
            self.saving = true;
            true
        } else {
            false
        }
    }

    /// Drop per-link leftovers that no live link needs any more (A6). `live` is the
    /// bound-or-up link set from the last sync; young entries survive a flap.
    fn prune(&mut self, mono_ms: u64, live: &HashSet<LinkId>, live_conns: &HashSet<(LinkId, u64)>) {
        self.last_down.retain(|link, (_, at)| {
            live.contains(link) || mono_ms.saturating_sub(*at) < KEY_CHURN_WAIT_MS
        });
        self.writers.retain(|key, _| live_conns.contains(key));
        self.pending_frames.retain(|link, _| live.contains(link));
        self.proof_sent_for.retain(|link, _| live.contains(link));
        self.proof_sent_at.retain(|link, _| live.contains(link));
        self.last_verify_at.retain(|link, _| live.contains(link));
        let fresh: HashSet<(LinkId, u64)> = self
            .proof_seen_at
            .iter()
            .filter(|(_, at)| mono_ms.saturating_sub(**at) < 600_000)
            .map(|(key, _)| *key)
            .collect();
        self.proof_keys
            .retain(|key, _| live_conns.contains(key) || fresh.contains(key));
        // proof_seen is keyed by the arriving connection; it only needs the
        // freshness window, not liveness.
        self.proof_seen.retain(|key, _| fresh.contains(key));
        self.proof_seen_at
            .retain(|key, at| live_conns.contains(key) || mono_ms.saturating_sub(*at) < 600_000);
    }
}

pub(super) struct NearbyRuntime {
    pub(super) inner: Mutex<NearbyInner>,
    /// Latest private-activity time per link (mono ms), recorded by private
    /// sends without touching the inner lock (8) and handed to the core on
    /// the tick.
    activity: Mutex<std::collections::HashMap<LinkId, u64>>,
    /// Tests only: every link activity was ever recorded for; the tick drains `activity`.
    #[cfg(test)]
    noted: Mutex<HashSet<LinkId>>,
    path: PathBuf,
    /// One save at a time, from its snapshot to its write, so that a save that was
    /// still running at stop cannot replace the newer stop-save.
    pub(super) writing: Arc<tokio::sync::Mutex<()>>,
    /// One waiter at a time in [`NearbyRuntime::save_own`], so that changes that
    /// come together share a write.
    own_turn: tokio::sync::Mutex<()>,
    /// Single serialized worker for save-before-receive Ask-to-chat commits.
    pub(super) ask_commit_tx: Mutex<Option<tokio::sync::mpsc::Sender<nearby_ask::AskCommitItem>>>,
    /// Tests only: 0 = real system wall clock, 1 = untrusted (`None`), >= 2 = wall_ms.
    #[cfg(test)]
    pub(super) wall_override: Arc<std::sync::atomic::AtomicU64>,
    /// Tests only: added to `started.elapsed()` so simulated time advances monotonic
    /// timers (churn wait, write window, repeats) in lockstep with `wall_override`.
    #[cfg(test)]
    pub(super) mono_offset_ms: Arc<std::sync::atomic::AtomicU64>,
    /// Tests only: the spacing of background saves, so that a test can make it long.
    #[cfg(test)]
    pub(super) own_spacing_ms: std::sync::atomic::AtomicU64,
    /// Tests only: this node has no trusted clock.
    #[cfg(test)]
    no_clock: std::sync::atomic::AtomicBool,
    /// Tests only: how far both clocks are ahead of the real ones.
    #[cfg(test)]
    ahead_ms: std::sync::atomic::AtomicU64,
    /// Tests only: how far the wall clock alone is behind.
    #[cfg(test)]
    wall_behind_ms: std::sync::atomic::AtomicU64,
    /// Tests only: how many times the state was written.
    #[cfg(test)]
    pub(super) writes: Arc<std::sync::atomic::AtomicUsize>,
    /// Tests only: runs once on the blocking worker, before the next write.
    #[cfg(test)]
    pub(super) before_write: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    started: Instant,
    state_weak: Mutex<Option<Weak<State>>>,
}

/// Candidate ask-state data for atomic save-before-receive snapshots.
pub(super) struct AskSnapshotOverride<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) revision: u64,
    pub(super) needed_day_keys: &'a [PublicKey],
    pub(super) signer_day: Option<PublicKey>,
    pub(super) now_secs: u64,
}

impl NearbyRuntime {
    pub(super) fn bind_state(self: &Arc<Self>, weak: Weak<State>) {
        *self.state_weak.lock().unwrap() = Some(weak.clone());
        self.start_ask_worker(weak);
    }

    fn load_plain(path: &Path, owner: NodeId, identity: &Identity) -> Result<Option<PlainState>> {
        let Some(file) = storage::read_private_json::<StateFile>(path, NEARBY_STATE_LIMIT)? else {
            return Ok(None);
        };
        ensure!(
            file.version == NEARBY_FILE_VERSION,
            "unsupported nearby state version"
        );
        ensure!(file.owner == owner, "{}", storage::OLDER_IDENTITY);
        let opened = identity
            .open_at_rest(STATE_LABEL, &file.sealed)
            .map_err(|_| anyhow::anyhow!("saved nearby state failed authentication"))?;
        let plain: PlainState = serde_json::from_slice(&opened)?;
        ensure!(plain.version == 1, "unsupported nearby state version");
        Ok(Some(plain))
    }

    pub(super) fn open(config: &Config, identity: &Identity) -> Result<Self> {
        #[cfg(test)]
        {
            Self::open_with_clock(
                config,
                identity,
                Arc::new(std::sync::atomic::AtomicU64::new(0)),
            )
        }
        #[cfg(not(test))]
        {
            Self::open_at(config, identity, wall_now_ms())
        }
    }

    /// As [`Self::open`], at the wall time `wall_ms`.
    fn open_at(config: &Config, identity: &Identity, wall_ms: Option<u64>) -> Result<Self> {
        Self::open_impl(
            config,
            identity,
            wall_ms,
            #[cfg(test)]
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
        )
    }

    #[cfg(test)]
    pub(super) fn open_with_clock(
        config: &Config,
        identity: &Identity,
        wall_override: Arc<std::sync::atomic::AtomicU64>,
    ) -> Result<Self> {
        let wall_ms = match wall_override.load(std::sync::atomic::Ordering::Relaxed) {
            0 => wall_now_ms(),
            1 => None,
            ms => Some(ms),
        };
        Self::open_impl(config, identity, wall_ms, wall_override)
    }

    fn open_impl(
        config: &Config,
        identity: &Identity,
        wall_ms: Option<u64>,
        #[cfg(test)] wall_override: Arc<std::sync::atomic::AtomicU64>,
    ) -> Result<Self> {
        let owner = identity.id();
        let path = storage::state_path(&config.control_socket, ".nearby.json")?;
        // B3: a damaged, oversized or newer state file must never stop the node. Move
        // it aside (one fixed name, replaced each time) and start empty.
        let plain = match Self::load_plain(&path, owner, identity) {
            Ok(plain) => plain,
            Err(error) => {
                let aside = StateFile::aside_path(&path);
                let _ = std::fs::remove_file(&aside);
                if std::fs::rename(&path, &aside).is_err() {
                    // Best effort: leave the file; starting empty still must not fail.
                    let _ = std::fs::remove_file(&path);
                }
                eprintln!("nearby: saved state set aside ({error})");
                None
            }
        };
        let _ = storage::discard_private_temporary(&path, owner, NEARBY_STATE_LIMIT);
        let wall_secs = trusted_wall_secs(wall_ms);
        // Whether the file holds a key or note that this start has dropped.
        let mut dropped = false;
        let mut saved_notes = 0;
        let mut days = DayIdentityManager::new();
        let mut saved_day_keys: Option<Zeroizing<Vec<u8>>> = None;
        let mut days_authoritative = true;
        let mut exported: Vec<ExportedMessage> = Vec::new();
        let mut seen: Vec<MessageId> = Vec::new();
        let mut seq_by_id: HashMap<MessageId, u64> = HashMap::new();
        let (mut next_seq, mut read_seq, mut blocked, mut name_day_changed) =
            (1_u64, 0_u64, BTreeMap::new(), false);
        let mut file_saved_at_ms: Option<u64> = None;
        let mut blocked_keys: Vec<PublicKey> = Vec::new();
        if let Some(plain) = plain.as_ref() {
            file_saved_at_ms = plain.saved_at_ms;
            next_seq = plain.next_seq.max(1);
            read_seq = plain.read_seq;
            name_day_changed = plain.name_day_changed;
            for author in &plain.blocked {
                if let Ok(key) = author.author.parse::<PublicKey>() {
                    blocked_keys.push(key);
                }
                blocked.insert(author.author.clone(), author.clone());
            }
        }
        let downtime_secs = match (file_saved_at_ms, wall_ms) {
            (Some(saved), Some(now)) if now >= saved => (now - saved) / 1000,
            _ => 0,
        };
        // Restore order (contract & D3): restore AskState FIRST so its needed_day_keys
        // protect retired day keys when DayIdentityManager::restore prunes below.
        let ask = nearby_ask::AskNodeState::open(
            identity,
            plain.as_ref(),
            wall_secs,
            downtime_secs,
            &blocked_keys,
        )?;
        let needed_day_keys = wall_secs
            .map(|now| ask.needed_day_keys(now))
            .unwrap_or_default();
        if let Some(plain) = plain {
            let day_keys_hex = Zeroizing::new(plain.day_keys_hex);
            if !day_keys_hex.is_empty()
                && let Ok(bytes) = hex::decode(&*day_keys_hex)
            {
                match DayIdentityManager::restore(&bytes, wall_secs, &needed_day_keys) {
                    Ok(restored) => {
                        // The two differ in length only by the keys that were dropped.
                        dropped = restored.export().len() < bytes.len();
                        days = restored;
                    }
                    Err(_) => {
                        saved_day_keys = Some(Zeroizing::new(bytes));
                        days_authoritative = false;
                    }
                }
            }
            if wall_secs.is_some() {
                saved_notes = plain.messages.len();
                for saved in &plain.messages {
                    let Ok(wire) = hex::decode(&saved.wire_hex) else {
                        continue;
                    };
                    exported.push(ExportedMessage {
                        wire,
                        hops: saved.hops,
                        age_secs: saved.age_secs,
                        own: saved.own,
                        passed_on: saved.passed_on,
                        shown_wall_secs: saved.shown_wall_secs,
                    });
                }
                seen = plain
                    .seen
                    .iter()
                    .filter_map(|s| {
                        let bytes = hex::decode(s).ok()?;
                        <[u8; 16]>::try_from(bytes.as_slice()).ok().map(MessageId)
                    })
                    .collect();
                for saved in &plain.messages {
                    if let Ok(wire) = hex::decode(&saved.wire_hex)
                        && let Some(id) = pathweft_core::nearby::message_id_from_wire(&wire)
                    {
                        seq_by_id.insert(id, saved.seq);
                        next_seq = next_seq.max(saved.seq.saturating_add(1));
                    }
                }
            }
        }
        days.set_needed_day_keys(&needed_day_keys);
        // The app keeps the rules acceptance (node contract); the node must be able to
        // compose once the app sends, so it marks the current version accepted.
        days.accept_rules(RULES_VERSION);
        let clock = Clock {
            mono_ms: 0,
            wall_secs,
        };
        let mut spread = if wall_secs.is_some() {
            Spread::restore(exported, downtime_secs, clock, Box::new(SodiumRandom))
        } else {
            Spread::new(Box::new(SodiumRandom))
        };
        if wall_secs.is_some() {
            seq_by_id.retain(|id, _| spread.get(id).is_some());
            spread.restore_seen(&seen);
            dropped |= seq_by_id.len() < saved_notes;
        } else {
            seq_by_id.clear();
        }
        let day_signs_seen = wall_secs
            .and_then(|now| days.current_public_key(now))
            .map(|k| author_signs(&k));
        let link_identity = Arc::new(
            Identity::generate()
                .map_err(|_| anyhow::anyhow!("could not generate the nearby link key"))?,
        );
        let link_expires_at = match wall_secs {
            Some(now) => next_local_4am(now, |_| 0),
            None => u64::MAX,
        };
        Ok(Self {
            inner: Mutex::new(NearbyInner {
                spread,
                days,
                ask,
                link_identity,
                link_expires_at,
                link_expiry_by_tick: false,
                link_generation: 0,
                link_rotated_at_ms: 0,
                saved_day_keys,
                days_authoritative,
                file_saved_at_ms,
                seq_by_id,
                next_seq,
                read_seq,
                max_seq_given: read_seq,
                blocked,
                quiet_seen_wall: None,
                quiet_unsaved: 0,
                up: HashMap::new(),
                proof_keys: HashMap::new(),
                proof_seen: HashMap::new(),
                proof_seen_at: HashMap::new(),
                proof_sent_for: HashMap::new(),
                proof_sent_at: HashMap::new(),
                last_verify_at: HashMap::new(),
                last_down: HashMap::new(),
                pending_frames: HashMap::new(),
                writers: HashMap::new(),
                name_day_changed,
                day_signs_seen,
                // What this start dropped must leave the file too, also when nothing
                // else changes: the first tick writes it again. Without a trusted clock
                // nothing is dropped for its age and this writes nothing: the day keys stay
                // in the file until a start with a right clock. The notes are not loaded
                // then, so a later save for another reason writes an empty list of them.
                dirty: dropped,
                dirty_seq: u64::from(dropped),
                saved_seq: 0,
                saving: false,
                last_save_ms: u64::MAX / 2 - SAVE_INTERVAL_MS,
                last_fail_ms: 0,
                fail_count: 0,
            }),
            activity: Mutex::new(HashMap::new()),
            #[cfg(test)]
            noted: Mutex::default(),
            path,
            writing: Arc::default(),
            own_turn: tokio::sync::Mutex::default(),
            ask_commit_tx: Mutex::new(None),
            #[cfg(test)]
            wall_override,
            #[cfg(test)]
            mono_offset_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            #[cfg(test)]
            own_spacing_ms: std::sync::atomic::AtomicU64::new(OWN_SAVE_SPACING_MS),
            #[cfg(test)]
            no_clock: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            ahead_ms: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            wall_behind_ms: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            writes: Arc::default(),
            #[cfg(test)]
            before_write: Mutex::new(None),
            started: Instant::now(),
            state_weak: Mutex::new(None),
        })
    }

    /// Nearby is off (item 10): remove the saved state (the sealed day keys with it)
    /// so turning it back on starts empty. Only agreed Ask to chat rows the app has
    /// not saved as contacts yet are kept, and wait for Nearby to be on again.
    /// `forget` is a contact the person deleted: its row counts as saved.
    pub(super) fn discard_saved_at(
        path: &Path,
        identity: &Identity,
        forget: Option<NodeId>,
    ) -> Result<()> {
        let _ = std::fs::remove_file(StateFile::aside_path(path));
        let owner = identity.id();
        let kept = Self::load_plain(path, owner, identity)
            .ok()
            .flatten()
            .and_then(|plain| {
                nearby_ask::unsaved_agreed_only(identity, &plain.ask_state, forget).map(
                    |ask_state| PlainState {
                        version: 1,
                        saved_at_ms: None,
                        next_seq: 1,
                        read_seq: 0,
                        day_keys_hex: String::new(),
                        name_day_changed: false,
                        messages: Vec::new(),
                        seen: Vec::new(),
                        blocked: Vec::new(),
                        ask_state,
                        ask_revision: plain.ask_revision,
                        ask_peer_day_ends: Vec::new(),
                        ask_carried: Vec::new(),
                    },
                )
            });
        match kept {
            // A failed write leaves the old file: it is tried again at the next start.
            Some(plain) => seal_and_write(path, identity, plain),
            None => match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            },
        }
    }

    /// Tests only: hold the Nearby lock, as a long status or read would.
    #[cfg(test)]
    pub(super) fn hold_inner(&self) -> impl Sized + '_ {
        self.inner.lock().unwrap()
    }

    /// Tests only: whether private activity was recorded for `link`.
    #[cfg(test)]
    pub(super) fn activity_noted(&self, link: LinkId) -> bool {
        self.noted.lock().unwrap().contains(&link)
    }

    pub(super) fn mono_ms(&self) -> u64 {
        let base = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        #[cfg(test)]
        {
            base.saturating_add(
                self.mono_offset_ms
                    .load(std::sync::atomic::Ordering::Relaxed),
            )
            .saturating_add(self.ahead_ms.load(std::sync::atomic::Ordering::Relaxed))
        }
        #[cfg(not(test))]
        {
            base
        }
    }

    pub(super) fn wall_ms(&self) -> Option<u64> {
        #[cfg(test)]
        {
            let override_ms = self
                .wall_override
                .load(std::sync::atomic::Ordering::Relaxed);
            match override_ms {
                0 => {}
                1 => return None,
                ms => {
                    return Some(
                        ms.saturating_add(self.ahead_ms.load(std::sync::atomic::Ordering::Relaxed))
                            .saturating_sub(
                                self.wall_behind_ms
                                    .load(std::sync::atomic::Ordering::Relaxed),
                            ),
                    );
                }
            }
        }
        let ms = wall_now_ms();
        #[cfg(test)]
        let ms = ms.map(|ms| {
            ms.saturating_add(self.ahead_ms.load(std::sync::atomic::Ordering::Relaxed))
                .saturating_sub(
                    self.wall_behind_ms
                        .load(std::sync::atomic::Ordering::Relaxed),
                )
        });
        ms
    }

    /// Tests only: the wall clock says `ms` less from now on, so that what is written
    /// now is that old after the next start.
    #[cfg(test)]
    pub(super) fn live_in_the_past(&self, ms: u64) {
        self.wall_behind_ms
            .store(ms, std::sync::atomic::Ordering::Relaxed);
    }

    /// Tests only: both clocks run on by `ms` at once.
    #[cfg(test)]
    pub(super) fn run_on(&self, ms: u64) {
        self.ahead_ms
            .fetch_add(ms, std::sync::atomic::Ordering::Relaxed);
    }

    /// Tests only: how many day keys and notes the file holds now.
    #[cfg(test)]
    pub(super) fn in_file(&self, identity: &Identity) -> Option<(usize, usize)> {
        let plain = Self::load_plain(&self.path, identity.id(), identity).unwrap()?;
        let bytes = hex::decode(&plain.day_keys_hex).unwrap();
        // version(1) + rules(4) + had key(1) + name length(1) + name + number of keys(1)
        let keys = bytes[7 + usize::from(bytes[6])];
        Some((usize::from(keys), plain.messages.len()))
    }

    /// Tests only: as after a start without a trusted clock, the saved day keys kept
    /// unread.
    #[cfg(test)]
    pub(super) fn forget_clock(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.saved_day_keys = Some(inner.days.export());
        inner.days = DayIdentityManager::new();
        inner.days_authoritative = false;
        self.no_clock
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn clock(&self) -> Clock {
        #[cfg(test)]
        if self.no_clock.load(std::sync::atomic::Ordering::Relaxed) {
            return Clock {
                mono_ms: self.mono_ms(),
                wall_secs: None,
            };
        }
        Clock {
            mono_ms: self.mono_ms(),
            wall_secs: trusted_wall_secs(self.wall_ms()),
        }
    }

    /// What the person did themselves (name, block, unblock, own note, Ask actions and day
    /// key) is written at once, not with the next regular save: a phone that restarts
    /// without a stop must not forget it. Received notes and read marks do not come here,
    /// so strangers cannot cause writes.
    ///
    /// For a change nobody waits on: writes that come together are joined, at most
    /// about one per second. The pause is never slept with `own_turn` held.
    ///
    /// Call after the change is made and marked dirty. An error means it is only in
    /// memory; the tick tries again.
    pub(super) async fn save_own(&self, identity: Arc<Identity>) -> Result<()> {
        let wanted = self.inner.lock().unwrap().dirty_seq;
        loop {
            let pause = {
                let _turn = self.own_turn.lock().await;
                let (saved, last) = {
                    let inner = self.inner.lock().unwrap();
                    let last = if inner.fail_count > 0 {
                        inner.last_fail_ms
                    } else {
                        inner.last_save_ms
                    };
                    (inner.saved_seq >= wanted, last)
                };
                if saved {
                    return Ok(());
                }
                let since = self.mono_ms().wrapping_sub(last);
                let pause = self.own_spacing_ms().saturating_sub(since);
                if pause == 0 {
                    return self.save_blocking(identity).await;
                }
                pause
            };
            tokio::time::sleep(Duration::from_millis(pause)).await;
        }
    }

    /// The same, for a request that answers only once the change is on disk (block,
    /// unblock, Ask actions): no pause. The app holds one lock for every request while
    /// it waits, so a pause here would hold up private sends, events and "Stop network".
    pub(super) async fn save_own_now(&self, identity: Arc<Identity>) -> Result<()> {
        let wanted = self.inner.lock().unwrap().dirty_seq;
        let _turn = self.own_turn.lock().await;
        if self.inner.lock().unwrap().saved_seq >= wanted {
            return Ok(());
        }
        self.save_blocking(identity).await
    }

    fn own_spacing_ms(&self) -> u64 {
        #[cfg(test)]
        return self
            .own_spacing_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(test))]
        OWN_SAVE_SPACING_MS
    }

    /// Snapshot `PlainState` under the already-held `inner` lock, setting `needed_day_keys`
    /// right before exporting `days`. When `ask_override` is passed (for atomic
    /// save-before-receive), `inner.ask` is not mutated yet and the snapshot uses the
    /// candidate ask bytes and its `needed_day_keys`.
    pub(super) fn snapshot_plain_locked(
        &self,
        inner: &mut NearbyInner,
        mono: u64,
        ask_override: Option<AskSnapshotOverride<'_>>,
    ) -> (PlainState, u64) {
        let wall_ms = self
            .wall_ms()
            .filter(|ms| trusted_wall_secs(Some(*ms)).is_some());
        let wall_secs = trusted_wall_secs(wall_ms);
        let saved_at_ms = wall_ms.or(inner.file_saved_at_ms);

        let had_override = ask_override.is_some();
        let (ask_state, ask_revision, snapshot_seq) = match ask_override {
            Some(ov) => {
                if let Some(signer) = ov.signer_day {
                    inner.days.mark_used(&signer, ov.now_secs);
                }
                inner.days.set_needed_day_keys(ov.needed_day_keys);
                // Numbered now: what changes during the write must not count as saved.
                inner.mark_dirty();
                (ov.bytes.to_vec(), ov.revision, inner.dirty_seq)
            }
            None => {
                if let Some(now) = wall_secs {
                    inner.sync_needed_day_keys(now);
                }
                inner.sync_ask_blocks(wall_secs.unwrap_or(0));
                let bytes = if inner.ask.authoritative {
                    inner.ask.state.export()
                } else if let Some(saved) = &inner.ask.saved_bytes {
                    saved.to_vec()
                } else {
                    inner.ask.state.export()
                };
                (bytes, inner.ask.revision, inner.dirty_seq)
            }
        };

        let day_keys: Zeroizing<Vec<u8>> = if inner.days_authoritative {
            inner.days.export()
        } else if let Some(saved) = &inner.saved_day_keys {
            saved.clone()
        } else {
            inner.days.export()
        };

        // Restore needed_day_keys back to the committed ask state if we used an override.
        if had_override && let Some(now) = wall_secs {
            inner.sync_needed_day_keys(now);
        }

        let exported = inner.spread.export(mono);
        let mut messages: Vec<PlainMessage> = exported
            .iter()
            .filter_map(|rec| {
                let id = pathweft_core::nearby::message_id_from_wire(&rec.wire)?;
                let seq = inner.seq_by_id.get(&id).copied()?;
                Some(PlainMessage {
                    wire_hex: hex::encode(&rec.wire),
                    hops: rec.hops,
                    age_secs: rec.age_secs,
                    own: rec.own,
                    passed_on: rec.passed_on,
                    shown_wall_secs: rec.shown_wall_secs,
                    seq,
                })
            })
            .collect();
        messages.sort_by_key(|m| m.seq);
        let ask_clock = Clock {
            mono_ms: mono,
            wall_secs,
        };
        let plain = PlainState {
            version: 1,
            saved_at_ms,
            next_seq: inner.next_seq,
            read_seq: inner.read_seq,
            day_keys_hex: hex::encode(&*Zeroizing::new(day_keys.to_vec())),
            name_day_changed: inner.name_day_changed,
            messages,
            seen: inner
                .spread
                .export_seen()
                .iter()
                .map(|id| hex::encode(id.0))
                .collect(),
            blocked: inner.blocked.values().cloned().collect(),
            ask_state,
            ask_revision,
            ask_peer_day_ends: inner.ask.export_peer_day_ends(wall_secs),
            ask_carried: inner.ask.spreader.export_carried(ask_clock),
        };
        inner.file_saved_at_ms = saved_at_ms;
        (plain, snapshot_seq)
    }

    /// Phase 1 of a save (short, under the lock): clone the plain state out.
    fn snapshot_plain(&self) -> Result<(PlainState, u64)> {
        let mut inner = self.inner.lock().unwrap();
        let mono = self.mono_ms();
        Ok(self.snapshot_plain_locked(&mut inner, mono, None))
    }

    /// Seal and write `plain` on a blocking worker while holding `turn`, never holding
    /// the Nearby `inner` lock.
    pub(super) async fn write_plain_with_turn(
        &self,
        turn: tokio::sync::OwnedMutexGuard<()>,
        identity: Arc<Identity>,
        plain: PlainState,
    ) -> Result<()> {
        let path = self.path.clone();
        #[cfg(test)]
        let before_write = self.before_write.lock().unwrap().take();
        #[cfg(test)]
        let writes = self.writes.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let _turn = turn;
            #[cfg(test)]
            if let Some(hook) = before_write {
                hook();
            }
            #[cfg(test)]
            writes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            seal_and_write(&path, &identity, plain)
        })
        .await
        .context("nearby save task stopped")
        .and_then(|result| result)
    }

    /// Phase 2 runs on a blocking worker (E-45): seal outside every lock, write, and
    /// only then clear `dirty` (and only if nothing changed since the snapshot).
    async fn save_blocking(&self, identity: Arc<Identity>) -> Result<()> {
        // Held by the blocking worker until the file is written, also when this
        // future is dropped.
        let turn = self.writing.clone().lock_owned().await;
        let snapshot = self.snapshot_plain();
        let mono = self.mono_ms();
        // A task that stops (a panic) is a failed save like any other, so that
        // `saving` is always cleared and the save is tried again.
        let written = match snapshot {
            Ok((plain, seq)) => self
                .write_plain_with_turn(turn, identity, plain)
                .await
                .map(|()| seq),
            Err(error) => Err(error),
        };
        let mut inner = self.inner.lock().unwrap();
        inner.saving = false;
        match written {
            Ok(seq) => {
                inner.last_save_ms = mono;
                inner.fail_count = 0;
                inner.saved_seq = inner.saved_seq.max(seq);
                if inner.dirty_seq == seq {
                    inner.dirty = false;
                }
                Ok(())
            }
            Err(error) => {
                inner.last_fail_ms = mono;
                inner.fail_count = inner.fail_count.saturating_add(1);
                Err(error)
            }
        }
    }
}

/// Seal `plain` to this phone and replace the file. Blocking.
fn seal_and_write(path: &Path, identity: &Identity, mut plain: PlainState) -> Result<()> {
    let owner = identity.id();
    let mut json = serde_json::to_vec(&plain)?;
    if json.len() > NEARBY_STATE_LIMIT && !plain.ask_carried.is_empty() {
        // Carried third-party steps are soft cache: drop them first so ask state
        // and day keys always fit within NEARBY_STATE_LIMIT.
        plain.ask_carried.clear();
        json = serde_json::to_vec(&plain)?;
    }
    ensure!(
        json.len() <= NEARBY_STATE_LIMIT,
        "nearby state is too large"
    );
    let sealed = identity.seal_at_rest(STATE_LABEL, &json)?;
    let file = StateFile {
        version: NEARBY_FILE_VERSION,
        owner,
        sealed,
    };
    let bytes = serde_json::to_vec(&file)?;
    storage::write_private_state(path, owner, &bytes, NEARBY_STATE_LIMIT)
}

impl StateFile {
    fn aside_path(path: &Path) -> PathBuf {
        let mut aside = path.to_path_buf().into_os_string();
        aside.push(".bad");
        PathBuf::from(aside)
    }
}

/// Sign a neighbour proof with the link key over this session's binding and both link
/// codes: a proof copied to another session (a relay) does not verify there (A3).
fn proof_sign(
    link_identity: &Identity,
    binding: &LinkBinding,
    own_code: Code,
    peer_code: Code,
) -> Result<Vec<u8>> {
    let public = link_identity.public_key().to_bytes();
    let mut data = Vec::with_capacity(32 + 16 + 16 + 64);
    data.extend_from_slice(binding.as_bytes());
    data.extend_from_slice(&own_code.0);
    data.extend_from_slice(&peer_code.0);
    data.extend_from_slice(&public);
    let signature = link_identity.sign(PROOF_DOMAIN, &data)?;
    let mut out = Vec::with_capacity(PROOF_BYTES);
    out.extend_from_slice(PROOF_MAGIC);
    out.push(PROOF_VERSION);
    out.extend_from_slice(&own_code.0);
    out.extend_from_slice(&public);
    out.extend_from_slice(&signature);
    Ok(out)
}

fn proof_verify(
    binding: &LinkBinding,
    sender_code: Code,
    receiver_code: Code,
    public: &PublicKey,
    signature: &[u8; 64],
) -> bool {
    let mut data = Vec::with_capacity(32 + 16 + 16 + 64);
    data.extend_from_slice(binding.as_bytes());
    data.extend_from_slice(&sender_code.0);
    data.extend_from_slice(&receiver_code.0);
    data.extend_from_slice(&public.to_bytes());
    public.verify(PROOF_DOMAIN, &data, signature)
}

/// The stable neighbour key for a proven link identity: derived from its public key
/// alone, so it is the same on every reconnect of that link key and the neighbour
/// must prove the matching secret on each fresh link before the key is used here.
fn proof_key(public: &PublicKey) -> NeighbourKey {
    let digest = Sha256::new()
        .chain_update(PROOF_KEY_DOMAIN)
        .chain_update(public.to_bytes())
        .finalize();
    let mut out = [0_u8; 16];
    out.copy_from_slice(&digest[..16]);
    NeighbourKey(out)
}

impl State {
    pub(super) fn nearby_runtime(&self) -> Result<&NearbyRuntime> {
        self.nearby.as_deref().ok_or_else(|| err("nearby_off"))
    }

    pub(super) fn nearby_arc(&self) -> Result<Arc<NearbyRuntime>> {
        self.nearby.clone().ok_or_else(|| err("nearby_off"))
    }

    /// An already-open protected handle for a discovery link, if one is live. Nearby
    /// never dials (`ensure_hop` is not used): a link that is not open carries nothing.
    fn nearby_handle_for(&self, rt: &DiscoveryRuntime, link: LinkId) -> Option<OutboundHandle> {
        if !self.protected_links {
            return None;
        }
        let entry = rt.link_entry(link)?;
        match entry.target {
            DiscoveryTarget::Adapter { slot, .. } => {
                self.links.lookup_adapter(&slot, None).ok().flatten()
            }
            DiscoveryTarget::Tcp {
                address,
                expected_peer,
            } => self
                .links
                .live_tcp(address, expected_peer)
                .or_else(|| self.links.inbound_tcp(address.ip())),
        }
    }

    /// Queue one frame on a link's low queue through its writer task; never waits (B2).
    /// Returns whether the frame has its place. Creates the per-link writer task on
    /// first use; that task reports `Written` in send order and ends with its link.
    pub(super) fn nearby_enqueue(
        &self,
        runtime: &Arc<NearbyRuntime>,
        link: LinkId,
        item: WriterItem,
    ) -> bool {
        let Some(rt) = &self.discovery else {
            return false;
        };
        let Some(handle) = self.nearby_handle_for(rt, link) else {
            return false;
        };
        let conn = conn_of(handle.context().binding());
        let key = (link, conn);
        let sender = {
            let mut inner = runtime.inner.lock().unwrap();
            match inner.writers.get(&key) {
                Some(sender) => sender.clone(),
                None => {
                    let (tx, rx) = tokio::sync::mpsc::channel(WRITER_CHANNEL);
                    let runtime2 = runtime.clone();
                    let weak_slot = runtime.state_weak.lock().unwrap().clone();
                    tokio::spawn(async move {
                        let mut rx = rx;
                        while let Some(item) = rx.recv().await {
                            // The task ends with its connection (1): a replaced
                            // protected link must not keep writing to the old handle.
                            if handle.is_closed() {
                                break;
                            }
                            let (number, bytes) = match item {
                                WriterItem::Proof(bytes) | WriterItem::AskFrame(bytes) => {
                                    let _ = handle.queue_low_frame(bytes).await;
                                    continue;
                                }
                                WriterItem::Frame(number, bytes) => (number, bytes),
                            };
                            // Written is reported only when the frame was written to
                            // the pipe; a dropped frame lapses in the core instead.
                            if handle.queue_low_frame(bytes).await.is_ok()
                                && let Some(state) = weak_slot.as_ref().and_then(Weak::upgrade)
                            {
                                let clock = runtime2.clock();
                                let outputs = {
                                    let mut inner = runtime2.inner.lock().unwrap();
                                    inner.spread.handle(clock, Input::Written { link, number })
                                };
                                state.nearby_process(outputs);
                            }
                        }
                    });
                    inner.writers.insert(key, tx.clone());
                    tx
                }
            }
        };
        sender.try_send(item).is_ok()
    }

    /// Carry out spreading outputs without ever waiting: record deliveries/removals
    /// under the inner lock, then queue every send on its link's writer task.
    pub(super) fn nearby_process(&self, outputs: Vec<Output>) {
        let Ok(runtime) = self.nearby_arc() else {
            return;
        };
        let mut sends: Vec<(LinkId, u64, Vec<u8>)> = Vec::new();
        {
            let mut inner = runtime.inner.lock().unwrap();
            for output in outputs {
                match output {
                    Output::Send {
                        link,
                        number,
                        frame,
                    } => {
                        if let Ok(bytes) = frame.encode() {
                            sends.push((link, number, bytes));
                        }
                    }
                    Output::Delivered { message, own, .. } => {
                        let id = message.id();
                        if !inner.seq_by_id.contains_key(&id) {
                            let seq = inner.next_seq;
                            inner.next_seq = seq.saturating_add(1);
                            inner.seq_by_id.insert(id, seq);
                        }
                        if !own && let Some(now) = runtime.clock().wall_secs {
                            inner
                                .ask
                                .note_channel_message(&message, now, self.nearby_offset());
                        }
                        inner.mark_dirty();
                    }
                    Output::Removed { id, .. } => {
                        inner.seq_by_id.remove(&id);
                        inner.mark_dirty();
                    }
                    Output::OwnPassedOn { .. } => inner.mark_dirty(),
                    _ => {}
                }
            }
        }
        for (link, number, bytes) in sends {
            self.nearby_enqueue(&runtime, link, WriterItem::Frame(number, bytes));
        }
    }

    /// Feed one input to the spreading machine and carry out its outputs. Never waits
    /// on a link write (B2).
    pub(super) fn nearby_input(&self, input: Input) {
        let Ok(runtime) = self.nearby_arc() else {
            return;
        };
        let clock = runtime.clock();
        let outputs = {
            let mut inner = runtime.inner.lock().unwrap();
            inner.spread.handle(clock, input)
        };
        self.nearby_process(outputs);
    }

    /// Record private activity for our own private sends on a discovery link
    /// (B5), without touching the Nearby inner lock (8): a private send must
    /// never wait on Nearby. The tick hands the times to the core.
    pub(super) fn nearby_note_activity(&self, link: LinkId) {
        let Some(runtime) = &self.nearby else {
            return;
        };
        let mono = runtime.mono_ms();
        runtime.activity.lock().unwrap().insert(link, mono);
        #[cfg(test)]
        runtime.noted.lock().unwrap().insert(link);
    }

    /// Feed `PrivateActivity` for our own private sends on a discovery link (B5).
    pub(super) fn nearby_private_addr(&self, via: SocketAddr) {
        // Check Nearby first (8): with it off, a private send does no Nearby work.
        if self.nearby.is_none() {
            return;
        }
        let Some(rt) = &self.discovery else {
            return;
        };
        let link = {
            let entries = rt.links.lock().unwrap();
            entries
                .iter()
                .find(|e| match &e.target {
                    DiscoveryTarget::Tcp { address, .. } => *address == via,
                    DiscoveryTarget::Adapter { slot, .. } => slot == &via.to_string(),
                })
                .map(|e| e.id)
        };
        if let Some(link) = link {
            self.nearby_note_activity(link);
        }
    }

    /// Hand the recorded private-activity times to the core (8). Called on the
    /// tick, outside every send path.
    fn nearby_drain_activity(&self, runtime: &Arc<NearbyRuntime>) {
        let links: Vec<LinkId> = runtime
            .activity
            .lock()
            .unwrap()
            .drain()
            .map(|(link, _)| link)
            .collect();
        for link in links {
            self.nearby_input(Input::PrivateActivity { link });
            self.nearby_ask_on_private_activity(runtime, link);
        }
    }

    /// Replace the link key when its day has ended (04:00, A1). Returns the links that
    /// were up, so the caller can feed `NeighbourDown` after dropping the lock.
    fn nearby_rotate_link_key(&self, runtime: &Arc<NearbyRuntime>) -> Vec<LinkId> {
        let clock = runtime.clock();
        let offset = self.nearby_offset();
        let mono = runtime.mono_ms();
        let mut inner = runtime.inner.lock().unwrap();
        if let Some(now) = clock.wall_secs
            && !inner.link_expiry_by_tick
        {
            inner.link_expires_at = next_local_4am(now, |_| offset);
            inner.link_expiry_by_tick = true;
        }
        if !link_key_change_due(
            clock.wall_secs,
            inner.link_expires_at,
            mono,
            inner.link_rotated_at_ms,
        ) {
            return Vec::new();
        }
        Self::rotate_link_locked(&mut inner, mono, clock.wall_secs, offset)
    }

    fn rotate_link_locked(
        inner: &mut NearbyInner,
        mono: u64,
        now: Option<u64>,
        offset: i32,
    ) -> Vec<LinkId> {
        let Ok(fresh) = Identity::generate() else {
            return Vec::new();
        };
        inner.link_identity = Arc::new(fresh);
        if let Some(now) = now {
            inner.link_expires_at = next_local_4am(now, |_| offset);
        }
        inner.link_rotated_at_ms = mono;
        inner.link_generation = inner.link_generation.saturating_add(1);
        let was_up: Vec<LinkId> = inner.up.keys().copied().collect();
        inner.up.clear();
        inner.proof_keys.clear();
        inner.proof_seen.clear();
        inner.proof_seen_at.clear();
        inner.proof_sent_for.clear();
        inner.proof_sent_at.clear();
        inner.last_down.clear();
        inner.pending_frames.clear();
        inner.writers.clear();
        was_up
    }

    /// Bring the spreading machine's neighbours in line with discovery. Never holds
    /// the engine lock and the inner lock together (B1).
    pub(super) fn nearby_sync(&self) {
        let Ok(runtime) = self.nearby_arc() else {
            return;
        };
        for link in self.nearby_rotate_link_key(&runtime) {
            self.nearby_input(Input::NeighbourDown { link });
            self.nearby_ask_on_neighbour_down(&runtime, link);
        }
        if !self.protected_links {
            self.nearby_down_all();
            return;
        }
        let Some(rt) = &self.discovery else {
            self.nearby_down_all();
            return;
        };
        struct Row {
            link: LinkId,
            own: Code,
            peer: Code,
            /// Live connection on this link (our handle's binding), if any (1).
            /// A row without one cannot be up and cannot prove: proofs are
            /// signed over the sending handle's binding and stored against
            /// the receiver's live handle for the link.
            conn: Option<u64>,
        }
        let up_snapshot: Vec<(LinkId, Code, Code, u64)> = {
            let inner = runtime.inner.lock().unwrap();
            inner
                .up
                .iter()
                .map(|(link, up)| (*link, up.own_code, up.peer_code, up.conn))
                .collect()
        };
        let mut rows: Vec<Row> = Vec::new();
        let mut live: HashSet<LinkId> = HashSet::new();
        {
            let engine = rt.engine.lock().unwrap();
            for link in engine.bound_links(rt.now()) {
                live.insert(link);
                let entry = rt.link_entry(link);
                let eligible = nearby_eligible(
                    engine.link_kind(link).unwrap_or(LinkKind::Other),
                    entry.as_ref(),
                );
                if eligible
                    && engine.nearby_capable(link)
                    && let (Some(own), Some(peer)) =
                        (engine.link_code(link), engine.peer_code(link))
                {
                    rows.push(Row {
                        link,
                        own,
                        peer,
                        conn: None,
                    });
                }
            }
        }
        for row in &mut rows {
            row.conn = self
                .nearby_handle_for(rt, row.link)
                .map(|handle| conn_of(handle.context().binding()));
        }
        let live_conns: HashSet<(LinkId, u64)> = rows
            .iter()
            .filter_map(|row| row.conn.map(|conn| (row.link, conn)))
            .collect();
        for (link, _, _, _) in &up_snapshot {
            live.insert(*link);
        }
        let row_links: HashSet<LinkId> = rows.iter().map(|r| r.link).collect();
        // Downs first: up links that no longer qualify, whose codes changed, or
        // whose protected connection was replaced (1).
        for &(link, own, peer, conn) in &up_snapshot {
            let still = rows
                .iter()
                .any(|r| r.link == link && r.own == own && r.peer == peer && r.conn == Some(conn));
            if !still {
                let was_key = {
                    let mut inner = runtime.inner.lock().unwrap();
                    inner.writers.remove(&(link, conn));
                    inner.proof_keys.remove(&(link, conn));
                    inner.proof_seen.retain(|(l, _), _| *l != link);
                    inner.proof_seen_at.retain(|(l, _), _| *l != link);
                    inner.pending_frames.remove(&link);
                    inner.proof_sent_for.remove(&link);
                    inner.proof_sent_at.remove(&link);
                    inner.last_verify_at.remove(&link);
                    match inner.up.remove(&link) {
                        Some(up) => {
                            inner.last_down.insert(link, (up.key, runtime.mono_ms()));
                            Some(up.key)
                        }
                        None => None,
                    }
                };
                if was_key.is_some() {
                    self.nearby_input(Input::NeighbourDown { link });
                    self.nearby_ask_on_neighbour_down(&runtime, link);
                }
            }
        }
        let _ = &row_links;
        for row in rows {
            let mut proof_key: Option<NeighbourKey> = None;
            let already_up: bool;
            let mut churn_blocked = false;
            let mut send_proof = false;
            {
                let inner = runtime.inner.lock().unwrap();
                if let Some(conn) = row.conn
                    && let Some((key, own, peer)) = inner.proof_keys.get(&(row.link, conn))
                    && *own == row.own
                    && *peer == row.peer
                {
                    proof_key = Some(*key);
                }
                already_up = inner.up.get(&row.link).is_some_and(|up| {
                    up.own_code == row.own
                        && up.peer_code == row.peer
                        && up.conn == row.conn.unwrap_or(u64::MAX)
                        && proof_key == Some(up.key)
                });
                if !already_up
                    && let Some(key) = proof_key
                    && let Some((prev, at)) = inner.last_down.get(&row.link)
                    && *prev != key
                    && runtime.mono_ms().saturating_sub(*at) < KEY_CHURN_WAIT_MS
                {
                    // A new key on a link whose last neighbour just left: wait out
                    // the minute (the proof stays stored, a later tick brings it up).
                    churn_blocked = true;
                }
                let sent_at = inner.proof_sent_at.get(&row.link).copied().unwrap_or(0);
                if inner.proof_sent_for.get(&row.link) != Some(&(row.own, row.peer))
                    || (!already_up && runtime.mono_ms().saturating_sub(sent_at) >= 5_000)
                {
                    send_proof = true;
                }
            }
            if send_proof
                && row.conn.is_some()
                && let Some(rt) = &self.discovery
                && let Some(handle) = self.nearby_handle_for(rt, row.link)
            {
                // Re-check the connection: the proof signs this handle's binding,
                // and is only stored against (link, conn of that binding) by the
                // receiver; if it changed since the row was built, skip this tick.
                if Some(conn_of(handle.context().binding())) != row.conn {
                    continue;
                }
                let identity = runtime.inner.lock().unwrap().link_identity.clone();
                if let Ok(proof) =
                    proof_sign(&identity, handle.context().binding(), row.own, row.peer)
                    && self.nearby_enqueue(&runtime, row.link, WriterItem::Proof(proof))
                {
                    let mut inner = runtime.inner.lock().unwrap();
                    inner.proof_sent_for.insert(row.link, (row.own, row.peer));
                    inner.proof_sent_at.insert(row.link, runtime.mono_ms());
                }
            }
            if already_up || proof_key.is_none() || churn_blocked {
                continue;
            }
            let key = proof_key.unwrap();
            {
                let mut inner = runtime.inner.lock().unwrap();
                inner.up.insert(
                    row.link,
                    UpNeighbour {
                        key,
                        own_code: row.own,
                        peer_code: row.peer,
                        conn: row.conn.unwrap_or(u64::MAX),
                    },
                );
            }
            let medium = match rt.link_entry(row.link).map(|e| e.kind) {
                Some(DiscoveryLinkKind::Ble) => LinkMedium::Ble,
                _ => LinkMedium::Wifi,
            };
            self.nearby_input(Input::NeighbourUp {
                link: row.link,
                neighbour: key,
                medium,
                own_code: row.own,
                peer_code: row.peer,
            });
            self.nearby_ask_on_neighbour_up(&runtime, row.link, key, medium, row.own, row.peer);
            self.nearby_replay_pending(row.link);
        }
        runtime
            .inner
            .lock()
            .unwrap()
            .prune(runtime.mono_ms(), &live, &live_conns);
    }

    pub(super) fn nearby_dispatch_frame(
        &self,
        runtime: &Arc<NearbyRuntime>,
        link: LinkId,
        frame: SpreadFrame,
    ) {
        if let SpreadFrame::Item { class, bytes, .. } = &frame {
            runtime.inner.lock().unwrap().note_heard(*class, bytes);
        }
        match &frame {
            SpreadFrame::Have {
                class: pathweft_core::spread::CLASS_ASK,
                ..
            }
            | SpreadFrame::Want {
                class: pathweft_core::spread::CLASS_ASK,
                ..
            }
            | SpreadFrame::Item {
                class: pathweft_core::spread::CLASS_ASK,
                ..
            } => {
                self.nearby_ask_on_frame(runtime, link, frame);
            }
            SpreadFrame::Gone { .. } => {
                self.nearby_input(Input::Frame {
                    link: Some(link),
                    frame: frame.clone(),
                });
                self.nearby_ask_on_frame(runtime, link, frame);
            }
            _ => {
                self.nearby_input(Input::Frame {
                    link: Some(link),
                    frame,
                });
            }
        }
    }

    fn nearby_replay_pending(&self, link: LinkId) {
        let Ok(runtime) = self.nearby_arc() else {
            return;
        };
        let frames: Vec<Vec<u8>> = runtime
            .inner
            .lock()
            .unwrap()
            .pending_frames
            .remove(&link)
            .map(|queue| queue.into_iter().collect())
            .unwrap_or_default();
        for bytes in frames {
            if let Ok(frame) = SpreadFrame::decode(&bytes) {
                self.nearby_dispatch_frame(&runtime, link, frame);
            }
        }
    }

    pub(super) fn nearby_down_all(&self) {
        let Ok(runtime) = self.nearby_arc() else {
            return;
        };
        let links: Vec<LinkId> = {
            let mut inner = runtime.inner.lock().unwrap();
            let links: Vec<LinkId> = inner.up.keys().copied().collect();
            inner.writers.clear();
            for link in &links {
                inner.pending_frames.remove(link);
            }
            inner.up.clear();
            links
        };
        for link in links {
            self.nearby_input(Input::NeighbourDown { link });
            self.nearby_ask_on_neighbour_down(&runtime, link);
        }
    }

    /// One step of the channel on the discovery tick: sync neighbours, tick the
    /// spreading machine, prune, and save when due (spawned, never awaited here).
    pub(super) async fn nearby_tick(&self) {
        let Ok(runtime) = self.nearby_arc() else {
            return;
        };
        self.nearby_sync();
        self.nearby_drain_activity(&runtime);
        self.nearby_input(Input::Tick);
        self.nearby_ask_tick(&runtime).await;
        self.nearby_drop_old_keys(&runtime);
        self.nearby_maybe_save(&runtime).await;
    }

    /// Delete the day keys whose time has passed, in memory and in the file. Only the
    /// person's own keys come here, a few a day, so strangers cannot cause these writes.
    /// (Old notes leave the file with the next regular save.)
    fn nearby_drop_old_keys(&self, runtime: &NearbyRuntime) {
        let Some(now) = runtime.clock().wall_secs else {
            return;
        };
        let mut inner = runtime.inner.lock().unwrap();
        if inner.days.drop_old(now) {
            inner.mark_dirty();
            drop(inner);
            self.nearby_save_soon();
        }
    }

    async fn nearby_maybe_save(&self, runtime: &Arc<NearbyRuntime>) {
        let due = runtime.inner.lock().unwrap().begin_save(runtime.mono_ms());
        if due {
            let runtime2 = runtime.clone();
            let identity = self.identity.clone();
            tokio::spawn(async move {
                let _ = runtime2.save_blocking(identity).await;
            });
        }
    }

    /// Handle one incoming Nearby frame (proof or `PWN1`) on a protected discovery
    /// link. Returns whether the bytes were Nearby's to take. Signature work is
    /// cached and spaced, never under the engine lock, and never triggers a sync (A5).
    pub(super) fn nearby_frame(
        &self,
        link: LinkId,
        bytes: &[u8],
        ctx: Option<&LinkContext>,
    ) -> bool {
        let is_proof = bytes.starts_with(PROOF_MAGIC);
        let is_pwn1 = bytes.starts_with(pathweft_core::spread::PWN1_MAGIC);
        if !is_proof && !is_pwn1 {
            return false;
        }
        let Ok(runtime) = self.nearby_arc() else {
            return true;
        };
        if is_proof {
            if bytes.len() != PROOF_BYTES || bytes[4] != PROOF_VERSION {
                return true;
            }
            // Proofs are per connection (1): one signed for a replaced connection
            // verifies over the new binding only if re-signed there.
            let Some(ctx) = ctx else {
                return true;
            };
            let conn = conn_of(ctx.binding());
            let digest: [u8; 32] = Sha256::digest(bytes).into();
            let mono = runtime.mono_ms();
            {
                let inner = runtime.inner.lock().unwrap();
                if inner.proof_seen.get(&(link, conn)) == Some(&digest) {
                    return true;
                }
                if inner
                    .last_verify_at
                    .get(&link)
                    .is_some_and(|at| mono.saturating_sub(*at) < PROOF_VERIFY_SPACING_MS)
                {
                    return true;
                }
            }
            let Some(rt) = &self.discovery else {
                return true;
            };
            let (own_opt, peer_opt) = {
                let engine = rt.engine.lock().unwrap();
                (engine.link_code(link), engine.peer_code(link))
            };
            let (Some(own), Some(peer)) = (own_opt, peer_opt) else {
                return true;
            };
            let sender: [u8; 16] = bytes[5..21].try_into().unwrap();
            if Code(sender) != peer {
                return true;
            }
            let Ok(public) = PublicKey::from_bytes(&bytes[21..85].try_into().unwrap()) else {
                return true;
            };
            // No identity expectation (5): the proved key is the neighbour's
            // link key, which for a contact is deliberately not its contact
            // identity. The session binding stops copied proofs instead.
            let signature: [u8; 64] = bytes[85..149].try_into().unwrap();
            let verified = proof_verify(ctx.binding(), peer, own, &public, &signature);
            let mut inner = runtime.inner.lock().unwrap();
            inner.proof_seen.insert((link, conn), digest);
            inner.proof_seen_at.insert((link, conn), mono);
            inner.last_verify_at.insert(link, mono);
            if verified {
                // Stored against our live handle for this link (1): when that
                // handle is replaced, the stored proof no longer counts and a
                // fresh one (signed over a live binding) is required. The
                // signature itself was verified over the arriving connection.
                let key_conn = self
                    .discovery
                    .as_ref()
                    .and_then(|rt| self.nearby_handle_for(rt, link))
                    .map(|handle| conn_of(handle.context().binding()))
                    .unwrap_or(conn);
                inner
                    .proof_keys
                    .insert((link, key_conn), (proof_key(&public), own, peer));
                // A newly verified proof (identical repeats are dropped by the
                // digest cache above) may follow either side's link-key rotation.
                // The receiver of a rotation clears its proofs, so prove ourselves
                // again on the next sync: otherwise one side can stay down until
                // the next rotation even though the other thinks the link is up.
                inner.proof_sent_for.remove(&link);
                inner.proof_sent_at.remove(&link);
            }
            return true;
        }
        // PWN1: size first (A6), then only ever for an up neighbour; a bound and
        // capable link may buffer a few frames until its NeighbourUp lands.
        if bytes.len() > pathweft_core::spread::MAX_FRAME_BYTES {
            return true;
        }
        // Recorded private activity (8) is handed over before this frame, so
        // an offer that raced our own send still meets the pause it caused.
        self.nearby_drain_activity(&runtime);
        let up = self
            .discovery
            .as_ref()
            .and_then(|rt| self.nearby_handle_for(rt, link))
            .is_some_and(|handle| {
                let conn = conn_of(handle.context().binding());
                runtime
                    .inner
                    .lock()
                    .unwrap()
                    .up
                    .get(&link)
                    .is_some_and(|up| up.conn == conn)
            });
        if up {
            if let Ok(frame) = SpreadFrame::decode(bytes) {
                self.nearby_dispatch_frame(&runtime, link, frame);
            }
            self.nearby_replay_pending(link);
            return true;
        }
        let bufferable = {
            let Some(rt) = &self.discovery else {
                return true;
            };
            let engine = rt.engine.lock().unwrap();
            let entry = rt.link_entry(link);
            engine.bound_links(rt.now()).contains(&link)
                && engine.nearby_capable(link)
                && nearby_eligible(
                    engine.link_kind(link).unwrap_or(LinkKind::Other),
                    entry.as_ref(),
                )
        };
        if bufferable {
            let mut inner = runtime.inner.lock().unwrap();
            let queue = inner.pending_frames.entry(link).or_default();
            if queue.len() < PENDING_PER_LINK {
                queue.push_back(bytes.to_vec());
            }
        }
        true
    }

    /// The bound link whose neighbour sent with `sender` code, if exactly one.
    /// Only a fallback inside protected TCP arrivals (the caller checks);
    /// plain arrivals never reach Nearby at all (A4). The link must sit at the
    /// very IP the frame arrived from and at a local address (4): a code
    /// claimed from elsewhere (Tailscale, internet) credits nothing.
    pub(super) fn nearby_resolve_sender(&self, sender: Code, ip: IpAddr) -> Option<LinkId> {
        let rt = self.discovery.as_ref()?;
        let engine = rt.engine.lock().unwrap();
        let mut candidates: Vec<(LinkId, Option<Code>, Option<IpAddr>)> = Vec::new();
        for link in engine.bound_links(rt.now()) {
            let addr_ip = match rt.link_entry(link).map(|e| e.target) {
                Some(DiscoveryTarget::Tcp { address, .. }) => Some(address.ip()),
                _ => None,
            };
            candidates.push((link, engine.peer_code(link), addr_ip));
        }
        drop(engine);
        resolve_sender_candidate(&candidates, sender, ip)
    }

    /// Save the sealed Nearby state at stop (blocking worker, E-45).
    pub(super) async fn nearby_save_at_stop(&self) {
        if let Some(runtime) = self.nearby.as_ref() {
            let _ = runtime.save_blocking(self.identity.clone()).await;
        }
    }

    pub(super) fn nearby_offset(&self) -> i32 {
        self.utc_offset_secs()
    }

    /// (direct links carrying Nearby, direct links not carrying it) over bound links.
    /// Takes the engine lock alone (B1: never together with the inner lock).
    fn nearby_device_counts(&self) -> (usize, usize) {
        let Some(rt) = &self.discovery else {
            return (0, 0);
        };
        if !self.protected_links {
            return (0, 0);
        }
        let engine = rt.engine.lock().unwrap();
        let mut carrying = 0;
        let mut old = 0;
        for link in engine.bound_links(rt.now()) {
            let entry = rt.link_entry(link);
            let Some(kind) = engine.link_kind(link) else {
                continue;
            };
            if !nearby_eligible(kind, entry.as_ref()) {
                continue;
            }
            if engine.nearby_capable(link) {
                carrying += 1;
            } else {
                old += 1;
            }
        }
        (carrying, old)
    }

    pub(super) fn nearby_status(&self) -> Result<Value> {
        let runtime = self.nearby_runtime()?;
        let (devices, old_devices) = self.nearby_device_counts();
        let clock = runtime.clock();
        let mut inner = runtime.inner.lock().unwrap();
        let now_secs = clock.wall_secs.unwrap_or(0);
        let asks_allowed = inner.ask.state.asks_enabled();
        let asks_waiting = clock
            .wall_secs
            .map(|now| {
                inner
                    .ask
                    .state
                    .rows(now, &[])
                    .into_iter()
                    .filter(|r| r.state == pathweft_core::nearby_ask::RowState::Waiting)
                    .count()
            })
            .unwrap_or(0);
        let current_signs = clock
            .wall_secs
            .and_then(|now| inner.days.current_public_key(now))
            .map(|k| author_signs(&k));
        if inner.day_signs_seen.is_some() && current_signs.is_none() && clock.wall_secs.is_some() {
            inner.name_day_changed = true;
        }
        let name = inner.days.suggested_name().map(str::to_owned);
        let next_send_ms = match clock
            .wall_secs
            .and_then(|now| inner.days.current_public_key(now))
        {
            Some(author) => inner.spread.own_send_wait_secs(&author, now_secs) * 1000,
            None => 0,
        };
        let snapshot = nearby_snapshot(&inner, runtime.mono_ms());
        let read_seq = inner.read_seq;
        let busy = inner.spread.is_busy();
        let day_changed = inner.name_day_changed;
        drop(inner);
        let unread = snapshot
            .iter()
            .filter(|row| row.seq > read_seq && row.state.is_none())
            .count();
        // The one written last, not the one that came last.
        let latest = snapshot
            .iter()
            .max_by_key(|row| row.place)
            .map(|row| json!({"name": row.message.name(), "text": row.message.text()}));
        Ok(json!({
            "on": self.discovery.is_some(),
            "name": name,
            "signs": current_signs,
            "name_day_changed": day_changed,
            "devices": devices,
            "old_devices": old_devices,
            "unread": unread,
            "clock_ok": clock.wall_secs.is_some(),
            "busy": busy,
            "next_send_ms": next_send_ms,
            "latest": latest,
            "asks_allowed": asks_allowed,
            "asks_waiting": asks_waiting,
        }))
    }

    pub(super) fn nearby_read(&self, after: Option<u64>, limit: Option<u64>) -> Result<Value> {
        let runtime = self.nearby_runtime()?;
        let limit = limit.unwrap_or(50).clamp(1, 200) as usize;
        let (snapshot, next_seq) = {
            let inner = runtime.inner.lock().unwrap();
            (nearby_snapshot(&inner, runtime.mono_ms()), inner.next_seq)
        };
        let messages = nearby_message_values(&snapshot);
        // The page goes by arrival number, so that `after` misses nothing; what is on it is
        // given in the order it was written.
        let mut page: Vec<(&NearbyRow, Value)> = snapshot
            .iter()
            .zip(messages)
            .filter(|(row, _)| after.is_none_or(|a| row.seq > a))
            .take(limit)
            .collect();
        // Item 6: an empty page (e.g. `after: huge`) takes the last seq that
        // exists, never the caller's `after`, so mark_read cannot be lifted
        // past the messages this phone actually gave out.
        let last_seq = page
            .last()
            .map_or_else(|| next_seq.saturating_sub(1), |(row, _)| row.seq);
        page.sort_by_key(|(row, _)| row.place);
        let page: Vec<Value> = page.into_iter().map(|(_, value)| value).collect();
        {
            let mut inner = runtime.inner.lock().unwrap();
            inner.max_seq_given = inner.max_seq_given.max(last_seq);
        }
        Ok(json!({"messages": page, "last_seq": last_seq}))
    }

    pub(super) fn nearby_mark_read(&self, seq: u64) -> Result<Value> {
        let runtime = self.nearby_runtime()?;
        let mut inner = runtime.inner.lock().unwrap();
        // Limited to the last seq given out (B7): a seq the app never read cannot
        // move the watermark past it.
        let capped = seq.min(inner.max_seq_given);
        if capped > inner.read_seq {
            inner.read_seq = capped;
            inner.mark_dirty();
        }
        Ok(json!({}))
    }

    pub(super) fn nearby_set_name(&self, name: &str) -> Result<Value> {
        let runtime = self.nearby_runtime()?;
        if nearby_name_fakes_signs(name) {
            return Err(err("nearby_bad_name"));
        }
        validate_name(name).map_err(|e| {
            if e == NearbyError::InvalidName("name is reserved") {
                err("nearby_reserved_name")
            } else {
                err("nearby_bad_name")
            }
        })?;
        let offset = self.nearby_offset();
        let clock = runtime.clock();
        let mut inner = runtime.inner.lock().unwrap();
        inner
            .days
            .set_name(name)
            .map_err(|_| err("nearby_bad_name"))?;
        inner.days.accept_rules(RULES_VERSION);
        let mut signs: Option<String> = None;
        if let Some(now) = clock.wall_secs {
            inner.sync_needed_day_keys(now);
            if let Ok((key, _)) = inner.days.ensure_key(now, |_| offset) {
                signs = Some(key.signs());
                inner.day_signs_seen = signs.clone();
            }
        }
        // Also without a trusted clock: what is saved must be what now holds, with the
        // new name, not the keys kept unread from the file.
        inner.days_authoritative = true;
        inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
        inner.mark_dirty();
        drop(inner);
        self.nearby_save_soon();
        Ok(json!({"name": name, "signs": signs}))
    }

    /// Record the host UTC offset while running (9). Stored over the
    /// start-of-process value, so later day-key work uses the new offset.
    pub(super) fn nearby_set_utc_offset(&self, offset: i32) -> Result<Value> {
        let _runtime = self.nearby_runtime()?;
        self.utc_offset.store(
            offset.clamp(-86_400, 86_400),
            std::sync::atomic::Ordering::Relaxed,
        );
        Ok(json!({}))
    }

    pub(super) fn nearby_seen_new_day(&self) -> Result<Value> {
        let runtime = self.nearby_runtime()?;
        let clock = runtime.clock();
        let mut inner = runtime.inner.lock().unwrap();
        let signs = clock
            .wall_secs
            .and_then(|now| inner.days.current_public_key(now))
            .map(|k| author_signs(&k));
        let changed = inner.name_day_changed;
        inner.name_day_changed = false;
        inner.day_signs_seen = signs;
        if changed {
            inner.mark_dirty();
            drop(inner);
            self.nearby_save_soon();
        }
        Ok(json!({}))
    }

    pub(super) fn nearby_send(&self, text: &str) -> Result<Value> {
        let runtime = self.nearby_runtime()?;
        let clock = runtime.clock();
        let Some(now) = clock.wall_secs else {
            return Err(err("nearby_clock"));
        };
        pathweft_core::nearby::validate_text(text).map_err(|_| err("nearby_bad_text"))?;
        let offset = self.nearby_offset();
        let (message, refused, outputs) = {
            let mut inner = runtime.inner.lock().unwrap();
            if inner.days.suggested_name().is_none() {
                return Err(err("nearby_no_name"));
            }
            if inner
                .days
                .suggested_name()
                .is_some_and(nearby_name_fakes_signs)
            {
                return Err(err("nearby_bad_name"));
            }
            if let Some(author) = inner.days.current_public_key(now)
                && inner.spread.own_send_wait_secs(&author, now) > 0
            {
                return Err(err("nearby_too_fast"));
            }
            inner.days.accept_rules(RULES_VERSION);
            inner.sync_needed_day_keys(now);
            let composed = inner
                .days
                .compose_message(now, |_| offset, None, text)
                .map_err(|e| match e {
                    NearbyError::NameRequired => err("nearby_no_name"),
                    NearbyError::InvalidText(_) => err("nearby_bad_text"),
                    NearbyError::InvalidName(_) => err("nearby_bad_name"),
                    NearbyError::TimestampOutOfRange => err("nearby_clock"),
                    _ => err("nearby_unknown"),
                })?;
            let (message, rotated) = composed;
            if rotated {
                inner.name_day_changed = true;
            }
            inner.days_authoritative = true;
            inner.day_signs_seen = Some(author_signs(&message.author()));
            inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
            let outputs = inner.spread.handle(
                clock,
                Input::LocalMessage {
                    message: message.clone(),
                },
            );
            let refused = outputs.iter().find_map(|o| match o {
                Output::Refused { reason, .. } => Some(*reason),
                _ => None,
            });
            if refused.is_none() {
                inner.mark_dirty();
            }
            (message, refused, outputs)
        };
        if let Some(reason) = refused {
            return Err(err(match reason {
                Refusal::TooFast => "nearby_too_fast",
                Refusal::TooOld => "nearby_clock",
                Refusal::Repeat => "nearby_unknown",
                Refusal::TooManyHeld => "nearby_too_fast",
            }));
        }
        self.nearby_process(outputs);
        let seq = {
            let inner = runtime.inner.lock().unwrap();
            inner.seq_by_id.get(&message.id()).copied()
        };
        match seq {
            Some(seq) => {
                let mut inner = runtime.inner.lock().unwrap();
                inner.max_seq_given = inner.max_seq_given.max(seq);
                drop(inner);
                // Only now: the note has its number, so the write holds it, with the day key.
                self.nearby_save_soon();
                Ok(json!({"id": message.id().to_string(), "seq": seq}))
            }
            None => Err(err("nearby_unknown")),
        }
    }

    /// Write what the person just did, without making their request wait.
    fn nearby_save_soon(&self) {
        let Ok(runtime) = self.nearby_arc() else {
            return;
        };
        let identity = self.identity.clone();
        tokio::spawn(async move {
            let _ = runtime.save_own(identity).await;
        });
    }

    /// Block or unblock, answering only once it is on disk. If the write fails it
    /// still holds in memory, the tick tries again, and the answer says so.
    pub(super) async fn nearby_block_saved(&self, author: &str, block: bool) -> Result<Value> {
        let runtime = self.nearby_arc()?;
        let key: PublicKey = author.parse().map_err(|_| err("nearby_unknown"))?;
        let revision_bump = self.nearby_block_apply(&runtime, key, block)?;
        runtime
            .save_own_now(self.identity.clone())
            .await
            .map_err(|_| err("nearby_not_saved"))?;
        if let Some(rev) = revision_bump {
            self.emit("nearby_asks_changed", json!({"revision": rev}));
        }
        Ok(json!({}))
    }

    pub(super) fn nearby_blocked(&self) -> Result<Value> {
        let runtime = self.nearby_runtime()?;
        let inner = runtime.inner.lock().unwrap();
        let authors: Vec<Value> = inner
            .blocked
            .values()
            .map(|b| json!({"author": b.author, "name": b.name, "signs": b.signs}))
            .collect();
        Ok(json!({"authors": authors}))
    }

    pub(super) fn nearby_report_text(&self, id: &str) -> Result<Value> {
        let runtime = self.nearby_runtime()?;
        let bytes = hex::decode(id).map_err(|_| err("nearby_unknown"))?;
        let raw: [u8; 16] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| err("nearby_unknown"))?;
        let inner = runtime.inner.lock().unwrap();
        let message = inner
            .spread
            .get(&MessageId(raw))
            .ok_or_else(|| err("nearby_unknown"))?;
        Ok(json!({
            "name": message.name(),
            "signs": message.author_signs(),
            "text": message.text(),
            "written_at_ms": inner.spread.shown_wall_secs(&message.id()).map(|s| s * 1000),
        }))
    }
}

/// Item 7 (third review): a name ending in a character that is not a letter
/// or digit, followed by four upper-case signs-alphabet characters (for
/// example "Kite K7QD"), can fake somebody's signs. The node refuses such
/// names when setting or sending, and never shows received messages carrying
/// one (they still spread through the core like any other message). Ordinary
/// names such as "Mary Jane" do not match: the last four are not all
/// upper-case signs characters.
pub(super) fn nearby_name_fakes_signs(name: &str) -> bool {
    let mut tail = name.chars().rev();
    let last_four: Vec<char> = tail.by_ref().take(4).collect();
    last_four.len() == 4
        && last_four
            .iter()
            .all(|c| c.is_ascii() && pathweft_core::nearby::SIGNS_ALPHABET.contains(&(*c as u8)))
        && tail.next().is_some_and(|c| !c.is_alphanumeric())
}

/// One readable message, copied out under the inner lock (8) so the long
/// reply building (JSON, same-name scans) happens after the lock is dropped
/// and a private send never waits on it.
struct NearbyRow {
    seq: u64,
    /// Its place among all held messages in the order they were written.
    place: usize,
    message: NearbyMessage,
    written_at_ms: Option<u64>,
    age_ms: u64,
    state: Option<&'static str>,
}

/// The readable messages (blocked authors left out) by this phone's `seq`, the order they came
/// in: paging and `same_name_before_ms` go by it, since nobody else can change it.
fn nearby_snapshot(inner: &NearbyInner, mono_ms: u64) -> Vec<NearbyRow> {
    let exported = inner.spread.export(mono_ms);
    let mut by_id: HashMap<MessageId, &ExportedMessage> = HashMap::new();
    for rec in &exported {
        if let Some(id) = pathweft_core::nearby::message_id_from_wire(&rec.wire) {
            by_id.insert(id, rec);
        }
    }
    let mut rows: Vec<(u64, usize, &NearbyMessage)> = inner
        .spread
        .visible_messages()
        .into_iter()
        .enumerate()
        .filter_map(|(place, m)| inner.seq_by_id.get(&m.id()).map(|seq| (*seq, place, m)))
        .filter(|(_, _, m)| !inner.blocked.contains_key(&m.author().to_string()))
        .filter(|(_, _, m)| !nearby_name_fakes_signs(m.name()))
        .collect();
    rows.sort_by_key(|(seq, _, _)| *seq);
    rows.into_iter()
        .map(|(seq, place, message)| {
            let id = message.id();
            let rec = by_id.get(&id);
            let own = rec.is_some_and(|r| r.own);
            NearbyRow {
                seq,
                place,
                message: message.clone(),
                written_at_ms: rec.and_then(|r| r.shown_wall_secs).map(|s| s * 1000),
                age_ms: rec.map_or(0, |r| u64::from(r.age_secs) * 1000),
                state: if own {
                    match inner.spread.is_own_passed_on(&id) {
                        Some(true) => Some("passed_on"),
                        _ => Some("waiting"),
                    }
                } else {
                    None
                },
            }
        })
        .collect()
}

/// The rows in the contract's shape and in their order. `age_ms` is the travelled age;
/// `written_at_ms` is the shown time (arrival minus travelled age) when a trusted clock gave
/// one. `same_name_before_ms` is when that name was last used by a different author key in a
/// message that came before this one (B7).
fn nearby_message_values(rows: &[NearbyRow]) -> Vec<Value> {
    // (name, author) of every earlier row, in seq order.
    let earlier: Vec<(String, String, Option<u64>)> = rows
        .iter()
        .map(|row| {
            (
                row.message.name().to_lowercase(),
                row.message.author().to_string(),
                row.written_at_ms,
            )
        })
        .collect();
    let mut out = Vec::with_capacity(rows.len());
    for (idx, row) in rows.iter().enumerate() {
        let message = &row.message;
        let id = message.id();
        let name_key = message.name().to_lowercase();
        let author_hex = message.author().to_string();
        let same_name_before_ms = earlier[..idx]
            .iter()
            .rev()
            .find(|(name, author, _)| *name == name_key && *author != author_hex)
            .and_then(|(_, _, ms)| *ms);
        out.push(json!({
            "id": id.to_string(),
            "seq": row.seq,
            "author": author_hex,
            "name": message.name(),
            "signs": message.author_signs(),
            "text": message.text(),
            "written_at_ms": row.written_at_ms,
            "age_ms": row.age_ms,
            "own": row.state.is_some(),
            "state": row.state,
            "same_name_before_ms": same_name_before_ms,
        }));
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::discovery::Code;

    /// A test's folder, removed on drop, also when the test panics.
    struct TestDir(std::path::PathBuf);

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_dir(tag: &str) -> TestDir {
        let dir = std::env::temp_dir().join(format!("pw-nearby-unit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        storage::private_directory(&dir).unwrap();
        TestDir(dir)
    }

    fn test_config(dir: &Path) -> Config {
        Config {
            name: "unit".into(),
            identity: dir.join("identity.json"),
            control_socket: dir.join("control.sock"),
            listen: "127.0.0.1:0".parse().unwrap(),
            relay: true,
            contacts: Vec::new(),
            routes: Vec::new(),
            links: Vec::new(),
            discovery: true,
            powered: true,
            mailbox: None,
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),
            protected_links: true,
            public_relay: false,
            adapter_socket: None,
            nearby: true,
        }
    }

    fn test_runtime(tag: &str) -> (Arc<NearbyRuntime>, Identity, TestDir) {
        let dir = test_dir(tag);
        let identity = Identity::generate().unwrap();
        let runtime = Arc::new(NearbyRuntime::open(&test_config(&dir.0), &identity).unwrap());
        (runtime, identity, dir)
    }

    /// 03:00 (UTC) on some day, an hour before the day keys change.
    const THREE_AM: u64 = 1_766_620_800 + 3 * 3600;
    const HOUR: u64 = 3600;

    /// A state saved at 05:00: a note and its key from 03:00, and a note and its key from
    /// 05:00, with a name, a block and a read position.
    fn saved_at_five(dir: &Path, identity: &Identity) -> (PlainState, PublicKey, PublicKey) {
        let mut days = DayIdentityManager::new();
        days.accept_rules(RULES_VERSION);
        let (old, _) = days
            .compose_message(THREE_AM, |_| 0, Some("Kite"), "old note")
            .unwrap();
        let (new, _) = days
            .compose_message(THREE_AM + 2 * HOUR, |_| 0, None, "new note")
            .unwrap();
        let note = |message: &NearbyMessage, age_secs, seq| PlainMessage {
            wire_hex: hex::encode(message.wire_bytes()),
            hops: 0,
            age_secs,
            own: true,
            passed_on: false,
            shown_wall_secs: None,
            seq,
        };
        let author = Identity::generate().unwrap().public_key().to_string();
        let plain = PlainState {
            version: 1,
            saved_at_ms: Some((THREE_AM + 2 * HOUR) * 1000),
            next_seq: 3,
            read_seq: 1,
            day_keys_hex: hex::encode(&*days.export()),
            name_day_changed: false,
            messages: vec![note(&old, 7200, 1), note(&new, 0, 2)],
            seen: vec![hex::encode(old.id().0), hex::encode(new.id().0)],
            blocked: vec![BlockedAuthor {
                author,
                name: Some("Moss".into()),
                signs: None,
                order: 0,
                quiet_secs: 0,
            }],
            ask_state: Vec::new(),
            ask_revision: 0,
            ask_peer_day_ends: Vec::new(),
            ask_carried: Vec::new(),
        };
        let sealed = identity
            .seal_at_rest(STATE_LABEL, &serde_json::to_vec(&plain).unwrap())
            .unwrap();
        let file = StateFile {
            version: NEARBY_FILE_VERSION,
            owner: identity.id(),
            sealed,
        };
        let path = storage::state_path(&test_config(dir).control_socket, ".nearby.json").unwrap();
        let bytes = serde_json::to_vec(&file).unwrap();
        storage::write_private_state(&path, identity.id(), &bytes, NEARBY_STATE_LIMIT).unwrap();
        (plain, old.author(), new.author())
    }

    fn read_back(runtime: &NearbyRuntime, identity: &Identity) -> PlainState {
        NearbyRuntime::load_plain(&runtime.path, identity.id(), identity)
            .unwrap()
            .unwrap()
    }

    /// The keys in the file, read at a time when none of them is too old.
    fn keys_in(plain: &PlainState) -> DayIdentityManager {
        let bytes = hex::decode(&plain.day_keys_hex).unwrap();
        DayIdentityManager::restore(&bytes, Some(THREE_AM + 2 * HOUR), &[]).unwrap()
    }

    /// The old key and note are gone from the file and all the rest is as it was.
    fn assert_only_the_old_is_gone(was: &PlainState, now: &PlainState, old: &PublicKey) {
        let keys = keys_in(now);
        assert!(!keys.is_own_author(old), "the old day key is in the file");
        assert_eq!(keys.retained_identities().len(), 1);
        assert_eq!(
            keys.current_public_key(THREE_AM + 2 * HOUR),
            keys_in(was).current_public_key(THREE_AM + 2 * HOUR)
        );
        assert_eq!(keys.suggested_name(), Some("Kite"));
        assert_eq!(now.messages.len(), 1);
        assert_eq!(now.messages[0].wire_hex, was.messages[1].wire_hex);
        assert_eq!(now.messages[0].seq, 2);
        assert_eq!((now.next_seq, now.read_seq), (3, 1));
        assert_eq!(now.blocked.len(), 1);
        assert_eq!(now.blocked[0].author, was.blocked[0].author);
        assert_eq!(now.blocked[0].name, was.blocked[0].name);
    }

    /// What is too old at a start leaves the file with the first tick, though nothing
    /// else changes and the process never stops in order.
    #[tokio::test]
    async fn old_day_keys_and_notes_leave_the_file_at_the_next_start() {
        let dir = test_dir("oldgone");
        let identity = Arc::new(Identity::generate().unwrap());
        let (was, old, _) = saved_at_five(&dir.0, &identity);
        // 09:30: the first key and note ended at 09:00, the second pair ends at 11:00.
        let now = (THREE_AM + 6 * HOUR + 1800) * 1000;
        let config = test_config(&dir.0);
        let runtime = NearbyRuntime::open_at(&config, &identity, Some(now)).unwrap();
        assert!(runtime.inner.lock().unwrap().begin_save(runtime.mono_ms()));
        runtime.save_blocking(identity.clone()).await.unwrap();
        assert_only_the_old_is_gone(&was, &read_back(&runtime, &identity), &old);
        assert!(!runtime.inner.lock().unwrap().dirty);
    }

    /// Only a start that drops something writes; a key or a note alone is enough.
    #[test]
    fn a_start_that_drops_nothing_writes_nothing() {
        let dir = test_dir("nothingold");
        let identity = Identity::generate().unwrap();
        let (was, _, _) = saved_at_five(&dir.0, &identity);
        let config = test_config(&dir.0);
        let at = |secs: u64| {
            let runtime = NearbyRuntime::open_at(&config, &identity, Some(secs * 1000)).unwrap();
            let inner = runtime.inner.lock().unwrap();
            inner.save_due(0)
        };
        assert!(!at(THREE_AM + 2 * HOUR + 60));
        assert!(!at(THREE_AM + 6 * HOUR - 1));
        assert!(at(THREE_AM + 6 * HOUR));
        // Only a key too old, then only a note too old.
        let runtime = NearbyRuntime::open(&config, &identity).unwrap();
        let rewrite = |plain: &PlainState| {
            let json = serde_json::to_vec(plain).unwrap();
            let file = StateFile {
                version: NEARBY_FILE_VERSION,
                owner: identity.id(),
                sealed: identity.seal_at_rest(STATE_LABEL, &json).unwrap(),
            };
            let bytes = serde_json::to_vec(&file).unwrap();
            storage::write_private_state(&runtime.path, identity.id(), &bytes, NEARBY_STATE_LIMIT)
                .unwrap();
        };
        let mut only_key = was.clone();
        only_key.messages.remove(0);
        rewrite(&only_key);
        assert!(at(THREE_AM + 6 * HOUR));
        let mut only_note = was.clone();
        only_note.day_keys_hex = String::new();
        rewrite(&only_note);
        assert!(at(THREE_AM + 6 * HOUR));
    }

    /// Without a trusted clock no age is known: nothing is deleted and nothing written.
    #[test]
    fn a_start_without_a_trusted_clock_leaves_the_file_alone() {
        let dir = test_dir("wrongclock");
        let identity = Identity::generate().unwrap();
        saved_at_five(&dir.0, &identity);
        let config = test_config(&dir.0);
        for wall_ms in [None, Some(86_400_000)] {
            let runtime = NearbyRuntime::open_at(&config, &identity, wall_ms).unwrap();
            let before = std::fs::read(&runtime.path).unwrap();
            assert!(!runtime.inner.lock().unwrap().save_due(runtime.mono_ms()));
            assert_eq!(std::fs::read(&runtime.path).unwrap(), before);
            let plain = read_back(&runtime, &identity);
            assert_eq!(keys_in(&plain).retained_identities().len(), 2);
            assert_eq!(plain.messages.len(), 2);
        }
    }

    /// The save after a start fails: Nearby runs on, and it is tried again, but not on
    /// every tick.
    #[tokio::test]
    async fn a_failed_save_after_a_start_is_tried_again() {
        let dir = test_dir("oldretry");
        let identity = Arc::new(Identity::generate().unwrap());
        let (was, old, _) = saved_at_five(&dir.0, &identity);
        let now = (THREE_AM + 6 * HOUR + 1800) * 1000;
        let config = test_config(&dir.0);
        let runtime = NearbyRuntime::open_at(&config, &identity, Some(now)).unwrap();
        *runtime.before_write.lock().unwrap() = Some(Box::new(|| panic!("the write fails")));
        assert!(runtime.inner.lock().unwrap().begin_save(runtime.mono_ms()));
        assert!(runtime.save_blocking(identity.clone()).await.is_err());
        assert_eq!(read_back(&runtime, &identity).messages.len(), 2);
        let failed_at = runtime.inner.lock().unwrap().last_fail_ms;
        assert!(!runtime.inner.lock().unwrap().begin_save(failed_at + 9_999));
        assert!(runtime.inner.lock().unwrap().begin_save(failed_at + 10_000));
        runtime.save_blocking(identity.clone()).await.unwrap();
        assert_only_the_old_is_gone(&was, &read_back(&runtime, &identity), &old);
    }

    #[test]
    fn test_folder_is_removed_when_a_test_panics() {
        let mut path = std::path::PathBuf::new();
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (_runtime, _, dir) = test_runtime("panic");
            path = dir.0.clone();
            panic!("the test fails");
        }));
        assert!(stopped.is_err());
        assert!(!path.as_os_str().is_empty());
        assert!(!path.exists(), "the folder was left behind");
    }

    /// A1: the proof carries the fresh link key, never the node identity.
    #[test]
    fn proof_carries_the_link_key_not_the_node_identity() {
        let (runtime, identity, _dir) = test_runtime("linkkey");
        let inner = runtime.inner.lock().unwrap();
        let binding = LinkBinding::for_test(41);
        let frame =
            proof_sign(&inner.link_identity, &binding, Code([1; 16]), Code([2; 16])).unwrap();
        assert!(
            !frame
                .windows(64)
                .any(|w| w == identity.public_key().to_bytes().as_slice())
        );
        assert!(
            frame
                .windows(64)
                .any(|w| { w == inner.link_identity.public_key().to_bytes().as_slice() })
        );
        assert_ne!(
            inner.link_identity.public_key(),
            identity.public_key(),
            "link key must be independent of the node identity"
        );
        drop(inner);
    }

    /// A3: a proof signed for one session's binding does not verify on another
    /// session (the man-in-the-middle relay case), and does verify on its own.
    #[test]
    fn proof_relayed_from_another_session_fails_verification() {
        let (runtime, _, _dir) = test_runtime("relay");
        let inner = runtime.inner.lock().unwrap();
        let binding_tm = LinkBinding::for_test(7);
        let binding_mv = LinkBinding::for_test(9);
        let sender = Code([3; 16]);
        let receiver = Code([4; 16]);
        let frame = proof_sign(&inner.link_identity, &binding_mv, sender, receiver).unwrap();
        let public = PublicKey::from_bytes(&frame[21..85].try_into().unwrap()).unwrap();
        let signature: [u8; 64] = frame[85..149].try_into().unwrap();
        assert!(proof_verify(
            &binding_mv,
            sender,
            receiver,
            &public,
            &signature
        ));
        assert!(
            !proof_verify(&binding_tm, sender, receiver, &public, &signature),
            "a proof relayed across sessions verified"
        );
        drop(inner);
    }

    /// A6: per-link leftovers are pruned on churn; young entries survive a flap.
    #[test]
    fn prune_drops_stale_link_state_but_keeps_young_entries() {
        let (runtime, _, _dir) = test_runtime("prune");
        let mut inner = runtime.inner.lock().unwrap();
        let live = LinkId(1);
        let dead = LinkId(2);
        inner.proof_keys.insert(
            (dead, 7),
            (NeighbourKey([5; 16]), Code([1; 16]), Code([2; 16])),
        );
        inner.proof_seen_at.insert((dead, 7), 0);
        inner.proof_seen.insert((dead, 7), [9; 32]);
        inner
            .pending_frames
            .insert(dead, VecDeque::from([vec![1, 2, 3]]));
        inner.last_down.insert(dead, (NeighbourKey([6; 16]), 0));
        inner
            .last_down
            .insert(live, (NeighbourKey([7; 16]), 1_000_000));
        inner.prune(
            1_000_000,
            &HashSet::from([live]),
            &HashSet::from([(live, 7)]),
        );
        assert!(!inner.proof_keys.contains_key(&(dead, 7)));
        assert!(!inner.proof_seen.contains_key(&(dead, 7)));
        assert!(!inner.pending_frames.contains_key(&dead));
        assert!(
            !inner.last_down.contains_key(&dead),
            "expired churn record kept"
        );
        assert!(
            inner.last_down.contains_key(&live),
            "live link state pruned"
        );
        drop(inner);
    }

    /// Item 2: the regular save runs. `begin_save` only sets `saving` when a
    /// save is actually due; a not-due tick leaves it false so a later tick
    /// can save, and a failed save is retried after its backoff.
    #[test]
    fn save_due_only_when_due_and_retries_after_failure() {
        let (runtime, _, _dir) = test_runtime("save");
        let mut inner = runtime.inner.lock().unwrap();
        let mono = 10_000_000u64;
        // Not dirty: never due, and `saving` stays false.
        assert!(!inner.begin_save(mono));
        assert!(!inner.saving);
        // Dirty but saved recently: not due, and still not wedged.
        inner.dirty = true;
        inner.last_save_ms = mono;
        assert!(!inner.begin_save(mono + 1000));
        assert!(!inner.saving, "not-due tick wedged `saving`");
        // Due now: the same state must be able to start a save.
        inner.last_save_ms = mono - SAVE_INTERVAL_MS;
        assert!(inner.begin_save(mono));
        assert!(inner.saving);
        // While saving: no second save.
        assert!(!inner.begin_save(mono + SAVE_INTERVAL_MS));
        // Failed save: backoff before the retry, then due again.
        inner.saving = false;
        inner.fail_count = 1;
        inner.last_fail_ms = mono;
        inner.last_save_ms = mono;
        assert!(!inner.begin_save(mono + 1000));
        assert!(!inner.saving);
        assert!(!inner.begin_save(mono + 5_000));
        assert!(inner.begin_save(mono + 10_000));
        drop(inner);
    }

    /// A4: Tailscale and CGNAT ranges are not local addresses.
    #[test]
    fn tailscale_and_cgnat_addresses_are_not_local() {
        assert!(!local_address(
            "100.64.1.2:47000".parse::<SocketAddr>().unwrap().ip()
        ));
        assert!(!local_address(
            "[fd7a:115c:a1e0::1]:47000"
                .parse::<SocketAddr>()
                .unwrap()
                .ip()
        ));
        assert!(!local_address(
            "100.63.1.2:47000".parse::<SocketAddr>().unwrap().ip()
        ));
        assert!(local_address(
            "192.168.1.2:47000".parse::<SocketAddr>().unwrap().ip()
        ));
        assert!(local_address(
            "[fd00::1]:47000".parse::<SocketAddr>().unwrap().ip()
        ));
    }

    /// Item 4: sender-code resolution needs the same IP and a local address.
    #[test]
    fn sender_resolution_needs_same_ip_and_local_address() {
        let sender = Code([9; 16]);
        let other = Code([8; 16]);
        let cand = |id: u32, peer: Code, ip: &str| {
            (
                LinkId(id),
                Some(peer),
                Some(ip.parse::<SocketAddr>().unwrap().ip()),
            )
        };
        let candidates = vec![
            cand(1, sender, "192.168.1.2:47000"),
            cand(2, sender, "100.64.1.2:47000"),
            cand(3, sender, "10.0.0.5:47000"),
            cand(4, other, "192.168.1.9:47000"),
        ];
        assert_eq!(
            resolve_sender_candidate(&candidates, sender, "192.168.1.2".parse().unwrap()),
            Some(LinkId(1))
        );
        // The Tailscale/CGNAT candidate never resolves, even at its own IP.
        assert_eq!(
            resolve_sender_candidate(&candidates, sender, "100.64.1.2".parse().unwrap()),
            None
        );
        // A different IP than the frame's never resolves here either.
        assert_eq!(
            resolve_sender_candidate(&candidates, Code([7; 16]), "192.168.1.2".parse().unwrap()),
            None
        );
        // Two matching links at one IP stay ambiguous.
        let ambiguous = vec![
            cand(1, sender, "192.168.1.2:47000"),
            cand(5, sender, "192.168.1.2:47001"),
        ];
        assert_eq!(
            resolve_sender_candidate(&ambiguous, sender, "192.168.1.2".parse().unwrap()),
            None
        );
    }
    /// A save still writing when the stop-save starts must not end up as the file.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_slow_save_does_not_replace_a_newer_one() {
        let (runtime, identity, _dir) = test_runtime("order");
        let identity = Arc::new(identity);
        let change = |read_seq| {
            let mut inner = runtime.inner.lock().unwrap();
            inner.read_seq = read_seq;
            inner.mark_dirty();
        };
        let save = || {
            let (runtime, identity) = (runtime.clone(), identity.clone());
            tokio::spawn(async move { runtime.save_blocking(identity).await })
        };
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        *runtime.before_write.lock().unwrap() = Some(Box::new(move || {
            entered_tx.send(()).unwrap();
            let _ = release_rx.recv();
        }));
        change(1);
        let older = save();
        entered_rx.recv().unwrap();
        change(2);
        let newer = save();
        // Time for the newer save to write first, if nothing makes it wait.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        release_tx.send(()).unwrap();
        older.await.unwrap().unwrap();
        newer.await.unwrap().unwrap();
        let saved = NearbyRuntime::load_plain(&runtime.path, identity.id(), &identity)
            .unwrap()
            .unwrap();
        assert_eq!(saved.read_seq, 2, "the older save replaced the newer one");
    }

    /// A save whose blocking task stops leaves `saving` clear, so it is tried again.
    #[tokio::test]
    async fn a_stopped_save_task_is_a_failed_save() {
        let (runtime, identity, _dir) = test_runtime("stopped");
        *runtime.before_write.lock().unwrap() = Some(Box::new(|| panic!("save task stops")));
        runtime.inner.lock().unwrap().saving = true;
        assert!(runtime.save_blocking(Arc::new(identity)).await.is_err());
        let inner = runtime.inner.lock().unwrap();
        assert!(!inner.saving, "`saving` stayed set");
        assert_eq!(inner.fail_count, 1);
        drop(inner);
    }

    #[test]
    fn link_key_is_due_at_4am_or_after_a_day_of_running() {
        let day = LINK_KEY_UPTIME_ROTATE_MS;
        // With a trusted clock only the 04:00 time counts, not the running time.
        assert!(!link_key_change_due(Some(999), 1_000, 10 * day, 0));
        assert!(link_key_change_due(Some(1_000), 1_000, 0, 0));
        // Without one only the time since the last change counts.
        assert!(!link_key_change_due(None, 0, day - 1, 0));
        assert!(link_key_change_due(None, 0, day, 0));
        assert!(!link_key_change_due(None, 0, day + 4, 5));
        assert!(link_key_change_due(None, 0, day + 5, 5));
    }

    #[test]
    fn a_link_key_change_drops_neighbours_proofs_and_writers() {
        let (runtime, _, _dir) = test_runtime("rotate");
        let mut inner = runtime.inner.lock().unwrap();
        let link = LinkId(1);
        let old_key = inner.link_identity.public_key();
        let neighbour = NeighbourKey([5; 16]);
        inner.up.insert(
            link,
            UpNeighbour {
                key: neighbour,
                own_code: Code([1; 16]),
                peer_code: Code([2; 16]),
                conn: 7,
            },
        );
        inner
            .proof_keys
            .insert((link, 7), (neighbour, Code([1; 16]), Code([2; 16])));
        inner
            .proof_sent_for
            .insert(link, (Code([1; 16]), Code([2; 16])));
        let (writer, _queued) = tokio::sync::mpsc::channel(1);
        inner.writers.insert((link, 7), writer);
        let was_up = State::rotate_link_locked(&mut inner, 5, None, 0);
        assert_eq!(was_up, [link]);
        assert_ne!(inner.link_identity.public_key(), old_key);
        assert_eq!(inner.link_rotated_at_ms, 5);
        assert!(inner.up.is_empty());
        assert!(inner.proof_keys.is_empty());
        assert!(inner.proof_sent_for.is_empty());
        assert!(inner.writers.is_empty());
    }

    /// Item 10: discarding saved state removes the sealed file.
    #[test]
    fn discard_saved_removes_the_state_file() {
        let (runtime, _, _dir) = test_runtime("discard");
        let path = runtime.path.clone();
        std::fs::write(&path, b"sealed").unwrap();
        let _ = NearbyRuntime::discard_saved_at(&path, &Identity::generate().unwrap(), None);
        assert!(!path.exists());
    }
    /// Signs-name rule (item 7 + screens review): any non-letter/non-digit
    /// separator works on characters; ordinary names stay allowed.
    #[test]
    fn signs_suffix_names_are_refused_ordinary_names_allowed() {
        for name in ["Kite K7QD", "Kite-K7QD", "Kite.K7QD", "Kite_K7QD"] {
            assert!(nearby_name_fakes_signs(name), "{name} must be refused");
        }
        for name in [
            "Mary Jane",
            "Big Bear",
            "Kite1K7QD",
            "Kite k7qd",
            "K7QD",
            "Kite",
        ] {
            assert!(!nearby_name_fakes_signs(name), "{name} must be allowed");
        }
    }
}
