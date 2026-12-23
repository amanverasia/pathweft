//! One owner store per runtime. A permit stays in the blocking task even
//! when its async caller is cancelled during fsync.
use super::{HORIZON, relay_pool::Generation};
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};
use tokio::sync::{Notify, Semaphore};

const BYTES: usize = 32 * 1024 * 1024;
const COUNT: usize = 50000;
/// How long a second reader waits for the claim of the same message. A
/// dispatch normally takes well under a second; this only bounds a stuck one.
pub(super) const CLAIM_WAIT: Duration = Duration::from_secs(10);

tokio::task_local! {
    /// Claims held by this task's current dispatch chain. A dispatcher that
    /// re-enters the journal for the same message must not wait on itself.
    static HELD: std::cell::RefCell<BTreeSet<String>>;
}

/// Test-only stop inside `finish`, after the claim is taken. The end-to-end
/// test holds one reader there and watches the other one wait.
#[cfg(test)]
pub(crate) struct FinishGate {
    pub entered: Semaphore,
    pub release: Semaphore,
}
#[cfg(test)]
impl FinishGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: Semaphore::new(0),
            release: Semaphore::new(0),
        })
    }
}
#[cfg(test)]
struct ClaimWaiter(Arc<Owner>);
#[cfg(test)]
impl Drop for ClaimWaiter {
    fn drop(&mut self) {
        self.0
            .waiters
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}
struct Owner {
    gate: Arc<Semaphore>,
    /// Messages currently being dispatched. Waiters are not entered here:
    /// they only wait on `wake`, so a cancelled waiter leaves nothing behind.
    claims: Mutex<BTreeSet<String>>,
    wake: Arc<Notify>,
    #[cfg(test)]
    finish_gate: Mutex<Option<Arc<FinishGate>>>,
    #[cfg(test)]
    waiters: std::sync::atomic::AtomicUsize,
}
// Independent handles (including reopened stores during recovery) for
// the same owner share a single disk queue and in-process claim set.
static OWNERS: LazyLock<Mutex<BTreeMap<PathBuf, Weak<Owner>>>> = LazyLock::new(Default::default);
#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
    owner: Arc<Owner>,
    byte_limit: usize,
    record_limit: usize,
    #[cfg(test)]
    pub(super) before_rename: Option<Arc<dyn Fn() + Send + Sync>>,
}
impl Store {
    pub fn new(private_dir: &Path, owner: [u8; 32]) -> Self {
        let dir = private_dir.join(hex::encode(owner));
        let mut owners = OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        owners.retain(|_, owner| owner.strong_count() > 0);
        let owner = owners.get(&dir).and_then(Weak::upgrade).unwrap_or_else(|| {
            let owner = Arc::new(Owner {
                gate: Arc::new(Semaphore::new(1)),
                claims: Default::default(),
                wake: Arc::new(Notify::new()),
                #[cfg(test)]
                finish_gate: Default::default(),
                #[cfg(test)]
                waiters: Default::default(),
            });
            owners.insert(dir.clone(), Arc::downgrade(&owner));
            owner
        });
        Self {
            dir,
            owner,
            byte_limit: BYTES,
            record_limit: COUNT,
            #[cfg(test)]
            before_rename: None,
        }
    }
    #[cfg(test)]
    pub(super) fn limited(&self, bytes: usize, records: usize) -> Self {
        Self {
            byte_limit: bytes.min(BYTES),
            record_limit: records.min(COUNT),
            ..self.clone()
        }
    }
    #[cfg(test)]
    pub(crate) fn install_finish_gate(&self, gate: Arc<FinishGate>) {
        *self
            .owner
            .finish_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(gate);
    }
    #[cfg(test)]
    pub(crate) fn claim_waiters(&self) -> usize {
        self.owner.waiters.load(std::sync::atomic::Ordering::SeqCst)
    }
    #[cfg(test)]
    pub(crate) fn claims_len(&self) -> usize {
        self.owner
            .claims
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
    pub(super) async fn update<T, R, F>(&self, name: String, f: F) -> Result<R>
    where
        T: Default + Serialize + DeserializeOwned + Send + 'static,
        R: Send + 'static,
        F: FnOnce(&mut T) -> Result<R> + Send + 'static,
    {
        self.guarded(name, None, f).await
    }
    pub(super) async fn guarded<T, R, F>(
        &self,
        name: String,
        policy: Option<Generation>,
        f: F,
    ) -> Result<R>
    where
        T: Default + Serialize + DeserializeOwned + Send + 'static,
        R: Send + 'static,
        F: FnOnce(&mut T) -> Result<R> + Send + 'static,
    {
        let byte_limit = if name == "work" {
            self.byte_limit
        } else {
            BYTES
        };
        #[cfg(test)]
        let stall = self.before_rename.clone();
        let owner = self.owner.clone();
        let permit = owner.gate.clone().acquire_owned().await?;
        let dir = self.dir.clone();
        tokio::task::spawn_blocking(move || {
            let _owner = owner;
            let _permit = permit;
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.recursive(true).create(&dir)?;
            // Polling the endpoint queues must not rewrite identical snapshots.
            let polling = matches!(name.as_str(), "publisher" | "returns");
            let path = dir.join(name);
            let previous = fs::read(&path);
            let mut state = match &previous {
                Ok(bytes) => serde_json::from_slice(bytes)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => T::default(),
                Err(_) => return Err(previous.unwrap_err().into()),
            };
            let result = f(&mut state)?;
            let bytes = serde_json::to_vec(&state)?;
            ensure!(bytes.len() <= byte_limit, "storage full");
            if polling && previous.as_ref().is_ok_and(|old| *old == bytes) {
                let _guard = policy.as_ref().map(Generation::authorize).transpose()?;
                return Ok(result);
            }
            let tmp = path.with_extension("tmp");
            let mut options = OpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            let mut file = options.create(true).truncate(true).write(true).open(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            #[cfg(test)]
            if let Some(stall) = stall {
                stall()
            }
            let result_of_rename = (|| -> Result<()> {
                let _guard = policy.as_ref().map(Generation::authorize).transpose()?;
                fs::rename(&tmp, path)?;
                Ok(())
            })();
            if let Err(e) = result_of_rename {
                let _ = fs::remove_file(tmp);
                return Err(e);
            }

            File::open(dir)?.sync_all()?;
            Ok(result)
        })
        .await?
    }
}

pub(super) fn digest(value: &impl Serialize) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(value)?)))
}

