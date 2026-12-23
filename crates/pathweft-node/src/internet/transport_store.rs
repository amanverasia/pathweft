//! One atomic authorization snapshot per identity. A per-directory disk queue
//! survives cancelled futures. No registry mutex is held during I/O or crypto.
use super::{
    descriptors::Contact,
    invites::{Exchange, Invitation},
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
    pub(super) internet_groups: bool,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) group_delay: Option<u64>,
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
            internet_groups: true,
            #[cfg(any(test, feature = "test-support"))]
            group_delay: None,
        }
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
    pub(crate) fn attach(&self, node: &Arc<crate::node::State>) {
        *self.queue.node.lock().unwrap() = Arc::downgrade(node);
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
            ensure!(
                fs::read_dir(&s.dir)?.next().is_none(),
                "existing internet state"
            );
            s.save(&State {
                node: Weak::new(),
                owner: s.id.public_key(),
                master: Sensitive(Zeroizing::new((s.random)().to_vec())),
                contacts: Default::default(),
                invites: vec![],
                exchanges: vec![],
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
        let raw = Zeroizing::new(
            fs::read(self.dir.join("authorization"))
                .map_err(|_| anyhow!("internet state unavailable; enrollment required"))?,
        );
        let mut state: State = serde_json::from_slice(&raw)?;
        ensure!(
            state.owner == self.id.public_key() && state.master.0.len() == 32,
            "invalid internet enrollment"
        );
        state.node = self.queue.node.lock().unwrap().clone();
        Ok(state)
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
