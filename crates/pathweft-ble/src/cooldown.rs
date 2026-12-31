//! Advertisers to pass over while scanning, after a failed or very short link (security review
//! M-2, PENDING S-10 on macOS; Linux review B-3, PENDING S-20). Shared by both centrals.

use crate::bridge::{self, LinkTarget, RawPipeConfig};
use std::{
    collections::HashMap,
    hash::Hash,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::oneshot,
    time::timeout,
};

/// A link that fails before it is usable, or ends within this time of opening (for example a
/// pinned peer's handshake refused by the node), counts as a failed attempt for its advertiser.
pub(crate) const FAILED_LINK_WINDOW: Duration = Duration::from_secs(15);
/// How long an advertiser with a failed attempt is paused, so another nearby advertiser cannot
/// win every rescan.
pub(crate) const COOLDOWN: Duration = Duration::from_secs(60);
/// Upper bound on remembered advertisers; many failing advertisers cannot grow memory.
pub(crate) const MAX_COOLDOWNS: usize = 32;

/// Unlike a failure pause, an open link excludes even the only advertiser.
/// The poller ends when the node stops naming the other slot (a new attach on
/// the ended slot clears its answer) or when the receiver is dropped.
pub(crate) type OtherLink = oneshot::Receiver<()>;
pub(crate) const RECHECK: Duration = Duration::from_secs(2);

async fn also_on(config: &RawPipeConfig) -> Option<String> {
    timeout(bridge::IO_TIMEOUT, async {
        let request = serde_json::to_vec(&serde_json::json!({
            "adapter": bridge::ADAPTER_PROTOCOL_VERSION, "ended": config.slot
        }))
        .ok()?;
        let mut stream = UnixStream::connect(&config.socket).await.ok()?;
        stream.write_u32(request.len() as u32).await.ok()?;
        stream.write_all(&request).await.ok()?;
        let len = stream.read_u32().await.ok()? as usize;
        if !(1..=bridge::MAX_ATTACH_HEADER_BYTES).contains(&len) {
            return None;
        }
        let mut bytes = vec![0; len];
        stream.read_exact(&mut bytes).await.ok()?;
        let answer: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let slot = answer["also_on"].as_str()?;
        bridge::validate_slot(slot).ok()?;
        (slot != config.slot).then(|| slot.to_owned())
    })
    .await
    .ok()
    .flatten()
}

/// The node remembers the ended slot until its next attach. Unlike Android,
/// connect cannot observe serve closing directly, so ask again while scanning.
pub(crate) async fn other_link(
    target: &LinkTarget,
    on_closed: impl FnOnce() + Send + 'static,
) -> Option<OtherLink> {
    let config = &target.config;
    let slot = also_on(config).await?;
    let config = config.clone();
    let (mut stop, receiver) = oneshot::channel();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop.closed() => return,
                _ = tokio::time::sleep(RECHECK) => {}
            }
            if also_on(&config).await.as_ref() != Some(&slot) {
                // Make the peer eligible before waking a scan that reports each peer once.
                if stop.send(()).is_ok() {
                    on_closed();
                }
                return;
            }
        }
    });
    Some(receiver)
}

/// Paused advertisers and when each pause ends. Keys: CoreBluetooth's per-Mac identifier on
/// macOS; Bluetooth address and channel on Linux.
pub(crate) struct Cooldowns<K> {
    until: HashMap<K, Instant>,
    /// Advertisers still linked through another slot, each with its recheck.
    linked: HashMap<K, OtherLink>,
}