/// Produced only after envelope authentication and contact pin checks.
/// Replay carries the encrypted input, never plaintext or key material.
#[derive(Clone, Serialize, Deserialize)]
pub struct VerifiedWork {
    pub outer: [u8; 32],
    pub sender: [u8; 32],
    pub packet: [u8; 16],
    pub hash: [u8; 32],
    pub source: [u8; 32],
    pub message: [u8; 16],
    pub replay: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Pending {
    pub work: VerifiedWork,
    #[serde(default)]
    pub alternates: Vec<VerifiedWork>,
    /// True only when an earlier copy was really delivered (its inner time
    /// is a real stamp, not the zeroed never-delivered row). Recovery still
    /// dispatches the copy (finish reads this only for `zero_inner`); the
    /// node recognises the duplicate and answers with its stored receipt.
    pub receipt_only: bool,
    pub started: u64,
}
/// Alternate copies kept with a pending entry, distinct by (sender, packet).
const MAX_ALTERNATES: usize = 3;
#[derive(Default, Serialize, Deserialize)]
struct Journal {
    pending: BTreeMap<String, Pending>,
    outer: BTreeMap<String, u64>,
    packets: BTreeMap<String, ([u8; 32], u64)>,
    inner: BTreeMap<String, (u64, u64)>,
}
#[derive(PartialEq, Eq, Debug)]
pub enum Disposition {
    Applied,
    Repeated,
    Conflict,
    Recovery,
    /// Older work for this message still failed; this copy is kept with the
    /// pending entry (or was already kept there) for the next attempt.
    Held,
}
/// What `hold` did with an arriving copy whose message is already pending.
enum HoldOutcome {
    Saved,
    /// An equal copy (same sender and packet) is already kept, or is the
    /// pending work itself.
    Kept,
    Conflict,
    /// The copy's outer id is already indexed from an earlier delivery and
    /// it is not part of this entry.
    Repeated,
}
/// What one dispatch actually did. `Dropped` means the endpoint no longer
/// has a route for it and nothing durable was delivered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Delivery {
    Delivered,
    Dropped,
}
/// How `plan` treats an arrival's age. All variants keep the size, Conflict,
/// outer, index and record-limit checks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrival {
    Normal,
    /// The work was already delivered: always a repeat.
    AlreadyDelivered,
}
/// Must use the durable endpoint inbox and idempotent receipt queue even
/// after a crash between dispatch and journal completion.
pub trait IngressDispatcher: Send + Sync {
    /// Look up the durable endpoint disposition, including any receipt job,
    /// by this work's stable outer ID. Required for post-dispatch recovery.
    fn completed(&self, pending: &Pending) -> impl Future<Output = Result<bool>> + Send;

