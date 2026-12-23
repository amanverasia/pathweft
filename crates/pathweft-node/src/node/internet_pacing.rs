//! Phase 5B-2 (A5): when internet group summaries start, their saved pacing and the per-pair cap.
//! The record holds only times, log fingerprints and packet ids, keyed by peer and group, in the
//! internet journal; it never leaves this device.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

/// A5: starts 1–3 skip a pair that sent an internet summary less than this long ago.
pub(crate) const PACE_S: u64 = 3600;
/// A5: rows older than this are dropped from the record.
const KEEP_S: u64 = 86_400;
/// A5: at most 16 groups × 24 contacts are remembered.
const MAX_PAIRS: usize = 16 * 24;
/// A5: at most this many new internet membership items per peer and group in a rolling hour.
pub(crate) const CAP: usize = 16;
const CAP_WINDOW_S: u64 = 3600;
/// The saved scan time may lag the real one by this much, so a scan every few minutes does not
/// write the journal each time (seconds).
const SCAN_SAVE_S: u64 = 600;

/// A time recorded at `at` still counts at `now` for `window` seconds. A time more than a minute
/// ahead (the clock stepped back) does not count, as `trim` would drop it (5B-2 review 2).
fn live(at: u64, now: u64, window: u64) -> bool {
    now.saturating_sub(at) < window && at <= now.saturating_add(60)
}

fn key(peer: NodeId, group: NodeId) -> String {
    format!("{peer}{group}")
}

/// Saved in the internet journal as "membership".
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Pacing {
    /// Last internet summary per pair: (sent at, the fingerprint of the group's log then).
    #[serde(default)]
    summaries: BTreeMap<String, (u64, u64)>,
    /// Items counted against the cap per pair: (first published at, packet id).
    #[serde(default)]
    items: BTreeMap<String, Vec<(u64, Uuid)>>,
    /// When the last internet history scan committed (start 2 needs a gap of over an hour).
    #[serde(default)]
    pub(crate) last_scan: u64,
}

impl Pacing {
    fn trim(&mut self, now: u64) {
        self.summaries
            .retain(|_, (at, _)| now.saturating_sub(*at) < KEEP_S && *at <= now.saturating_add(60));
        while self.summaries.len() > MAX_PAIRS {
            let oldest = self
                .summaries
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone())
                .unwrap();
            self.summaries.remove(&oldest);
        }
        for items in self.items.values_mut() {
            items.retain(|(at, _)| {
                now.saturating_sub(*at) < CAP_WINDOW_S && *at <= now.saturating_add(60)
            });
        }
        self.items.retain(|_, items| !items.is_empty());
        while self.items.len() > MAX_PAIRS {
            let oldest = self
                .items
                .iter()
                .min_by_key(|(_, items)| items.iter().map(|i| i.0).max().unwrap_or(0))
                .map(|(k, _)| k.clone())
                .unwrap();
            self.items.remove(&oldest);
        }
        if self.last_scan > now.saturating_add(60) {
            self.last_scan = 0;
        }
    }

    /// Starts 1–3: skip a pair paced less than an hour ago, unless the log changed since.
    fn paced(&self, peer: NodeId, group: NodeId, fingerprint: Option<u64>, now: u64) -> bool {
        self.summaries
            .get(&key(peer, group))
            .is_some_and(|(at, seen)| live(*at, now, PACE_S) && fingerprint == Some(*seen))
    }

    fn room(&self, peer: NodeId, group: NodeId, id: Uuid, now: u64) -> bool {
        let items = self.items.get(&key(peer, group));
        let current = items.map_or(0, |items| {
            items
                .iter()
                .filter(|(at, _)| live(*at, now, CAP_WINDOW_S))
                .count()
        });
        items.is_some_and(|items| {
            items
                .iter()
                .any(|(at, i)| *i == id && live(*at, now, CAP_WINDOW_S))
        }) || current < CAP
    }

    fn count(&mut self, peer: NodeId, group: NodeId, id: Uuid, now: u64) {
        let items = self.items.entry(key(peer, group)).or_default();
        if !items.iter().any(|(_, i)| *i == id) {
            items.push((now, id));
        }
        self.trim(now);
    }
}

/// In memory on `State`: the saved record once loaded, whether it changed since the last save,
/// and the peers reachable at the last worker start (start 1).
#[derive(Default)]
pub(crate) struct PacingState {
    record: Option<Pacing>,
    dirty: bool,
    reachable: Option<BTreeSet<NodeId>>,
    /// The latest committed scan, which the saved `last_scan` follows within `SCAN_SAVE_S`.
    scan_seen: u64,
}

impl State {
    /// The worker start loads the saved record once per process; memory is newer afterwards.
    pub(crate) fn load_internet_pacing(&self, saved: Pacing) {
        let mut state = self.internet_pacing.lock().unwrap();
        if state.record.is_none() {
            state.record = Some(saved);
        }
    }

