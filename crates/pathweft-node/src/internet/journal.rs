//! One owner store per runtime. A permit stays in the blocking task even
//! when its async caller is cancelled during fsync.
use super::{HORIZON, relay_pool::Generation};
use anyhow::{Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
};
use tokio::sync::Semaphore;

const BYTES: usize = 32 * 1024 * 1024;
const COUNT: usize = 50000;
struct Owner {
    gate: Arc<Semaphore>,
    claims: Mutex<BTreeSet<String>>,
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
    pub receipt_only: bool,
    pub started: u64,
}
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
}
/// Must use the durable endpoint inbox and idempotent receipt queue even
/// after a crash between dispatch and journal completion.
pub trait IngressDispatcher: Send + Sync {
    /// Look up the durable endpoint disposition, including any receipt job,
    /// by this work's stable outer ID. Required for post-dispatch recovery.
    fn completed(&self, pending: &Pending) -> impl Future<Output = Result<bool>> + Send;

    fn dispatch(&self, pending: &Pending) -> impl Future<Output = Result<()>> + Send;
}
#[derive(Clone)]
pub struct WorkJournal {
    store: Store,
}
// Claims never wait for another dispatcher. Only the set mutation is
// locked. Cancellation releases the claim and leaves durable work intact.
struct Claim<'a>(&'a Store, String);
impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.0
            .owner
            .claims
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.1);
    }
}
impl WorkJournal {
    fn claim(&self, key: String) -> Result<Claim<'_>> {
        ensure!(
            self.store
                .owner
                .claims
                .lock()
                .map_err(|_| anyhow!("claim"))?
                .insert(key.clone()),
            "work in progress"
        );
        Ok(Claim(&self.store, key))
    }

    pub fn new(store: Store) -> Self {
        Self { store }
    }
    async fn finish(&self, p: Pending, d: &impl IngressDispatcher) -> Result<()> {
        if !d.completed(&p).await? {
            d.dispatch(&p).await?;
        }
        let key = digest(&(p.work.source, p.work.message))?;
        self.store
            .update("work".into(), move |j: &mut Journal| {
                ensure!(
                    j.pending
                        .remove(&key)
                        .is_some_and(|v| v.work.outer == p.work.outer),
                    "work mismatch"
                );
                Ok(())
            })
            .await
    }
    pub async fn recover(&self, d: &impl IngressDispatcher) -> Result<()> {
        let keys = self
            .store
            .update("work".into(), |j: &mut Journal| {
                Ok(j.pending.keys().cloned().collect::<Vec<_>>())
            })
            .await?;
        for key in keys {
            let _claim = self.claim(key.clone())?;
            let pending = self
                .store
                .update("work".into(), move |j: &mut Journal| {
                    Ok(j.pending.get(&key).cloned())
                })
                .await?;
            if let Some(p) = pending {
                self.finish(p, d).await?;
            }
        }
        Ok(())
    }
    pub async fn ingest(
        &self,
        w: VerifiedWork,
        now: u64,
        d: &impl IngressDispatcher,
    ) -> Result<Disposition> {
        let record_limit = self.store.record_limit;
        let inner = digest(&(w.source, w.message))?;
        let _claim = self.claim(inner.clone())?;
        let (action, pending) = self
            .store
            .update("work".into(), move |j: &mut Journal| {
                if j.pending.contains_key(&inner) {
                    bail!("replay pending work first")
                }
                ensure!(w.replay.len() <= super::FRAME, "replay size");
                let expiry = now.saturating_add(HORIZON);
                // Pending entries and all three of their indices survive expiry.
                for (key, p) in &j.pending {
                    j.outer.insert(hex::encode(p.work.outer), expiry);
                    j.packets.insert(
                        digest(&(p.work.sender, p.work.packet))?,
                        (p.work.hash, expiry),
                    );
                    j.inner.insert(key.clone(), (p.started, expiry));
                }
                j.outer.retain(|_, e| *e >= now);
                j.packets.retain(|_, (_, e)| *e >= now);
                j.inner.retain(|_, (_, e)| *e >= now);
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
                let skip = repeated || prior.is_some_and(|(t, _)| now.saturating_sub(t) < 60);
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
                    j.outer.len()
                        + j.packets.len()
                        + j.inner.len()
                        + j.pending.len()
                        + usize::from(!skip)
                        <= record_limit,
                    "storage full"
                );
                if skip {
                    return Ok((Disposition::Repeated, None));
                }
                let p = Pending {
                    work: w,
                    started: now,
                    receipt_only: prior.is_some(),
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
            })
            .await?;
        if let Some(p) = pending {
            self.finish(p, d).await?
        }
        Ok(action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            async fn dispatch(&self, _: &Pending) -> Result<()> {
                Ok(())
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