    fn dispatch(&self, pending: &Pending) -> impl Future<Output = Result<Delivery>> + Send;
}
/// Records in the limit count: the three indices plus one per pending
/// entry and per kept alternate.
fn total_records(journal: &Journal) -> usize {
    journal.outer.len()
        + journal.packets.len()
        + journal.inner.len()
        + journal
            .pending
            .values()
            .map(|p| 1 + p.alternates.len())
            .sum::<usize>()
}
/// End an entry in the journal: record every kept copy's indices, reset the
/// inner time only for a never-delivered entry, and drop the entry.
fn record_finish(
    journal: &mut Journal,
    key: &str,
    outer: &[u8; 32],
    zero_inner: bool,
) -> Result<()> {
    let entry = journal
        .pending
        .get(key)
        .cloned()
        .ok_or_else(|| anyhow!("work mismatch"))?;
    ensure!(entry.work.outer == *outer, "work mismatch");
    let expiry = journal
        .inner
        .get(key)
        .map(|(_, until)| *until)
        .unwrap_or_else(|| entry.started.saturating_add(HORIZON));
    for copy in std::iter::once(&entry.work).chain(entry.alternates.iter()) {
        journal.outer.insert(hex::encode(copy.outer), expiry);
        journal
            .packets
            .insert(digest(&(copy.sender, copy.packet))?, (copy.hash, expiry));
    }
    journal
        .inner
        .entry(key.to_owned())
        .or_insert((entry.started, expiry));
    if zero_inner && let Some((started, _)) = journal.inner.get_mut(key) {
        // Never delivered: make the 60 s window inapplicable, but keep the
        // row and its expiry. 0 is this version's only never-delivered
        // stamp: released-version files carry real plan stamps (never 0),
        // so there a prior row still plans as recovery on this version,
        // exactly as it did before; a released version reading 0 here sees
        // an old time and also plans. The shape is the same either way.
        *started = 0;
    }
    journal.pending.remove(key);
    Ok(())
}
/// A dispatch that stopped because its endpoint's route snapshot went stale
/// (the worker is being replaced). The entry stays pending for the next
/// worker's recovery; it is not a failure of the work or of the reader, so
/// the reader must not close its connection or back off for it.
fn stale_dispatch(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::node::internet::RoutesStale>()
        .is_some()
}

/// Five consecutive failures switch the reader back to its normal listen
/// interval; the entry is still tried at every recovery.
const RETRY_LIMIT: u32 = 5;
/// Consecutive failures of pending work. Kept with the journal handle, not the
/// Store: a new endpoint generation builds a new journal and starts at zero.
#[derive(Clone, Default)]
struct Failures(Arc<Mutex<BTreeMap<String, u32>>>);
impl Failures {
    fn note(&self, key: &str) {
        let mut failures = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let count = failures.entry(key.to_owned()).or_insert(0);
        *count = count.saturating_add(1);
    }
    fn clear(&self, key: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
    }
    fn retain(&self, keys: &[String]) {
        // `keys` comes from a BTreeMap and is sorted.
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|key, _| keys.binary_search(key).is_ok());
    }
    fn any_short(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|&count| count < RETRY_LIMIT)
    }
    #[cfg(test)]
    fn count(&self, key: &str) -> u32 {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .copied()
            .unwrap_or(0)
    }
}
#[derive(Clone)]
pub struct WorkJournal {
    store: Store,
    failures: Failures,
}
// A claim is membership in the owner's set. Waiting never holds the journal
// mutex, a disk permit or anything else the holder needs. Cancellation drops
// the claim, which removes the key, wakes the waiters and leaves durable work
// intact.
struct Claim {
    owner: Arc<Owner>,
    key: String,
}
impl Drop for Claim {
    fn drop(&mut self) {
        let removed = self
            .owner
            .claims
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
        if removed {
            self.owner.wake.notify_waiters();
        }
    }
}
/// A finish attempt that distinguishes a failure of the work from a failure
/// of the Store. Only the latter may fail a caller that is finishing old work.
enum FinishError {
    Work(anyhow::Error),
    Store(anyhow::Error),
}

impl WorkJournal {
    fn held(&self, key: &str) -> bool {
        HELD.try_with(|held| held.borrow().contains(key))
            .unwrap_or(false)
    }

