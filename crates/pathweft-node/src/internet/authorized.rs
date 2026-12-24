//! Route source backed by the persisted authorization state. The version only
//! moves when the routing-relevant content changes (keys, pins, relays,
//! invitation and pending inboxes), never on rate-limit or bookkeeping writes,
//! so hostile introductions cannot churn live subscriptions.
use super::{
    bindings::Snapshot,
    core_adapter::PeerRoute,
    publisher::Target,
    service::{BoxFuture, RouteAnswer, RouteSource},
    transport_store::TransportStore,
};
use anyhow::Result;
use pathweft_core::{NodeId, PublicKey, internet::keys};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

struct Cached {
    snapshot: Arc<Snapshot>,
    revision: u64,
    fingerprint: [u8; 32],
    version: u64,
}
pub struct StoreRoutes {
    store: TransportStore,
    cached: Mutex<Option<Cached>>,
}
impl StoreRoutes {
    pub fn new(store: TransportStore) -> Self {
        Self {
            store,
            cached: Mutex::new(None),
        }
    }
    fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.cached
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.snapshot.clone())
    }
}
fn route_key(r: &PeerRoute) -> [u8; 32] {
    keys::public_key(&r.receiving_secret).unwrap_or_default()
}
fn fingerprint(s: &Snapshot) -> [u8; 32] {
    let mut h = Sha256::new();
    for r in &s.peers {
        h.update(b"p");
        h.update(route_key(r));
        h.update(r.sender_transport_key);
        h.update(r.sender_public_key.node_id().as_bytes());
    }
    for (tag, list) in [
        (b"i", &s.invitations),
        (b"w", &s.pending),
        (b"s", &s.subscriptions),
    ] {
        for inbox in list {
            h.update(tag);
            h.update(inbox.key);
            h.update((inbox.relays.len() as u16).to_be_bytes());
            for relay in &inbox.relays {
                h.update((relay.len() as u16).to_be_bytes());
                h.update(relay.as_bytes());
            }
        }
    }
    for b in &s.bindings {
        h.update(b"b");
        h.update(b.local.capabilities.to_be_bytes());
        h.update(b.remote.capabilities.to_be_bytes());
        h.update(b.local.receiving_key);
        h.update(b.remote.receiving_key);
        for relay in &b.remote.relays {
            h.update((relay.len() as u16).to_be_bytes());
            h.update(relay.as_bytes());
        }
    }
    h.finalize().into()
}
impl RouteSource for StoreRoutes {
    fn group_route(&self, peer: NodeId, now: u64) -> RouteAnswer {
        if !self.store.internet_groups {
            return RouteAnswer::Refused;
        }
        // One lock and one revision read: the snapshot and the counter it is judged
        // against cannot come from two different moments.
        let cached = self.cached.lock().unwrap();
        let Some(c) = cached.as_ref() else {
            return RouteAnswer::Unknown;
        };
        if c.revision != self.store.revision() || now >= c.snapshot.valid_until {
            return RouteAnswer::Unknown;
        }
        if c.snapshot.bindings.iter().any(|b| {
            b.remote.identity.node_id() == peer
                && b.local.capabilities & b.remote.capabilities & 2 != 0
        }) {
            RouteAnswer::Allowed
        } else {
            RouteAnswer::Refused
        }
    }
    fn group_support(&self, peer: NodeId, now: u64) -> bool {
        self.group_route(peer, now) == RouteAnswer::Allowed
    }
    fn group_delay(&self) -> u64 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(delay) = self.store.group_delay {
            return delay;
        }
        u64::from(uuid::Uuid::new_v4().as_bytes()[0] % 16)
    }
    fn internet_groups(&self) -> bool {
        self.store.internet_groups
    }
    fn peer_lacks_groups(&self, peer: NodeId, now: u64) -> bool {
        self.cached.lock().unwrap().as_ref().is_some_and(|c| {
            c.revision == self.store.revision()
                && now < c.snapshot.valid_until
                && c.snapshot.bindings.iter().any(|b| {
                    b.remote.identity.node_id() == peer
                        && b.local.capabilities & 2 != 0
                        && b.remote.capabilities & 2 == 0
                })
        })
    }
    fn routes(&self) -> Vec<PeerRoute> {
        self.snapshot()
            .map(|s| {
                s.peers
                    .iter()
                    .map(|r| PeerRoute {
                        receiving_secret: r.receiving_secret.clone(),
                        sender_transport_key: r.sender_transport_key,
                        sender_public_key: r.sender_public_key,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    fn version(&self) -> u64 {
        self.cached
            .lock()
            .unwrap()
            .as_ref()
            .map_or(0, |c| c.version)
    }
    fn relays_for(&self, peer: NodeId) -> Option<Target> {
        let s = self.snapshot()?;
        let b = s
            .bindings
            .iter()
            .find(|b| b.remote.identity.node_id() == peer)?;
        // Seal with our current receiving key for this peer (spec: sender's
        // advertised receiving key for the recipient signs the seal).
        let r = s.peers.iter().find(|r| {
            r.sender_public_key.node_id() == peer
                && r.sender_transport_key == b.remote.receiving_key
                && route_key(r) == b.local.receiving_key
        })?;
        Some(Target {
            relays: b.remote.relays.clone(),
            recipient: b.remote.receiving_key,
            signer: r.receiving_secret.clone(),
        })
    }
    fn refresh(&self, now: u64) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let revision = self.store.revision();
            if let Some(c) = self.cached.lock().unwrap().as_ref()
                && c.revision == revision
                && now < c.snapshot.valid_until
            {
                return Ok(());
            }
            let snapshot = Arc::new(self.store.refresh_pins(now).await?);
            let revision = snapshot.revision;
            let fp = fingerprint(&snapshot);
            let mut cached = self.cached.lock().unwrap();
            let version = match cached.as_ref() {
                Some(c) if c.fingerprint == fp => c.version,
                Some(c) => c.version.wrapping_add(1),
                None => 1,
            };
            *cached = Some(Cached {
                snapshot,
                revision,
                fingerprint: fp,
                version,
            });
            Ok(())
        })
    }
    fn inboxes(&self) -> Vec<(Zeroizing<[u8; 32]>, [u8; 32])> {
        self.snapshot()
            .map(|s| {
                s.invitations
                    .iter()
                    .chain(&s.pending)
                    .map(|i| (i.secret.clone(), i.key))
                    .collect()
            })
            .unwrap_or_default()
    }
    fn inbox_relays(&self) -> Option<std::collections::BTreeMap<[u8; 32], Vec<String>>> {
        let mut allowed = std::collections::BTreeMap::new();
        if let Some(s) = self.snapshot() {
            for i in s
                .subscriptions
                .iter()
                .chain(&s.invitations)
                .chain(&s.pending)
            {
                allowed.insert(i.key, i.relays.clone());
            }
        }
        Some(allowed)
    }
    fn pins(&self) -> Vec<PublicKey> {
        let mut pins: Vec<PublicKey> = self
            .snapshot()
            .map(|s| s.bindings.iter().map(|b| b.remote.identity).collect())
            .unwrap_or_default();
        pins.sort_by_key(|p| p.node_id());
        pins.dedup_by_key(|p| p.node_id());
        pins
    }
    fn store(&self) -> Option<TransportStore> {
        Some(self.store.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::{Cached, StoreRoutes};
    use crate::internet::service::RouteAnswer;
    use crate::internet::{
        bindings::{Binding, Snapshot},
        service::RouteSource,
        transport_store::TransportStore,
    };
    use pathweft_core::{Identity, NodeId, PublicKey, internet::records::TransportDescriptor};
    use std::sync::{Arc, Mutex};

    fn descriptor(
        identity: PublicKey,
        target: NodeId,
        capabilities: u16,
        expires: u64,
    ) -> TransportDescriptor {
        TransportDescriptor {
            identity,
            target,
            mode: 0,
            generation: 1,
            sequence: 1,
            receiving_key: [0; 32],
            relays: vec![],
            capabilities,
            created: 0,
            expires,
        }
    }

    fn routes(local: u16, remote: u16, valid_until: u64) -> (StoreRoutes, NodeId) {
        let owner = Identity::generate().unwrap();
        let peer = Identity::generate().unwrap();
        let (owner_key, owner_id) = (owner.public_key(), owner.id());
        let (peer_key, peer_id) = (peer.public_key(), peer.id());
        let dir = std::env::temp_dir().join(format!("pw-authorized-{}", uuid::Uuid::new_v4()));
        let store = TransportStore::new(&dir, Arc::new(owner)).with_internet_groups(true);
        let revision = store.revision();
        let snapshot = Snapshot {
            bindings: vec![Binding {
                local: descriptor(owner_key, peer_id, local, valid_until),
                remote: descriptor(peer_key, owner_id, remote, valid_until),
            }],
            index: Default::default(),
            revision,
            valid_until,
            peers: vec![],
            subscriptions: vec![],
            invitations: vec![],
            pending: vec![],
            introduction_relays: vec![],
            importing: vec![],
            confirming: vec![],
            incomplete: vec![],
            proposed: vec![],
            stopped: vec![],
            offered: vec![],
            pending_offers: vec![],
            candidate_relays: vec![],
        };
        let cached = Cached {
            snapshot: Arc::new(snapshot),
            revision,
            fingerprint: [0; 32],
            version: 1,
        };
        (
            StoreRoutes {
                store,
                cached: Mutex::new(Some(cached)),
            },
            peer_id,
        )
    }

    fn label(local: u16, remote: u16, valid_until: u64, now: u64) -> Option<&'static str> {
        let (routes, peer) = routes(local, remote, valid_until);
        crate::internet::service::group_reach_label(
            routes.group_support(peer, now),
            routes.peer_lacks_groups(peer, now),
        )
    }

    /// The two route answers, with the cached snapshot optionally made stale.
    fn answers(local: u16, remote: u16, valid_until: u64, now: u64, stale: bool) -> (bool, bool) {
        let (routes, peer) = routes(local, remote, valid_until);
        if stale {
            routes.cached.lock().unwrap().as_mut().unwrap().revision = 999;
        }
        (
            routes.group_support(peer, now),
            routes.peer_lacks_groups(peer, now),
        )
    }

    #[test]
    fn a_real_route_source_labels_only_a_missing_bit_on_their_side() {
        // Both sides advertise bit 1.
        assert_eq!(label(2, 2, 100, 10), Some("reachable"));
        // Only theirs is missing.
        assert_eq!(label(2, 1, 100, 10), Some("needs_update"));
        // Ours is missing: never blame the other person, whatever theirs says.
        assert_eq!(label(1, 2, 100, 10), None);
        assert_eq!(label(1, 1, 100, 10), None);
    }

    #[test]
    fn an_expired_or_stale_snapshot_says_nothing_for_any_capabilities() {
        // (2, 1) matters: with both bits present `peer_lacks_groups` is false anyway, so only
        // this pair catches a missing expiry or revision check.
        for (local, remote) in [(2, 2), (2, 1)] {
            assert_eq!(
                answers(local, remote, 10, 10, false),
                (false, false),
                "expired {local}/{remote}"
            );
            assert_eq!(
                answers(local, remote, 100, 10, true),
                (false, false),
                "stale {local}/{remote}"
            );
            assert_eq!(label(local, remote, 10, 10), None);
        }
    }

    #[tokio::test]
    async fn fresh_follows_the_store_revision() {
        let owner = Identity::generate().unwrap();
        let dir = std::env::temp_dir().join(format!("pw-authorized-{}", uuid::Uuid::new_v4()));
        let store = TransportStore::new(&dir, Arc::new(owner)).with_internet_groups(true);
        store.enroll().await.unwrap();
        let routes = StoreRoutes::new(store.clone());
        let peer = Identity::generate().unwrap().id();
        routes.refresh(100).await.unwrap();
        assert_eq!(routes.group_route(peer, 100), RouteAnswer::Refused);
        // A real store write moves the revision past the cached snapshot.
        store
            .invite_create(vec!["wss://a.example.org/".into()], 3600, 100)
            .await
            .unwrap();
        assert_eq!(routes.group_route(peer, 100), RouteAnswer::Unknown);
        routes.refresh(100).await.unwrap();
        assert_eq!(routes.group_route(peer, 100), RouteAnswer::Refused);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn refresh_stores_the_revision_of_the_snapshot_it_read() {
        let owner = Identity::generate().unwrap();
        let dir = std::env::temp_dir().join(format!("pw-authorized-{}", uuid::Uuid::new_v4()));
        let store = TransportStore::new(&dir, Arc::new(owner)).with_internet_groups(true);
        store.enroll().await.unwrap();
        // This invite expires during refresh: the transaction saves that expiry
        // before building the snapshot, so the store revision moves mid-refresh.
        store
            .invite_create(vec!["wss://a.example.org/".into()], 1, 100)
            .await
            .unwrap();
        let routes = StoreRoutes::new(store.clone());
        routes.refresh(200).await.unwrap();
        assert_eq!(
            routes.group_route(Identity::generate().unwrap().id(), 200),
            RouteAnswer::Refused,
            "the cached revision must be the snapshot's own, not one read before the await"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn an_expired_snapshot_refreshes_to_a_definite_answer() {
        let owner = Identity::generate().unwrap();
        let dir = std::env::temp_dir().join(format!("pw-authorized-{}", uuid::Uuid::new_v4()));
        let store = TransportStore::new(&dir, Arc::new(owner)).with_internet_groups(true);
        store.enroll().await.unwrap();
        store
            .invite_create(vec!["wss://a.example.org/".into()], 1, 100)
            .await
            .unwrap();
        let routes = StoreRoutes::new(store.clone());
        let peer = Identity::generate().unwrap().id();
        routes.refresh(100).await.unwrap();
        // The invite expires at 101, so the cached snapshot is unknown at 200...
        assert_eq!(routes.group_route(peer, 200), RouteAnswer::Unknown);
        // ...and a refresh drops it, leaving a definite answer rather than another unknown.
        routes.refresh(200).await.unwrap();
        assert_eq!(routes.group_route(peer, 200), RouteAnswer::Refused);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
