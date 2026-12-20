//! Route source backed by the persisted authorization state. The version only
//! moves when the routing-relevant content changes (keys, pins, relays,
//! invitation and pending inboxes), never on rate-limit or bookkeeping writes,
//! so hostile introductions cannot churn live subscriptions.
use super::{
    bindings::Snapshot,
    core_adapter::PeerRoute,
    publisher::Target,
    service::{BoxFuture, RouteSource},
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
