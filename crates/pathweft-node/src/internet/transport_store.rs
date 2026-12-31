//! One atomic authorization snapshot per identity. A per-directory disk queue
//! survives cancelled futures. No registry mutex is held during I/O or crypto.
use super::{
    descriptors::Contact,
    invites::{CancelledInvite, Exchange, FinishingInternet, Invitation},
};
use anyhow::{Result, anyhow, ensure};
use pathweft_core::{
    Identity, PublicKey,
    internet::keys::{Purpose, Secret, TransportMasterSecret},
    random_secret,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

pub type Key = [u8; 32];
pub type Random = fn() -> Secret;
/// The transport store has never been enrolled: it holds no internet state at all.
/// Matched by type so callers never confuse a missing enrollment with a broken store.
#[derive(Debug)]
pub(crate) struct NotEnrolled;
impl std::fmt::Display for NotEnrolled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("internet state unavailable; enrollment required")
    }
}
impl std::error::Error for NotEnrolled {}
#[derive(Serialize)]
pub(super) struct Sensitive(#[serde(serialize_with = "serialize_bytes")] pub Zeroizing<Vec<u8>>);
fn serialize_bytes<S: serde::Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_bytes(b)
}
impl<'de> Deserialize<'de> for Sensitive {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Bytes;
        impl<'de> serde::de::Visitor<'de> for Bytes {
            type Value = Sensitive;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("bounded private bytes")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Sensitive, A::Error> {
                let mut bytes = Zeroizing::new(Vec::with_capacity(4096));
                while let Some(byte) = seq.next_element()? {
                    if bytes.len() == 4096 {
                        return Err(serde::de::Error::custom("private record too large"));
                    }
                    bytes.push(byte);
                }
                Ok(Sensitive(bytes))
            }
        }
        deserializer.deserialize_seq(Bytes)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct State {
    #[serde(skip)]
    pub node: Weak<crate::node::State>,
    pub owner: PublicKey,
    master: Sensitive,
    pub contacts: BTreeMap<PublicKey, Contact>,
    pub invites: Vec<Invitation>,
    pub exchanges: Vec<Exchange>,
    /// E-121 far-apart: Maya's FinishingInternet rows (never expire automatically).
    #[serde(default)]
    pub finishing_internet: Vec<FinishingInternet>,
    /// E-121: cancelled pending/ready invites, kept until the invite expires.
    #[serde(default)]
    pub cancelled_invites: Vec<CancelledInvite>,
    pub generations: BTreeMap<String, u64>,
    /// Highest generation in compacted contexts. Never reuse a key even
    /// when a revoked contact or an old invite id comes back.
    #[serde(default)]
    generation_floor: u64,
    /// Enrollment time. Generations start here so a re-enrolled device
    /// always advances past the rollback floor its old peers keep.
    #[serde(default)]
    pub epoch: u64,
}
impl State {
    pub fn derive(&self, purpose: Purpose, generation: u64) -> Result<(Secret, Key)> {
        Ok(
            TransportMasterSecret::restore(self.master.0.as_slice().try_into()?).derive(
                self.owner.node_id(),
                purpose,
                generation,
            )?,
        )
    }
    pub fn next(&mut self, context: String) -> Result<u64> {
        // Compact in batches so the cost is amortised over new contexts.
        if self.generations.len() >= 256 {
            self.generation_floor = self
                .generation_floor
                .max(self.generations.values().copied().max().unwrap_or_default());
            self.generations.clear();
        }
        let epoch = self.epoch;
        let g = self
            .generations
            .entry(context)
            .or_insert(self.generation_floor);
        *g = g
            .checked_add(1)
            .ok_or(anyhow!("generation exhausted"))?
            .max(epoch);
        Ok(*g)
    }
}
/// One offer remembered while this store was not enrolled yet. Kept in
/// `pending-offers.json` inside the store directory (at most one per
/// contact, 32 in total, seven days) so receiving an offer never has to
/// fail the secure session just because enrollment has not happened yet;
/// the first `offer_activate_pending` after `enroll()` drains it.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PendingFileEntry {
    pub pin: PublicKey,
    pub record: String,
    pub answer: bool,
    pub expires: u64,
    pub generation: u64,
    pub sequence: u64,
}
struct Queue {
    node: Mutex<Weak<crate::node::State>>,
    disk: Arc<Semaphore>,
    version: AtomicU64,
}
static QUEUES: LazyLock<Mutex<BTreeMap<PathBuf, Weak<Queue>>>> = LazyLock::new(Default::default);
#[derive(Clone)]
pub struct TransportStore {
    pub(super) dir: PathBuf,
    queue: Arc<Queue>,
    pub(super) id: Arc<Identity>,
    pub(super) random: Random,
    pub(super) pair_ledger: PathBuf,
    pub(super) internet_groups: bool,
    pub(super) offer_policy: Arc<Mutex<super::offers::OfferPolicy>>,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) group_delay: Option<u64>,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) descriptor_mode: Arc<std::sync::atomic::AtomicU8>,
}
impl TransportStore {
    /// Root must be private and dedicated to internet state (including journal).
    pub fn new(root: &Path, id: Arc<Identity>) -> Self {
        Self::with_random(root, id, random_secret)
    }
    pub fn with_random(root: &Path, id: Arc<Identity>, random: Random) -> Self {
        let dir = root.join(hex::encode(id.id().as_bytes()));
        let mut queues = QUEUES.lock().unwrap_or_else(|e| e.into_inner());
        queues.retain(|_, v| v.strong_count() > 0);
        let queue = queues.get(&dir).and_then(Weak::upgrade).unwrap_or_else(|| {
            let q = Arc::new(Queue {
                node: Mutex::default(),
                disk: Arc::new(Semaphore::new(1)),
                version: AtomicU64::new(0),
            });
            queues.insert(dir.clone(), Arc::downgrade(&q));
            q
        });
        Self {
            dir,
            queue,
            id,
            random,
            pair_ledger: root.join("pair-invites.json"),
            internet_groups: true,
            offer_policy: Arc::new(Mutex::new(Default::default())),
            #[cfg(any(test, feature = "test-support"))]
            group_delay: None,
            #[cfg(any(test, feature = "test-support"))]
            descriptor_mode: Arc::new(std::sync::atomic::AtomicU8::new(1)),
        }
    }
    /// E-121: point internet invite consumption at the node's shared `<state>/pair-invites.json`
    /// ledger (same path the node's local PWP1 pairing uses).
    pub fn with_pair_ledger(mut self, path: PathBuf) -> Self {
        self.pair_ledger = path;
        self
    }

