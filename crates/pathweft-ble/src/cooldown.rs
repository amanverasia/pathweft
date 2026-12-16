//! Advertisers to pass over while scanning, after a failed or very short link (security review
//! M-2, PENDING S-10 on macOS; Linux review B-3, PENDING S-20). Shared by both centrals.

use std::{
    collections::HashMap,
    hash::Hash,
    time::{Duration, Instant},
};

/// A link that fails before it is usable, or ends within this time of opening (for example a
/// pinned peer's handshake refused by the node), counts as a failed attempt for its advertiser.
pub(crate) const FAILED_LINK_WINDOW: Duration = Duration::from_secs(15);
/// How long an advertiser with a failed attempt is paused, so another nearby advertiser cannot
/// win every rescan.
pub(crate) const COOLDOWN: Duration = Duration::from_secs(60);
/// Upper bound on remembered advertisers; many failing advertisers cannot grow memory.
pub(crate) const MAX_COOLDOWNS: usize = 32;

/// Paused advertisers and when each pause ends. Keys: CoreBluetooth's per-Mac identifier on
/// macOS; Bluetooth address and channel on Linux.
pub(crate) struct Cooldowns<K> {
    until: HashMap<K, Instant>,
}

impl<K> Default for Cooldowns<K> {
    fn default() -> Self {
        Self {
            until: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash + Clone> Cooldowns<K> {
    /// Time left before `peer` may be tried again, if it is paused.
    pub(crate) fn remaining(&mut self, peer: &K, now: Instant) -> Option<Duration> {
        self.until.retain(|_, until| *until > now);
        self.until.get(peer).map(|until| *until - now)
    }

    /// Record the end of a link to `peer` that opened at `opened` (`None`: it never opened).
    /// Returns true if the advertiser is now paused.
    pub(crate) fn link_ended(&mut self, peer: &K, opened: Option<Instant>, now: Instant) -> bool {
        if opened.is_some_and(|at| now.saturating_duration_since(at) >= FAILED_LINK_WINDOW) {
            return false;
        }
        self.until.retain(|_, until| *until > now);
        if self.until.len() >= MAX_COOLDOWNS && !self.until.contains_key(peer) {
            let soonest = self
                .until
                .iter()
                .min_by_key(|(_, until)| **until)
                .map(|(key, _)| key.clone());
            if let Some(key) = soonest {
                self.until.remove(&key);
            }
        }
        self.until.insert(peer.clone(), now + COOLDOWN);
        true
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.until.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> String {
        text.to_owned()
    }

    #[test]
    fn a_peer_whose_link_failed_or_ended_quickly_is_paused_then_tried_again() {
        let mut cooldowns = Cooldowns::default();
        let start = Instant::now();
        // Failed before the channel opened (connect error, bad channel number, timeout).
        assert!(cooldowns.link_ended(&key("a"), None, start));
        // Ended soon after opening (a pinned handshake the node refused).
        assert!(cooldowns.link_ended(&key("b"), Some(start), start + Duration::from_secs(10)));
        let later = start + Duration::from_secs(10);
        assert!(cooldowns.remaining(&key("a"), later).is_some());
        assert!(cooldowns.remaining(&key("b"), later).is_some());
        assert_eq!(
            cooldowns.remaining(&key("c"), later),
            None,
            "unknown peers are never paused"
        );
        // The pause ends after COOLDOWN.
        assert_eq!(cooldowns.remaining(&key("a"), start + COOLDOWN), None);
        assert!(cooldowns.remaining(&key("b"), start + COOLDOWN).is_some());
        assert_eq!(
            cooldowns.remaining(&key("b"), start + Duration::from_secs(10) + COOLDOWN),
            None
        );
    }

    #[test]
    fn a_link_that_carried_traffic_does_not_pause_its_peer() {
        let mut cooldowns = Cooldowns::default();
        let opened = Instant::now();
        assert!(!cooldowns.link_ended(&key("a"), Some(opened), opened + FAILED_LINK_WINDOW));
        assert_eq!(
            cooldowns.remaining(&key("a"), opened + FAILED_LINK_WINDOW),
            None
        );
    }

    #[test]
    fn many_failing_advertisers_cannot_grow_the_list() {
        let mut cooldowns = Cooldowns::default();
        let start = Instant::now();
        for index in 0..(MAX_COOLDOWNS * 4) {
            let at = start + Duration::from_millis(index as u64);
            assert!(cooldowns.link_ended(&format!("peer-{index}"), None, at));
            assert!(cooldowns.len() <= MAX_COOLDOWNS);
        }
        // The newest failure is always remembered.
        let last = format!("peer-{}", MAX_COOLDOWNS * 4 - 1);
        assert!(
            cooldowns
                .remaining(&last, start + Duration::from_secs(1))
                .is_some()
        );
    }
}