    /// A save failed: keep the record for the next one.
    pub(crate) fn pacing_unsaved(&self) {
        self.internet_pacing.lock().unwrap().dirty = true;
    }

    pub(crate) fn pacing_dirty(&self) -> bool {
        self.internet_pacing.lock().unwrap().dirty
    }

    /// The record to save, if it changed since the last save.
    pub(crate) fn take_dirty_pacing(&self) -> Option<Pacing> {
        let mut state = self.internet_pacing.lock().unwrap();
        if !state.dirty {
            return None;
        }
        state.dirty = false;
        state.record.clone()
    }

    /// Read the record without marking it changed (a check must not cost a journal write).
    fn read_pacing<R>(&self, f: impl FnOnce(&Pacing) -> R) -> Option<R> {
        self.internet_clock()?;
        let mut state = self.internet_pacing.lock().unwrap();
        Some(f(state.record.get_or_insert_with(Pacing::default)))
    }

    fn with_pacing<R>(&self, f: impl FnOnce(&mut Pacing) -> R) -> Option<R> {
        let now = self.internet_clock()?;
        let mut state = self.internet_pacing.lock().unwrap();
        let record = state.record.get_or_insert_with(Pacing::default);
        record.trim(now);
        let result = f(record);
        state.dirty = true;
        Some(result)
    }

    fn starts_held(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        return self.hold_internet_starts.load(Ordering::Relaxed);
        #[cfg(not(any(test, feature = "test-support")))]
        false
    }

    /// The groups this node and `peer` are both members of.
    fn shared_groups(&self, peer: NodeId) -> Vec<NodeId> {
        let owner = self.identity.id();
        self.groups
            .held_groups()
            .into_iter()
            .filter(|group| self.groups.may_announce(*group, owner, peer))
            .collect()
    }