    pub fn pair_ledger_path(&self) -> &Path {
        &self.pair_ledger
    }

    /// D-87: the bit promises copies, membership and invitations together.
    /// On by default since 0.3.14; a lab node can still opt out.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_internet_groups(mut self, enabled: bool) -> Self {
        self.internet_groups = enabled;
        self
    }
    /// Test only: make the group fan-out spread deterministic (0 = no delay).
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_group_delay(mut self, delay: u64) -> Self {
        self.group_delay = Some(delay);
        self
    }
    pub(super) fn capabilities(&self) -> u16 {
        if self.internet_groups { 3 } else { 1 }
    }
    pub(super) fn descriptor_mode(&self) -> u8 {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.descriptor_mode.load(Ordering::Relaxed)
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            1
        }
    }
    /// Test only: issue descriptors with another mode (for the mode-2 refusal test).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_descriptor_mode_for_test(&self, mode: u8) {
        self.descriptor_mode.store(mode, Ordering::Relaxed);
    }
    pub(crate) fn attach(&self, node: &Arc<crate::node::State>) {
        *self.queue.node.lock().unwrap() = Arc::downgrade(node);
    }
    pub(super) fn node_state(&self) -> Option<Arc<crate::node::State>> {
        self.queue.node.lock().unwrap().upgrade()
    }
    /// True only when the store has never been enrolled (the authorization file is absent).
    /// Any other failure (unreadable/invalid file, wrong owner, busy/closing) is not this.
    pub(crate) fn is_not_enrolled(error: &anyhow::Error) -> bool {
        error.chain().any(|cause| cause.is::<NotEnrolled>())
    }
    pub fn revision(&self) -> u64 {
        self.queue.version.load(Ordering::Acquire)
    }
    pub(super) async fn disk<R: Send + 'static>(
        &self,
        f: impl FnOnce(Self) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let permit = self.queue.disk.clone().acquire_owned().await?;
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f(store)
        })
        .await?
    }
    /// Explicit first enrollment only. Ordinary enable/resume uses snapshot().
    pub async fn enroll(&self) -> Result<()> {
        self.disk(|s| {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.recursive(true).create(&s.dir)?;
            // A lone temporary file is a crash before the first rename.
            let _ = fs::remove_file(s.dir.join("authorization.tmp"));
            let _ = fs::remove_file(s.dir.join("pending-offers.json.tmp"));
            // Offers remembered while unenrolled (see `store_pending_offer_file`)
            // are the one file a first enrollment may find here; they drain
            // on the first `offer_activate_pending`.
            ensure!(
                fs::read_dir(&s.dir)?.all(|e| e
                    .map(|e| e.file_name() == "pending-offers.json"
                        && e.file_type().map(|t| t.is_file()).unwrap_or(false))
                    .unwrap_or(false)),
                "existing internet state"
            );
            s.save(&State {
                node: Weak::new(),
                owner: s.id.public_key(),
                master: Sensitive(Zeroizing::new((s.random)().to_vec())),
                contacts: Default::default(),
                invites: vec![],
                exchanges: vec![],
                finishing_internet: vec![],
                cancelled_invites: vec![],
                generations: Default::default(),
                generation_floor: 0,
                // Microseconds: even an immediate re-enrollment lands above
                // every generation the previous enrollment could have used.
                epoch: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_micros()
                    .try_into()?,
            })?;
            File::open(s.dir.parent().unwrap())?.sync_all()?;
            Ok(())
        })
        .await
    }
    /// Stop sessions and journal writers before identity deletion.
    pub async fn destroy(&self) -> Result<()> {
        self.disk(|s| {
            if let Some(node) = s.queue.node.lock().unwrap().upgrade() {
                node.replace_internet_pins(vec![]);
            }
            s.queue.version.fetch_add(1, Ordering::Release);
            if s.dir.try_exists()? {
                fs::remove_dir_all(&s.dir)?;
                File::open(s.dir.parent().unwrap())?.sync_all()?;
            }
            Ok(())
        })
        .await
    }
    pub(super) fn save(&self, state: &State) -> Result<()> {
        let mut bytes = Zeroizing::new(Vec::new());
        serde_json::to_writer(&mut *bytes, state)?;
        ensure!(
            bytes.len() <= 32 * 1024 * 1024,
            "authorization storage full"
        );
        let tmp = self.dir.join("authorization.tmp");
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.create(true).truncate(true).write(true).open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        self.queue.version.fetch_add(1, Ordering::Release);
        fs::rename(tmp, self.dir.join("authorization"))?;
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }
    pub(super) fn load(&self) -> Result<State> {
        let path = self.dir.join("authorization");
        let raw = Zeroizing::new(match fs::read(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(anyhow::Error::new(NotEnrolled));
            }
            Err(error) => return Err(error.into()),
        });
        let mut state: State = serde_json::from_slice(&raw)?;
        ensure!(
            state.owner == self.id.public_key() && state.master.0.len() == 32,
            "invalid internet enrollment"
        );
        state.node = self.queue.node.lock().unwrap().clone();
        Ok(state)
    }
    pub(super) fn has_pending_file(&self) -> bool {
        self.dir
            .join("pending-offers.json")
            .try_exists()
            .unwrap_or(false)
    }
    pub(super) fn load_pending_file(&self) -> Vec<PendingFileEntry> {
        let Ok(bytes) = fs::read(self.dir.join("pending-offers.json")) else {
            return vec![];
        };
        if bytes.len() > 32 * 4096 {
            return vec![];
        }
        serde_json::from_slice::<Vec<PendingFileEntry>>(&bytes).unwrap_or_default()
    }
    pub(super) fn save_pending_file(&self, entries: &[PendingFileEntry]) -> Result<()> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(&self.dir)?;
        let bytes = serde_json::to_vec(entries)?;
        ensure!(bytes.len() <= 32 * 4096, "pending offers full");
        let tmp = self.dir.join("pending-offers.json.tmp");
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.create(true).truncate(true).write(true).open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, self.dir.join("pending-offers.json"))?;
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }
    pub(super) fn remove_pending_file(&self) {
        let _ = fs::remove_file(self.dir.join("pending-offers.json"));
        if let Ok(dir) = File::open(&self.dir) {
            let _ = dir.sync_all();
        }
    }
    /// Remember one offer while unenrolled, under the same bounds as an
    /// enrolled pending offer. Caller holds the disk permit.
    pub(super) fn store_pending_offer_file(
        &self,
        pin: PublicKey,
        record: &str,
        answer: bool,
        now: u64,
        policy: &super::offers::OfferPolicy,
    ) -> super::offers::OfferDecision {
        use super::offers::{OfferDecision, PENDING_OFFER_LIFE_S, PENDING_OFFER_TOTAL};
        let Ok(d) = pathweft_core::internet::records::TransportDescriptor::import(record, now)
        else {
            return OfferDecision::Ignored;
        };
        let own = self.id.public_key();
        if d.identity != pin
            || d.target != self.id.id()
            || d.mode != 1
            || pin == own
            || pin.enc_bytes() == own.enc_bytes()
            || pin.sign_bytes() == own.sign_bytes()
            || policy.stopped.contains(&pin)
            || self
                .queue
                .node
                .lock()
                .unwrap()
                .upgrade()
                .is_some_and(|n| n.internet_blocked(pin.node_id()) || !n.permits_internet(pin))
        {
            return OfferDecision::Ignored;
        }
        let mut entries: Vec<PendingFileEntry> = self
            .load_pending_file()
            .into_iter()
            .filter(|e| e.expires > now)
            .collect();
        if let Some(held) = entries.iter().find(|e| e.pin == pin) {
            if (held.generation, held.sequence) >= (d.generation, d.sequence) {
                return OfferDecision::Pending;
            }
        } else if entries.len() >= PENDING_OFFER_TOTAL {
            return OfferDecision::Ignored;
        }
        let entry = PendingFileEntry {
            pin,
            record: record.to_owned(),
            answer,
            expires: d.expires.min(now.saturating_add(PENDING_OFFER_LIFE_S)),
            generation: d.generation,
            sequence: d.sequence,
        };
        match entries.iter_mut().find(|e| e.pin == pin) {
            Some(old) => *old = entry,
            None => entries.push(entry),
        }
        if self.save_pending_file(&entries).is_err() {
            return OfferDecision::Ignored;
        }
        OfferDecision::Pending
    }
    pub(super) async fn transaction<R: Send + 'static>(
        &self,
        now: u64,
        write: bool,
        f: impl FnOnce(&Self, &mut State) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        self.disk(move |store| {
            let mut state = store.load()?;
            if state.expire(now) | state.reconcile_blocks() {
                store.save(&state)?;
            }
            let result = f(&store, &mut state)?;
            if write {
                store.save(&state)?;
            }
            Ok(result)
        })
        .await
    }
}
