use super::{
    HORIZON,
    connector::ConnectorMode,
    journal::{Store, digest},
    relay_pool::Generation,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::VecDeque;
const OVERLAP: u64 = 48 * 3600 + 1800;
pub type Key = [u8; 32];
#[derive(Serialize)]
pub struct Partition {
    pub relay: String,
    pub keys: Vec<Key>,
    pub mode: ConnectorMode,
    pub generation: u64,
    pub key_mode: String,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Page {
    pub keys: Vec<Key>,
    pub since: u64,
    pub until: u64,
}
impl Page {
    pub fn req(&self, id: &str, limit: Option<usize>, cap: usize) -> Result<String> {
        ensure!(
            (1..=32).contains(&self.keys.len()) && (1..=64).contains(&id.len()),
            "filter"
        );
        let mut filter = json!({"kinds":[1059],"#p":self.keys.iter().map(hex::encode).collect::<Vec<_>>(),"since":self.since});
        if let Some(l) = limit {
            ensure!((1..=256).contains(&l), "limit");
            filter["until"] = json!(self.until);
            filter["limit"] = json!(l);
        }
        let cmd = json!(["REQ", id, filter]).to_string();
        ensure!(cmd.len() <= 8192.min(cap), "REQ cap");
        Ok(cmd)
    }
    fn halves(&self, by_key: bool) -> Option<[Self; 2]> {
        let (mut left, mut right) = (self.clone(), self.clone());
        if !by_key && self.since < self.until {
            left.until = self.since + (self.until - self.since) / 2;
            right.since = left.until + 1;
        } else if self.keys.len() > 1 {
            right.keys = left.keys.split_off(self.keys.len() / 2)
        } else {
            return None;
        }
        Some([left, right])
    }
}
pub fn page_limit(advertised: usize, measured: usize) -> usize {
    [advertised, measured, 256]
        .into_iter()
        .filter(|&n| n > 0)
        .min()
        .unwrap_or(256)
}
fn default_max_keys() -> usize {
    32
}
fn effective_max_keys(max_keys: usize) -> usize {
    if max_keys == 0 { 32 } else { max_keys.min(32) }
}
fn split_to_cap(pages: Vec<Page>, max_keys: usize) -> Vec<Page> {
    let cap = max_keys.max(1);
    let mut queue: VecDeque<Page> = pages.into();
    let mut out = Vec::new();
    while let Some(page) = queue.pop_front() {
        if page.keys.len() > cap
            && let Some([left, right]) = page.halves(true)
        {
            queue.push_front(right);
            queue.push_front(left);
            continue;
        }
        out.push(page);
    }
    out
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Split {
    #[serde(default)]
    history: bool,
    left: Vec<Key>,
    right: Vec<Key>,
    left_ok: bool,
    right_ok: bool,
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Scan {
    pub checkpoint: Option<u64>,
    pub started: u64,
    pub gaps: Vec<Page>,
    pub unavailable: Vec<Key>,
    pub live: Vec<Page>,
    pub pending: VecDeque<Page>,
    pub cursor: usize,
    epoch: u64,
    failed: bool,
    // Old checkpoints stored one shared max_keys, the lower of both sides.
    // Live relearns from 32, so a history-only limit stops narrowing it;
    // history starts from the old value, which is never too wide for it.
    #[serde(default = "default_max_keys", rename = "live_max_keys")]
    pub max_keys: usize,
    #[serde(default = "default_max_keys", alias = "max_keys")]
    history_max_keys: usize,
    #[serde(default)]
    max_accepted: usize,
    #[serde(skip)]
    history_accepted: usize,
    #[serde(default)]
    splits: Vec<Split>,
    #[serde(skip)]
    name: String,
    #[serde(skip)]
    relay: String,
    #[serde(skip)]
    policy: Option<Generation>,
    #[serde(skip)]
    keys: Vec<Key>,
    #[serde(skip)]
    full: bool,
    #[serde(default)]
    rotating: bool,
    #[serde(skip)]
    pub(super) resumed: bool,
}
impl Scan {
    /// clock_ok compares wall time with the host's trusted clock/monotonic delta.
    pub async fn begin(
        store: &Store,
        mut partition: Partition,
        policy: Generation,
        t: u64,
        clock_ok: bool,
        full: bool,
        cap: usize,
    ) -> Result<Self> {
        ensure!(
            policy.current()
                && partition.mode == policy.mode
                && partition.generation == policy.number(),
            "policy"
        );
        partition.keys.sort_unstable();
        partition.keys.dedup();
        ensure!(!partition.keys.is_empty(), "empty");
        let name = digest(&partition)?;
        let relay = partition.relay.clone();
        let partition_keys = partition.keys.clone();
        let mut scan = store
            .guarded(name.clone(), Some(policy.clone()), move |s: &mut Self| {
                let resume =
                    s.rotating && clock_ok && t >= s.started && !full && !s.pending.is_empty();
                let remaining = std::mem::take(&mut s.pending);
                if !clock_ok || t < s.started {
                    s.checkpoint = None
                }
                s.epoch = s
                    .epoch
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("epoch"))?;
                s.started = t;
                s.failed = !clock_ok;
                s.pending.clear();
                s.live.clear();
                s.unavailable.clear();
                s.prepare_pages(&partition.keys, full, cap);
                // A constrained turn may finish an interrupted queue, but
                // never certify it as continuous coverage. A subsequent
                // complete scan still replays the overlap from C.
                s.resumed = resume;
                if resume {
                    s.pending = remaining;
                }
                s.rotating = resume;
                Ok(s.clone())
            })
            .await?;
        ensure!(clock_ok, "clock");
        scan.name = name;
        scan.relay = relay;
        scan.policy = Some(policy);
        scan.keys = partition_keys;
        scan.full = full;
        Ok(scan)
    }
    pub(super) fn belongs_to(&self, relay: &str, policy: &Generation) -> bool {
        let matches = relay == self.relay;
        // The loopback lab changes ephemeral ports on each reconnect.
        #[cfg(test)]
        let matches = matches || relay.starts_with("ws://127.0.0.1:");
        matches && self.policy.as_ref().is_some_and(|p| p.same(policy))
    }
    fn prepare_pages(&mut self, keys: &[Key], full: bool, cap: usize) {
        self.max_accepted = 0;
        self.history_accepted = 0;
        if full {
            self.max_keys = 32;
            self.history_max_keys = 32;
            self.splits.clear();
        } else {
            self.max_keys = effective_max_keys(self.max_keys);
            self.history_max_keys = effective_max_keys(self.history_max_keys);
        }
        let floor = self.started.saturating_sub(HORIZON);
        let since = if full {
            floor
        } else {
            floor.max(self.checkpoint.unwrap_or_default().saturating_sub(OVERLAP))
        };
        for (history, width) in [(false, self.max_keys), (true, self.history_max_keys)] {
            for chunk in keys.chunks(width) {
                self.enqueue(
                    Page {
                        keys: chunk.to_vec(),
                        since,
                        until: self.started.saturating_add(900),
                    },
                    cap,
                    history,
                );
            }
        }
        // The same turn can have different page counts in each queue.
        if !self.live.is_empty() {
            let offset = self.cursor % self.live.len();
            self.live.rotate_left(offset);
        }
        if !self.pending.is_empty() {
            self.pending.rotate_left(self.cursor % self.pending.len());
        }
    }
    fn enqueue(&mut self, p: Page, cap: usize, history: bool) {
        if p.req("18446744073709551615", Some(256), cap).is_err() {
            if let Some(parts) = p.halves(true) {
                for part in parts {
                    self.enqueue(part, cap, history)
                }
            } else if history {
                self.failed = true;
                self.unavailable.extend(p.keys);
            }
        } else if history {
            self.pending.push_back(p);
        } else {
            self.live.push(Page {
                since: self.started.saturating_sub(OVERLAP),
                ..p
            });
        }
    }
    fn record_split(&mut self, left: &[Key], right: &[Key], history: bool) {
        if self.splits.len() < 32
            && !self
                .splits
                .iter()
                .any(|s| s.history == history && s.left == left && s.right == right)
        {
            self.splits.push(Split {
                history,
                left: left.to_vec(),
                right: right.to_vec(),
                left_ok: false,
                right_ok: false,
            });
        }
    }
    fn mark_unavailable(&mut self, keys: &[Key]) {
        for &k in keys {
            if !self.unavailable.contains(&k) {
                self.unavailable.push(k);
            }
        }
        self.splits.retain(|s| {
            !keys
                .iter()
                .any(|k| s.left.contains(k) || s.right.contains(k))
        });
        self.failed = true;
    }
    fn apply_accepted(&mut self, keys: &[Key], live_tail_start: Option<usize>) -> bool {
        let mut changed = false;
        let n = keys.len();
        // A relay can allow wider live filters than history filters.
        let history = live_tail_start.is_none();
        let accepted = if history {
            &mut self.history_accepted
        } else {
            &mut self.max_accepted
        };
        if n > *accepted {
            *accepted = n;
            changed = true;
        }
        let mut learned: Option<usize> = None;
        self.splits.retain_mut(|s| {
            if s.history != history {
                return true;
            }
            let reduced = s.left.len().max(s.right.len());
            if reduced < *accepted {
                changed = true;
                return false;
            }
            if s.left == keys && !s.left_ok {
                s.left_ok = true;
                changed = true;
            }
            if s.right == keys && !s.right_ok {
                s.right_ok = true;
                changed = true;
            }
            if s.left_ok && s.right_ok {
                learned = Some(learned.map_or(reduced, |cur| cur.min(reduced)));
                changed = true;
                return false;
            }
            true
        });
        if let Some(reduced) = learned {
            let cap = reduced.max(*accepted).clamp(1, 32);
            let current = if history {
                &mut self.history_max_keys
            } else {
                &mut self.max_keys
            };
            if cap < *current {
                *current = cap;
                changed = true;
                self.splits
                    .retain(|s| s.history != history || s.left.len().max(s.right.len()) < cap);
                if let Some(start) = live_tail_start {
                    let tail = self.live.split_off(start);
                    self.live.extend(split_to_cap(tail, cap));
                } else {
                    let pending = std::mem::take(&mut self.pending);
                    self.pending = split_to_cap(pending.into(), cap).into();
                }
            }
        }
        changed
    }
    /// Only call after matching EOSE, CLOSE and durable downstream disposition.
    pub async fn page_done(
        &mut self,
        store: &Store,
        count: usize,
        limit: usize,
        suspect: bool,
    ) -> Result<()> {
        let page = self
            .pending
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("no page"))?;
        self.apply_accepted(&page.keys, None);
        if count >= limit || suspect {
            if let Some(children) = page.halves(false) {
                self.pending.extend(children)
            } else {
                self.failed = true;
                if !self.gaps.contains(&page) {
                    self.gaps.push(page)
                }
            }
        } else {
            self.gaps.retain(|g| {
                !(g.since >= page.since && g.until <= page.until && page.keys.contains(&g.keys[0]))
            })
        }
        self.save(store).await
    }
    pub(super) async fn live_accepted(&mut self, store: &Store, idx: usize) -> Result<()> {
        ensure!(idx < self.live.len(), "no live page");
        let keys = self.live[idx].keys.clone();
        if self.apply_accepted(&keys, Some(idx + 1)) {
            self.save(store).await?;
        }
        Ok(())
    }
    pub(super) async fn live_refused(&mut self, store: &Store, idx: usize) -> Result<bool> {
        ensure!(idx < self.live.len(), "no live page");
        let p = self.live.remove(idx);
        if let Some([left, right]) = p.halves(true) {
            self.record_split(&left.keys, &right.keys, false);
            // A constrained turn may have room for just one half. Give the
            // other half a chance before retrying one already accepted.
            let right_first = self
                .splits
                .iter()
                .any(|s| !s.history && s.left == left.keys && s.right == right.keys && s.left_ok);
            self.live.splice(
                idx..idx,
                if right_first {
                    [right, left]
                } else {
                    [left, right]
                },
            );
            self.save(store).await?;
            Ok(true)
        } else {
            self.mark_unavailable(&p.keys);
            self.save(store).await?;
            Ok(false)
        }
    }
    pub async fn refused(&mut self, store: &Store) -> Result<()> {
        let p = self
            .pending
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("no page"))?;
        if let Some(parts) = p.halves(true) {
            self.record_split(&parts[0].keys, &parts[1].keys, true);
            self.pending.extend(parts)
        } else {
            self.mark_unavailable(&p.keys);
        }
        self.save(store).await
    }
    pub(super) async fn restart(&mut self, store: &Store, now: u64, cap: usize) -> Result<()> {
        let policy = self
            .policy
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing policy"))?;
        let name = self.name.clone();
        let relay = self.relay.clone();
        let keys = self.keys.clone();
        let full = self.full;
        let expected_epoch = self.epoch;
        let keys_for_tx = keys.clone();
        let (mut restarted, clock_ok) = store
            .guarded(name.clone(), Some(policy.clone()), move |s: &mut Self| {
                ensure!(s.epoch == expected_epoch, "stale scan");
                s.epoch = s
                    .epoch
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("epoch"))?;
                if now < s.started {
                    s.checkpoint = None;
                    s.failed = true;
                    return Ok((s.clone(), false));
                }
                s.started = now;
                s.failed = false;
                s.resumed = false;
                s.rotating = false;
                s.pending.clear();
                s.live.clear();
                s.unavailable.clear();
                s.prepare_pages(&keys_for_tx, full, cap);
                Ok((s.clone(), true))
            })
            .await?;
        restarted.name = name;
        restarted.relay = relay;
        restarted.policy = Some(policy);
        restarted.keys = keys;
        restarted.full = full;
        *self = restarted;
        ensure!(clock_ok, "clock");
        Ok(())
    }
    pub(super) async fn rotate(&mut self, store: &Store) -> Result<()> {
        self.rotating = true;
        self.cursor = self.cursor.wrapping_add(1);
        self.save(store).await
    }
    async fn save(&self, store: &Store) -> Result<()> {
        let snapshot = self.clone();
        store
            .guarded(
                self.name.clone(),
                Some(
                    self.policy
                        .clone()
                        .ok_or_else(|| anyhow::anyhow!("missing policy"))?,
                ),
                move |s: &mut Self| {
                    ensure!(s.epoch == snapshot.epoch, "stale scan");
                    *s = snapshot;
                    Ok(())
                },
            )
            .await
    }
    pub(super) async fn commit(&mut self, store: &Store) -> Result<()> {
        ensure!(
            !self.resumed && !self.failed && self.pending.is_empty() && self.gaps.is_empty(),
            "incomplete"
        );
        let mut next = self.clone();
        next.checkpoint = Some(self.started);
        next.save(store).await?;
        *self = next;
        Ok(())
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Reconcile {
    next: u64,
    full: u64,
    trigger: bool,
}
impl Reconcile {
    pub fn trigger(&mut self) {
        self.trigger = true
    }
    /// Some(true) requests a full floor scan.
    pub fn due(&mut self, now: u64, active: bool, jitter: u8) -> Option<bool> {
        if !active || (!self.trigger && now < self.next && now < self.full) {
            return None;
        }
        self.trigger = false;
        self.next = now.saturating_add(1770 + u64::from(jitter % 61));
        let full = now >= self.full;
        if full {
            self.full = now.saturating_add(86400)
        }
        Some(full)
    }
}