    /// Starts 1–3 (A5): announce `group` to `peer` unless an internet summary went to them less
    /// than an hour ago and the log has not changed since. Returns whether it announced.
    pub(super) fn paced_start(&self, peer: NodeId, group: NodeId) -> bool {
        if self.starts_held() || !self.internet_membership(peer) {
            return false;
        }
        let Some(now) = self.internet_clock() else {
            return false;
        };
        let fingerprint = self.groups.group_fingerprint(group);
        let paced = self
            .read_pacing(|p| p.paced(peer, group, fingerprint, now))
            .unwrap_or(true);
        if paced {
            self.group_network
                .internet_starts_paced
                .fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.group_network
            .internet_starts
            .fetch_add(1, Ordering::Relaxed);
        self.group_network.announce(peer, group);
        true
    }

    /// Start 1 (A5): on each worker start, peers that became reachable under 4.1 rules 1–3 since
    /// the last worker start get one start per shared group. The first worker start of the process
    /// only records the set; start 2 covers it.
    pub(crate) fn internet_reachable_changed(&self) {
        let now_reachable: BTreeSet<NodeId> = self
            .contact_ids()
            .into_iter()
            .filter(|peer| self.internet_membership(*peer))
            .collect();
        let previous = self
            .internet_pacing
            .lock()
            .unwrap()
            .reachable
            .replace(now_reachable.clone());
        let Some(previous) = previous else {
            return;
        };
        for peer in now_reachable.difference(&previous) {
            for group in self.shared_groups(*peer) {
                self.paced_start(*peer, group);
            }
        }
    }

    /// Start 2 (A5): the first committed internet history scan after more than an hour without
    /// one (the phone was offline) starts every reachable pair, each still paced. A phone that
    /// stays connected scans often, so this never becomes an hourly heartbeat.
    pub(crate) fn internet_history_scanned(&self) {
        let Some(now) = self.internet_clock() else {
            return;
        };
        let due = {
            let mut state = self.internet_pacing.lock().unwrap();
            // A time ahead of the clock (it stepped back) is forgotten, as `trim` does.
            let seen = Some(state.scan_seen).filter(|at| *at <= now.saturating_add(60));
            state.scan_seen = now;
            let record = state.record.get_or_insert_with(Pacing::default);
            let mut changed = false;
            if record.last_scan > now.saturating_add(60) {
                record.last_scan = 0;
                changed = true;
            }
            let last = record.last_scan.max(seen.unwrap_or(0));
            let due = now.saturating_sub(last) > PACE_S;
            // Save the scan time when a start fires or the saved one is `SCAN_SAVE_S` old, so a
            // restart soon after does not take the next scan for one after a gap.
            if due || now.saturating_sub(record.last_scan) >= SCAN_SAVE_S {
                record.last_scan = now;
                changed = true;
            }
            state.dirty |= changed;
            due
        };
        if !due || self.starts_held() {
            return;
        }
        for peer in self.contact_ids() {
            if !self.internet_membership(peer) {
                continue;
            }
            for group in self.shared_groups(peer) {
                self.paced_start(peer, group);
            }
        }
    }

    /// Start 3 (A5): a session started or restarted over the internet starts each shared group,
    /// paced, instead of announcing every group at once as on a local link.
    pub(super) fn internet_session_started(&self, peer: NodeId) {
        for group in self.shared_groups(peer) {
            self.paced_start(peer, group);
        }
    }

    /// A5 cap: may one more item (or this already counted one) go to `peer` for `group`?
    pub(super) fn internet_cap_room(&self, peer: NodeId, group: NodeId, id: Uuid) -> bool {
        let Some(now) = self.internet_clock() else {
            return false;
        };
        self.read_pacing(|p| p.room(peer, group, id, now))
            .unwrap_or(false)
    }

    /// A5: count an item on its first internet publication (a row) or queueing (a summary).
    pub(super) fn count_internet_item(&self, peer: NodeId, group: NodeId, id: Uuid) {
        let Some(now) = self.internet_clock() else {
            return;
        };
        self.with_pacing(|p| p.count(peer, group, id, now));
    }

    /// A5: an internet summary was queued; later starts 1–3 are paced from now.
    pub(super) fn note_internet_summary(&self, peer: NodeId, group: NodeId) {
        let Some(now) = self.internet_clock() else {
            return;
        };
        let fingerprint = self.groups.group_fingerprint(group).unwrap_or(0);
        self.with_pacing(|p| {
            p.summaries.insert(key(peer, group), (now, fingerprint));
            p.trim(now);
        });
    }

    #[cfg(test)]
    pub(crate) fn fill_internet_cap_for_test(&self, peer: NodeId, group: NodeId) {
        for _ in 0..CAP {
            self.count_internet_item(peer, group, Uuid::new_v4());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> NodeId {
        hex::encode([n; 32]).parse().unwrap()
    }

    #[test]
    fn the_record_stays_bounded_and_forgets_old_rows() {
        let mut p = Pacing::default();
        for g in 1..=255u8 {
            for peer in 1..=2u8 {
                p.summaries.insert(key(id(peer), id(g)), (u64::from(g), 0));
            }
        }
        p.trim(300);
        assert!(p.summaries.len() <= MAX_PAIRS);
        p.trim(300 + KEEP_S);
        assert!(p.summaries.is_empty());
        for n in 0..CAP as u64 + 4 {
            p.count(id(1), id(2), Uuid::new_v4(), 1000 + n);
        }
        assert!(!p.room(id(1), id(2), Uuid::new_v4(), 1100));
        assert!(p.room(id(1), id(3), Uuid::new_v4(), 1100));
        p.trim(1000 + CAP_WINDOW_S + 100);
        assert!(p.room(id(1), id(2), Uuid::new_v4(), 1000 + CAP_WINDOW_S + 100));
    }

    #[test]
    fn a_pair_is_paced_for_an_hour_unless_the_log_changed() {
        let mut p = Pacing::default();
        p.summaries.insert(key(id(1), id(2)), (1000, 5));
        assert!(p.paced(id(1), id(2), Some(5), 1000 + PACE_S - 1));
        assert!(!p.paced(id(1), id(2), Some(6), 1000 + 10));
        assert!(!p.paced(id(1), id(2), Some(5), 1000 + PACE_S));
        assert!(!p.paced(id(3), id(2), Some(5), 1001));
    }

    #[test]
    fn a_counted_item_keeps_its_place_when_the_cap_is_full() {
        let mut p = Pacing::default();
        let first = Uuid::new_v4();
        p.count(id(1), id(2), first, 10);
        for n in 1..CAP as u64 {
            p.count(id(1), id(2), Uuid::new_v4(), 10 + n);
        }
        assert!(!p.room(id(1), id(2), Uuid::new_v4(), 40));
        assert!(p.room(id(1), id(2), first, 40));
    }

    #[test]
    fn times_ahead_of_the_clock_do_not_count_on_read() {
        // 5B-2 review 2: after the clock steps back, a summary or item stamped in the future must
        // not pace a pair or fill the cap until `trim` runs.
        let mut p = Pacing::default();
        p.summaries.insert(key(id(1), id(2)), (5000, 5));
        assert!(!p.paced(id(1), id(2), Some(5), 1000));
        assert!(p.paced(id(1), id(2), Some(5), 4950));
        let stamped = vec![(5000, Uuid::new_v4()); CAP];
        p.items.insert(key(id(1), id(2)), stamped);
        assert!(p.room(id(1), id(2), Uuid::new_v4(), 1000));
        assert!(!p.room(id(1), id(2), Uuid::new_v4(), 4950));
    }
}