impl<K> Default for Cooldowns<K> {
    fn default() -> Self {
        Self {
            until: HashMap::new(),
            linked: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash + Clone> Cooldowns<K> {
    pub(crate) fn connected(&mut self, peer: &K) -> bool {
        let open = self.linked.get_mut(peer).is_some_and(|link| {
            matches!(link.try_recv(), Err(oneshot::error::TryRecvError::Empty))
        });
        if !open {
            self.linked.remove(peer);
        }
        open
    }

    pub(crate) fn finished(
        &mut self,
        peer: &K,
        opened: Instant,
        now: Instant,
        other: Option<OtherLink>,
    ) -> bool {
        let Some(link) = other else {
            self.linked.remove(peer);
            return self.link_ended(peer, Some(opened), now);
        };
        // Several advertisers can each be linked through serve; remember them all,
        // bounded like the pauses. A running failure pause is kept (review E-57 L2).
        self.linked
            .retain(|_, l| matches!(l.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
        if self.linked.len() >= MAX_COOLDOWNS && !self.linked.contains_key(peer) {
            let any = self.linked.keys().next().cloned();
            if let Some(key) = any {
                self.linked.remove(&key);
            }
        }
        self.linked.insert(peer.clone(), link);
        false
    }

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

    #[tokio::test]
    async fn ended_queries_follow_the_surviving_slot_until_it_closes() {
        let dir = crate::tests::TempSocketDir::new();
        let socket = dir.path("adapter.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let target = LinkTarget {
            config: RawPipeConfig {
                socket: socket.clone(),
                slot: "dial".into(),
                role: bridge::AdapterRole::Initiator,
                expected_peer: None,
            },
        };
        let (notify, mut closed) = oneshot::channel();
        let node = tokio::spawn(async move {
            for slot in [Some("serve"), Some("serve"), None] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = vec![0; stream.read_u32().await.unwrap() as usize];
                stream.read_exact(&mut bytes).await.unwrap();
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                    serde_json::json!({"adapter":1,"ended":"dial"})
                );
                // No rescan while the node still reports the link, even after a recheck.
                assert_eq!(closed.try_recv(), Err(oneshot::error::TryRecvError::Empty));
                let answer = serde_json::to_vec(&serde_json::json!({"also_on":slot})).unwrap();
                stream.write_u32(answer.len() as u32).await.unwrap();
                stream.write_all(&answer).await.unwrap();
            }
            closed.await.unwrap();
        });
        let mut pauses = Cooldowns::default();
        let start = Instant::now();
        let other = other_link(&target, move || notify.send(()).unwrap())
            .await
            .unwrap();
        assert!(!pauses.finished(&1, start, start, Some(other)));
        assert!(pauses.connected(&1));
        assert!(!pauses.connected(&2));
        timeout(RECHECK * 4, node).await.unwrap().unwrap();
        std::fs::remove_file(socket).unwrap();
        assert!(!pauses.connected(&1));
        assert_eq!(pauses.remaining(&1, Instant::now()), None);
        assert!(pauses.finished(&2, start, start, other_link(&target, || {}).await));
    }

    /// Review E-57 follow-up L3: a forgotten link (receiver dropped) never wakes a scan.
    #[tokio::test]
    async fn dropped_link_never_calls_back() {
        let dir = crate::tests::TempSocketDir::new();
        let socket = dir.path("adapter.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let target = LinkTarget {
            config: RawPipeConfig {
                socket: socket.clone(),
                slot: "dial".into(),
                role: bridge::AdapterRole::Initiator,
                expected_peer: None,
            },
        };
        let node = tokio::spawn(async move {
            // Only the first query is answered: a later recheck would report the link closed.
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = vec![0; stream.read_u32().await.unwrap() as usize];
            stream.read_exact(&mut bytes).await.unwrap();
            let answer = serde_json::to_vec(&serde_json::json!({"also_on":"serve"})).unwrap();
            stream.write_u32(answer.len() as u32).await.unwrap();
            stream.write_all(&answer).await.unwrap();
            while let Ok((mut stream, _)) = listener.accept().await {
                let answer = serde_json::to_vec(&serde_json::json!({"also_on":null})).unwrap();
                let mut bytes = vec![0; stream.read_u32().await.unwrap() as usize];
                stream.read_exact(&mut bytes).await.unwrap();
                stream.write_u32(answer.len() as u32).await.unwrap();
                stream.write_all(&answer).await.unwrap();
            }
        });
        let (notify, mut closed) = oneshot::channel();
        let other = other_link(&target, move || notify.send(()).unwrap())
            .await
            .unwrap();
        drop(other);
        tokio::time::sleep(RECHECK * 2).await;
        assert_eq!(closed.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        node.abort();
    }

    /// Review E-57 M1 and L2: every advertiser linked through serve stays skipped,
    /// another link's end does not forget them, and a running pause is kept.
    #[test]
    fn several_linked_advertisers_stay_skipped_and_keep_their_pauses() {
        let now = Instant::now();
        let mut pauses = Cooldowns::default();
        assert!(pauses.link_ended(&key("a"), None, now));
        let (a_alive, a) = oneshot::channel();
        let (b_alive, b) = oneshot::channel();
        assert!(!pauses.finished(&key("a"), now, now, Some(a)));
        assert!(!pauses.finished(&key("b"), now, now, Some(b)));
        assert!(pauses.finished(&key("c"), now, now, None));
        assert!(pauses.connected(&key("a")) && pauses.connected(&key("b")));
        assert!(!pauses.connected(&key("c")));
        assert!(pauses.remaining(&key("a"), now).is_some());
        drop(a_alive);
        assert!(!pauses.connected(&key("a")));
        assert!(pauses.connected(&key("b")));
        drop(b_alive);
        assert!(!pauses.connected(&key("b")));
        assert!(pauses.linked.is_empty());
    }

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