    /// Wait, bounded, for any dispatch of the same message to finish. A
    /// re-entrant caller keeps its old immediate error instead of waiting on
    /// the claim its own dispatch holds.
    async fn claim(&self, key: String) -> Result<Claim> {
        ensure!(!self.held(&key), "work in progress");
        let owner = self.store.owner.clone();
        let deadline = tokio::time::Instant::now() + CLAIM_WAIT;
        let notify = owner.wake.clone();
        loop {
            // Register before looking at the set: a release between the look
            // and the wait is then still delivered, never lost.
            let wake = notify.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();
            if owner
                .claims
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.clone())
            {
                return Ok(Claim { owner, key });
            }
            // Test-only count of readers currently waiting for a claim.
            #[cfg(test)]
            let _waiting = {
                owner
                    .waiters
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ClaimWaiter(owner.clone())
            };
            tokio::time::timeout_at(deadline, wake)
                .await
                .map_err(|_| anyhow!("work in progress"))?;
        }
    }

    async fn finish_claimed(
        &self,
        p: Pending,
        d: &impl IngressDispatcher,
        key: &str,
    ) -> std::result::Result<Delivery, FinishError> {
        #[cfg(test)]
        {
            let gate = self
                .store
                .owner
                .finish_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(gate) = gate {
                gate.entered.add_permits(1);
                gate.release
                    .acquire()
                    .await
                    .map_err(|e| FinishError::Store(e.into()))?
                    .forget();
            }
        }
        let held = HELD
            .try_with(|held| held.borrow().clone())
            .unwrap_or_default();
        let mut held = held;
        held.insert(key.to_owned());
        HELD.scope(std::cell::RefCell::new(held), self.finish(p, d))
            .await
    }

    pub fn new(store: Store) -> Self {
        Self {
            store,
            failures: Default::default(),
        }
    }

    /// True while a pending message has failed fewer than five times in a
    /// row, so the reader should come back quickly.
    pub(super) fn retry_soon(&self) -> bool {
        self.failures.any_short()
    }

    #[cfg(test)]
    pub(super) fn failure_count(&self, key: &str) -> u32 {
        self.failures.count(key)
    }

    async fn finish_entry(
        &self,
        key: &str,
        outer: &[u8; 32],
        zero_inner: bool,
    ) -> std::result::Result<(), FinishError> {
        let (key, outer) = (key.to_owned(), *outer);
        self.store
            .update("work".into(), move |j: &mut Journal| {
                record_finish(j, &key, &outer, zero_inner)
            })
            .await
            .map_err(FinishError::Store)
    }

    /// Ask `completed` about the pending work and every kept alternate
    /// first: a copy dispatched by an interrupted earlier pass is already
    /// done at the endpoint, and dispatching another copy would deliver
    /// the message twice. Only then try the copies in order: a dropped or
    /// failing copy must not hide a good one. The entry stays on disk
    /// untouched until one copy is delivered (entry finished, alternates
    /// recorded as repeats) or every copy drops (entry finished); if any
    /// copy failed, the entry stays for the next pass.
    async fn finish(
        &self,
        p: Pending,
        d: &impl IngressDispatcher,
    ) -> std::result::Result<Delivery, FinishError> {
        let key = digest(&(p.work.source, p.work.message)).map_err(FinishError::Store)?;
        let single = |copy: &VerifiedWork| Pending {
            work: copy.clone(),
            alternates: Vec::new(),
            receipt_only: p.receipt_only,
            started: p.started,
        };
        for copy in std::iter::once(&p.work).chain(p.alternates.iter()) {
            if d.completed(&single(copy))
                .await
                .map_err(FinishError::Store)?
            {
                self.finish_entry(&key, &p.work.outer, false).await?;
                return Ok(Delivery::Delivered);
            }
        }
        let mut last_error = None;
        for copy in std::iter::once(&p.work).chain(p.alternates.iter()) {
            let attempt = single(copy);
            match d.dispatch(&attempt).await {
                Ok(Delivery::Delivered) => {
                    self.finish_entry(&key, &p.work.outer, false).await?;
                    return Ok(Delivery::Delivered);
                }
                Ok(Delivery::Dropped) => {}
                Err(error) => last_error = Some(error),
            }
        }
        if let Some(error) = last_error {
            return Err(FinishError::Work(error));
        }
        // Every copy dropped. A recovery copy's message was delivered
        // earlier, so its inner time (the repeat window) stays.
        self.finish_entry(&key, &p.work.outer, !p.receipt_only)
            .await?;
        Ok(Delivery::Dropped)
    }

    /// Keep `w` with the pending entry for its message. The size, Conflict
    /// and record-limit checks stay in force; the inner row is not touched,
    /// so a kept copy is never called a repeat before anything delivered.
    fn hold(
        journal: &mut Journal,
        w: VerifiedWork,
        now: u64,
        record_limit: usize,
    ) -> Result<HoldOutcome> {
        ensure!(w.replay.len() <= super::FRAME, "replay size");
        let inner = digest(&(w.source, w.message))?;
        let packet = digest(&(w.sender, w.packet))?;
        if journal
            .packets
            .get(&packet)
            .is_some_and(|(hash, _)| *hash != w.hash)
        {
            return Ok(HoldOutcome::Conflict);
        }
        ensure!(
            journal.inner.contains_key(&inner),
            "inconsistent inner binding"
        );
        {
            let entry = journal
                .pending
                .get_mut(&inner)
                .ok_or_else(|| anyhow!("work mismatch"))?;
            let mut shares_outer = false;
            for copy in std::iter::once(&entry.work).chain(entry.alternates.iter()) {
                if copy.sender == w.sender && copy.packet == w.packet {
                    return Ok(if copy.hash == w.hash {
                        HoldOutcome::Kept
                    } else {
                        HoldOutcome::Conflict
                    });
                }
                shares_outer |= copy.outer == w.outer;
            }
            // Already indexed from an earlier delivery and not part of this
            // entry: a repeat, kept nowhere. A copy whose indices exist
            // only because it is held or was replaced is not caught (the
            // equal-copy check above, `shares_outer`, and the outer-row
            // removal on replacement below).
            if !shares_outer && journal.outer.contains_key(&hex::encode(w.outer)) {
                return Ok(HoldOutcome::Repeated);
            }
            if entry.alternates.len() >= MAX_ALTERNATES {
                // Full: replace the oldest kept copy (never the pending
                // work). The newest copy is the most likely to have a valid
                // route. The replaced copy's packets row stays for the
                // Conflict check, but its outer row goes (unless another
                // kept copy shares it), so it is not called a repeat when
                // nothing was delivered.
                let evicted = entry.alternates.remove(0);
                let shared = entry.work.outer == evicted.outer
                    || entry
                        .alternates
                        .iter()
                        .any(|copy| copy.outer == evicted.outer);
                if !shared {
                    journal.outer.remove(&hex::encode(evicted.outer));
                }
            }
            let expiry = now.saturating_add(HORIZON);
            journal.outer.insert(hex::encode(w.outer), expiry);
            journal.packets.insert(packet, (w.hash, expiry));
            entry.alternates.push(w);
        }
        ensure!(total_records(journal) <= record_limit, "storage full");
        Ok(HoldOutcome::Saved)
    }
    pub async fn recover(&self, d: &impl IngressDispatcher) -> Result<()> {
        let keys = self
            .store
            .update("work".into(), |j: &mut Journal| {
                Ok(j.pending.keys().cloned().collect::<Vec<_>>())
            })
            .await?;
        // Only pending messages keep a count.
        self.failures.retain(&keys);
        let mut store_error = None;
        for key in keys {
            let claim = match self.claim(key.clone()).await {
                Ok(claim) => claim,
                // A claim timeout is not a failure of the entry.
                Err(_) => continue,
            };
            let lookup = key.clone();
            let pending = match self
                .store
                .update("work".into(), move |j: &mut Journal| {
                    Ok(j.pending.get(&lookup).cloned())
                })
                .await
            {
                Ok(pending) => pending,
                Err(error) => {
                    store_error.get_or_insert(error);
                    continue;
                }
            };
            if let Some(p) = pending {
                match self.finish_claimed(p, d, &key).await {
                    Ok(_) => self.failures.clear(&key),
                    Err(FinishError::Work(_)) => self.failures.note(&key),
                    Err(FinishError::Store(error)) => {
                        store_error.get_or_insert(error);
                    }
                }
            } else {
                self.failures.clear(&key);
            }
            drop(claim);
        }
        match store_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
    /// The ordinary path for one arrival: size, Conflict, outer, the 60 s
    /// window and Recovery. `Arrival` only decides whether the 60 s window is
    /// consulted; every index row and check is kept. The window and the
    /// Recovery (`receipt_only`) decision both read the prior inner time:
    /// 0 means never delivered (see `record_finish`), any other stamp means
    /// a copy was delivered at that time.
    fn plan(
        j: &mut Journal,
        w: VerifiedWork,
        now: u64,
        record_limit: usize,
        arrival: Arrival,
    ) -> Result<(Disposition, Option<Pending>)> {
        ensure!(w.replay.len() <= super::FRAME, "replay size");
        let expiry = now.saturating_add(HORIZON);
        let inner = digest(&(w.source, w.message))?;
        let outer = hex::encode(w.outer);
        let packet = digest(&(w.sender, w.packet))?;

        let repeated = j.outer.contains_key(&outer);
        if j.packets
            .get(&packet)
            .is_some_and(|(hash, _)| hash != &w.hash)
        {
            return Ok((Disposition::Conflict, None));
        }
        let prior = j.inner.get(&inner).copied();
        if j.packets.contains_key(&packet) && prior.is_none() {
            return Err(anyhow!("inconsistent inner binding"));
        }
        j.outer.insert(outer, expiry);
        j.packets.insert(packet, (w.hash, expiry));
        let skip = match arrival {
            Arrival::AlreadyDelivered => true,
            Arrival::Normal => repeated || prior.is_some_and(|(t, _)| now.saturating_sub(t) < 60),
        };
        j.inner.insert(
            inner.clone(),
            (
                if skip {
                    prior.map_or(now, |v| v.0)
                } else {
                    now
                },
                expiry,
            ),
        );
        ensure!(
            total_records(j) + usize::from(!skip) <= record_limit,
            "storage full"
        );
        if skip {
            return Ok((Disposition::Repeated, None));
        }
        let p = Pending {
            work: w,
            alternates: Vec::new(),
            started: now,
            // Receipt-only means something was really delivered earlier: the
            // prior inner time is a real stamp. A zeroed time (0) is the
            // never-delivered row `record_finish` leaves after every copy
            // dropped, so this copy is ordinary work again, not recovery.
            receipt_only: prior.is_some_and(|(t, _)| t != 0),
        };
        j.pending.insert(inner, p.clone());
        Ok((
            if p.receipt_only {
                Disposition::Recovery
            } else {
                Disposition::Applied
            },
            Some(p),
        ))
    }

    pub async fn ingest(
        &self,
        w: VerifiedWork,
        now: u64,
        d: &impl IngressDispatcher,
    ) -> Result<Disposition> {
        let record_limit = self.store.record_limit;
        let inner = digest(&(w.source, w.message))?;
        let key = inner.clone();
        let _claim = self.claim(key.clone()).await?;
        let retry = w.clone();
        let (action, pending) = self
            .store
            .update("work".into(), move |j: &mut Journal| {
                let expiry = now.saturating_add(HORIZON);
                // Pending entries and all three of their indices survive expiry.
                for (key, p) in &j.pending {
                    for copy in std::iter::once(&p.work).chain(p.alternates.iter()) {
                        j.outer.insert(hex::encode(copy.outer), expiry);
                        j.packets
                            .insert(digest(&(copy.sender, copy.packet))?, (copy.hash, expiry));
                    }
                    j.inner.insert(key.clone(), (p.started, expiry));
                }
                j.outer.retain(|_, e| *e >= now);
                j.packets.retain(|_, (_, e)| *e >= now);
                j.inner.retain(|_, (_, e)| *e >= now);
                if let Some(p) = j.pending.get(&inner) {
                    // Record nothing for this copy yet. Finish the older work
                    // first; only then may this copy take the ordinary path.
                    return Ok((Disposition::Repeated, Some((p.clone(), true))));
                }
                let (action, pending) = Self::plan(j, w, now, record_limit, Arrival::Normal)?;
                Ok((action, pending.map(|p| (p, false))))
            })
            .await?;
        let Some((p, retry_after)) = pending else {
            return Ok(action);
        };
        let entry = p.clone();
        match self.finish_claimed(p, d, &key).await {
            Ok(delivery) => {
                self.failures.clear(&key);
                if !retry_after {
                    return Ok(action);
                }
                let arrival = if delivery == Delivery::Delivered {
                    // The message is really there: record this copy as a
                    // repeat, whatever its age.
                    Arrival::AlreadyDelivered
                } else {
                    // `finish` zeroed the inner time only for an entry that
                    // was never delivered (`!receipt_only`: a first copy, or
                    // one planned over a zeroed prior row): an undelivered
                    // message's 60 s window is already reset, while a
                    // recovery copy (really delivered earlier, `receipt_only`)
                    // keeps the window from its own planning. The same outer
                    // id is still a repeat either way.
                    Arrival::Normal
                };
                // Planned at most once after a drop, so the same outer id
                // cannot loop inside this ingest.
                let (action, pending) = self
                    .store
                    .update("work".into(), move |j: &mut Journal| {
                        Self::plan(j, retry, now, record_limit, arrival)
                    })
                    .await?;
                if let Some(p) = pending {
                    // This is the first dispatch of newly taken work, so its
                    // error may still fail the ingest. Count it like the
                    // ordinary first dispatch, and clear on success.
                    match self.finish_claimed(p, d, &key).await {
                        Ok(_) => self.failures.clear(&key),
                        Err(FinishError::Work(error)) if stale_dispatch(&error) => {
                            self.failures.note(&key);
                            return Ok(Disposition::Held);
                        }
                        Err(FinishError::Work(error)) => {
                            self.failures.note(&key);
                            return Err(error);
                        }
                        Err(FinishError::Store(error)) => return Err(error),
                    }
                }
                Ok(action)
            }
            // Finishing older work never fails the ingest. Keep this copy
            // with the pending entry instead, and try it in this same pass.
            Err(FinishError::Work(_)) if retry_after => {
                let kept_copy = retry.clone();
                let held = self
                    .store
                    .update("work".into(), move |j: &mut Journal| {
                        Self::hold(j, kept_copy, now, record_limit)
                    })
                    .await;
                match held {
                    Ok(HoldOutcome::Conflict) => {
                        self.failures.note(&key);
                        Ok(Disposition::Conflict)
                    }
                    Ok(HoldOutcome::Kept) => {
                        self.failures.note(&key);
                        Ok(Disposition::Held)
                    }
                    Ok(HoldOutcome::Repeated) => {
                        self.failures.note(&key);
                        Ok(Disposition::Repeated)
                    }
                    Ok(HoldOutcome::Saved) => {
                        let attempt = Pending {
                            work: retry.clone(),
                            alternates: Vec::new(),
                            receipt_only: entry.receipt_only,
                            started: entry.started,
                        };
                        // As in `finish`: ask about every copy first, so a
                        // copy dispatched by an interrupted earlier pass
                        // ends the entry instead of being dispatched again.
                        let mut already_done = false;
                        for copy in std::iter::once(&entry.work)
                            .chain(entry.alternates.iter())
                            .chain([&retry])
                        {
                            let probe = Pending {
                                work: copy.clone(),
                                alternates: Vec::new(),
                                receipt_only: entry.receipt_only,
                                started: entry.started,
                            };
                            match d.completed(&probe).await {
                                Ok(true) => {
                                    already_done = true;
                                    break;
                                }
                                Ok(false) => {}
                                Err(error) => return Err(error),
                            }
                        }
                        let delivered = if already_done {
                            Ok(true)
                        } else {
                            match d.dispatch(&attempt).await {
                                Ok(Delivery::Delivered) => Ok(true),
                                Ok(Delivery::Dropped) => Ok(false),
                                Err(error) => Err(FinishError::Work(error)),
                            }
                        };
                        match delivered {
                            Ok(true) => {
                                if let Err(FinishError::Store(error)) =
                                    self.finish_entry(&key, &entry.work.outer, false).await
                                {
                                    return Err(error);
                                }
                                self.failures.clear(&key);
                                Ok(Disposition::Applied)
                            }
                            Ok(false) | Err(FinishError::Work(_)) => {
                                self.failures.note(&key);
                                Ok(Disposition::Held)
                            }
                            Err(FinishError::Store(error)) => Err(error),
                        }
                    }
                    // Oversize or over the record limit: an error, so the
                    // reader reads this copy again instead of passing it by.
                    Err(error) => {
                        self.failures.note(&key);
                        Err(error)
                    }
                }
            }
            Err(FinishError::Work(error)) if stale_dispatch(&error) => {
                // The endpoint went stale mid-dispatch (its worker is being
                // replaced after a route-list change). Nothing was taken as
                // delivered or dropped: the entry stays pending for the
                // next recovery, counted so a reader that stays in a long
                // listen rotates back sooner (five times, then the normal
                // interval), but the connection itself is not closed and
                // no read back-off applies.
                self.failures.note(&key);
                Ok(Disposition::Held)
            }
            Err(FinishError::Work(error)) => {
                // The reader's own error backs it off for about 30 s. It is
                // still counted because if that reader is stopped while
                // another stays in a long listen, nothing else would retry
                // the entry soon.
                self.failures.note(&key);
                Err(error)
            }
            Err(FinishError::Store(error)) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The released (0.3.13) file shapes, mirrored to prove both directions
    /// of the `alternates` field addition round-trip through serde.
    #[derive(Deserialize)]
    struct OldPending {
        work: VerifiedWork,
        #[allow(dead_code)]
        receipt_only: bool,
        #[allow(dead_code)]
        started: u64,
    }
    #[derive(Deserialize)]
    struct OldJournal {
        pending: BTreeMap<String, OldPending>,
        #[allow(dead_code)]
        outer: BTreeMap<String, u64>,
        #[allow(dead_code)]
        packets: BTreeMap<String, ([u8; 32], u64)>,
        #[allow(dead_code)]
        inner: BTreeMap<String, (u64, u64)>,
    }
    struct Compat {
        drop_outer: [u8; 32],
        delivered: std::sync::atomic::AtomicUsize,
    }
    impl IngressDispatcher for Compat {
        async fn completed(&self, _: &Pending) -> Result<bool> {
            Ok(false)
        }
        async fn dispatch(&self, p: &Pending) -> Result<Delivery> {
            if p.work.outer == self.drop_outer {
                return Ok(Delivery::Dropped);
            }
            self.delivered
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Delivery::Delivered)
        }
    }
    fn compat_work(outer: u8, sender: u8, packet: u8, hash: u8) -> serde_json::Value {
        serde_json::json!({
            "outer": vec![outer; 32], "sender": vec![sender; 32], "packet": vec![packet; 16],
            "hash": vec![hash; 32], "source": vec![4u8; 32], "message": vec![5u8; 16],
            "replay": "ciphertext",
        })
    }
    #[tokio::test]
    async fn released_shape_and_alternates_shape_read_each_other() {
        let inner = digest(&([4u8; 32], [5u8; 16])).unwrap();
        // A file carrying an alternate (newer shape): the old shape ignores
        // the unknown field, and this code dispatches the alternate after
        // the pending work drops.
        let dir = PathBuf::from(format!("/tmp/pw-compat-{}", uuid::Uuid::new_v4()));
        let store = Store::new(&dir, [0; 32]);
        fs::create_dir_all(&store.dir).unwrap();
        let file = serde_json::json!({
            "pending": { inner.clone(): {
                "work": compat_work(1, 2, 1, 3), "receipt_only": false, "started": 100,
                "alternates": [compat_work(9, 8, 8, 8)],
            }},
            "outer": {}, "packets": {}, "inner": { inner.clone(): [100, 2_000_000_000] },
        });
        let bytes = serde_json::to_vec(&file).unwrap();
        fs::write(store.dir.join("work"), &bytes).unwrap();
        let old: OldJournal = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(old.pending.len(), 1);
        assert_eq!(old.pending[&inner].work.outer, [1; 32]);
        let d = Compat {
            drop_outer: [1; 32],
            delivered: Default::default(),
        };
        WorkJournal::new(store.clone()).recover(&d).await.unwrap();
        assert_eq!(d.delivered.load(std::sync::atomic::Ordering::SeqCst), 1);
        // A released-shape file (no alternates field) under this code.
        let dir2 = PathBuf::from(format!("/tmp/pw-compat2-{}", uuid::Uuid::new_v4()));
        let store2 = Store::new(&dir2, [0; 32]);
        fs::create_dir_all(&store2.dir).unwrap();
        let file2 = serde_json::json!({
            "pending": { inner.clone(): {
                "work": compat_work(1, 2, 1, 3), "receipt_only": false, "started": 100,
            }},
            "outer": {}, "packets": {}, "inner": { inner.clone(): [100, 2_000_000_000] },
        });
        fs::write(store2.dir.join("work"), serde_json::to_vec(&file2).unwrap()).unwrap();
        let d2 = Compat {
            drop_outer: [9; 32],
            delivered: Default::default(),
        };
        WorkJournal::new(store2.clone()).recover(&d2).await.unwrap();
        assert_eq!(d2.delivered.load(std::sync::atomic::Ordering::SeqCst), 1);
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&dir2).unwrap();
    }
    #[tokio::test]
    async fn exhaustion_pauses_until_completed_entries_expire() {
        let dir = PathBuf::from(format!("/tmp/pw-cap-{}", uuid::Uuid::new_v4()));
        let store = Store::new(&dir, [0; 32]);
        store
            .update("work".into(), |j: &mut Journal| {
                j.outer = (0..COUNT).map(|i| (i.to_string(), 123)).collect();
                Ok(())
            })
            .await
            .unwrap();
        struct Endpoint;
        impl IngressDispatcher for Endpoint {
            async fn completed(&self, _: &Pending) -> Result<bool> {
                Ok(false)
            }
            async fn dispatch(&self, _: &Pending) -> Result<Delivery> {
                Ok(Delivery::Delivered)
            }
        }
        let w = VerifiedWork {
            outer: [1; 32],
            sender: [1; 32],
            packet: [1; 16],
            hash: [1; 32],
            source: [1; 32],
            message: [1; 16],
            replay: String::new(),
        };
        let journal = WorkJournal::new(store);
        assert!(journal.ingest(w.clone(), 123, &Endpoint).await.is_err());
        assert_eq!(
            journal.ingest(w, 124, &Endpoint).await.unwrap(),
            Disposition::Applied
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
