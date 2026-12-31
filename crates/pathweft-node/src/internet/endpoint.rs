//! Durable disposition and encrypted return traffic. The Node's own inbox,
//! receipt slots and session store are the shared cross-transport replay log.
use super::{
    HORIZON,
    journal::{Delivery, IngressDispatcher, Pending, Store, digest},
    relay_pool::Generation,
    service::RouteSource,
};
use crate::node::State;
use anyhow::{Result, ensure};
use pathweft_core::Envelope;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

const PER_PEER: usize = 16;
const TOTAL: usize = 128;
const DONE: usize = 50_000;
/// Drop the oldest queued reply, optionally only one addressed to `peer`.
fn evict(q: &mut Returns, peer: Option<pathweft_core::NodeId>) {
    let oldest = q
        .packets
        .iter()
        .filter(|(_, (p, _))| peer.is_none_or(|n| p.destination == n))
        .min_by_key(|(_, (_, e))| *e)
        .map(|(id, _)| *id);
    if let Some(id) = oldest {
        q.packets.remove(&id);
    }
}
/// Bounded without refusing: one slow or silent peer evicts its own oldest
/// replies (the sender's retry recreates a receipt) and never stalls other
/// peers' ingress; finished-work markers drop oldest first.
fn bound(q: &mut Returns, peer: pathweft_core::NodeId) {
    let own = |q: &Returns| {
        q.packets
            .values()
            .filter(|(p, _)| p.destination == peer)
            .count()
    };
    while own(q) > PER_PEER {
        evict(q, Some(peer));
    }
    while q.packets.len() > TOTAL {
        evict(q, None);
    }
    // Make room for a batch in one linear pass. Break expiry ties by id.
    if q.done.len() >= DONE {
        let mut entries: Vec<_> = q.done.iter().map(|(id, &until)| (until, id)).collect();
        let remove = entries.len() - (DONE - DONE / 100);
        entries.select_nth_unstable(remove);
        let oldest: Vec<_> = entries[..remove]
            .iter()
            .map(|(_, id)| (*id).clone())
            .collect();
        for id in oldest {
            q.done.remove(&id);
        }
    }
}
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Returns {
    done: BTreeMap<String, u64>,
    #[serde(default)]
    answered: BTreeMap<String, u64>,
    #[serde(default)]
    groups: BTreeMap<Uuid, pathweft_core::NodeId>,
    pub packets: BTreeMap<Uuid, (Envelope, u64)>,
}

/// Test only: how many replies are waiting in the endpoint's return queue.
#[cfg(any(test, feature = "test-support"))]
pub async fn returns_waiting(store: &super::journal::Store) -> anyhow::Result<usize> {
    store
        .guarded("returns".into(), None, |q: &mut Returns| {
            Ok(q.packets.len())
        })
        .await
}
pub(crate) struct Endpoint {
    #[cfg(test)]
    pub fail_group_commit: std::sync::atomic::AtomicBool,
    /// Test only: runs between a route refresh and the receive it authorizes.
    #[cfg(test)]
    pub dispatch_hook: std::sync::Mutex<Option<DispatchHook>>,
    pub node: Arc<State>,
    pub store: Store,
    pub routes: Arc<dyn RouteSource>,
    pub version: u64,
    pub policy: Generation,
    pub clock: fn() -> u64,
}
#[cfg(test)]
pub type DispatchHook =
    Box<dyn Fn() -> crate::internet::service::BoxFuture<'static, Result<()>> + Send + Sync>;
impl Endpoint {
    pub fn current(&self) -> bool {
        self.policy.current() && self.routes.version() == self.version
    }
    pub async fn replies(
        &self,
        remove: Vec<Uuid>,
    ) -> Result<Vec<(Envelope, u64, Option<pathweft_core::NodeId>)>> {
        let now = (self.clock)();
        self.store
            .guarded(
                "returns".into(),
                Some(self.policy.clone()),
                move |q: &mut Returns| {
                    q.packets
                        .retain(|id, (_, until)| *until > now && !remove.contains(id));
                    q.done.retain(|_, until| *until > now);
                    q.groups.retain(|id, _| q.packets.contains_key(id));
                    Ok(q.packets
                        .values()
                        .map(|(p, e)| (p.clone(), *e, q.groups.get(&p.id).copied()))
                        .collect())
                },
            )
            .await
    }
}
impl IngressDispatcher for Endpoint {
    async fn completed(&self, p: &Pending) -> Result<bool> {
        let id = hex::encode(p.work.outer);
        let now = (self.clock)();
        self.store
            .update("returns".into(), move |q: &mut Returns| {
                Ok(q.done.get(&id).is_some_and(|&until| until > now))
            })
            .await
    }
    async fn dispatch(&self, p: &Pending) -> Result<Delivery> {
        // The verifier may have seen a newer store snapshot than this endpoint.
        // Catch up first so a new route fails as stale and is retried, not dropped.
        self.routes.refresh((self.clock)()).await?;
        if !self.current() {
            return Err(crate::node::internet::RoutesStale.into());
        }
        let packet: Envelope = serde_json::from_str(&p.work.replay)?;
        let peer = packet.source;
        if !self.routes.routes().iter().any(|r| {
            r.sender_transport_key == p.work.sender
                && self.node.internet_peer(peer) == Some(r.sender_public_key)
        }) {
            // The sender's route is gone: nothing durable was delivered.
            return Ok(Delivery::Dropped);
        }
        // A session commit is irreversible. Keep its one encrypted answer
        // across worker replacement until the return journal commits it.
        let outer = p.work.outer;
        let cached = self
            .node
            .pending_group_replies
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.0 == outer)
            .map(|r| r.1.clone());
        let replies = if let Some(reply) = cached {
            vec![reply]
        } else {
            let mut attempt = 0u8;
            let replies = loop {
                #[cfg(test)]
                {
                    let hook = self.dispatch_hook.lock().unwrap().as_ref().map(|h| h());
                    if let Some(pending) = hook {
                        pending.await?;
                    }
                }
                match self.node.receive_internet(packet.clone()).await {
                    Ok(replies) => break replies,
                    Err(err)
                        if err
                            .downcast_ref::<crate::node::internet::RoutesStale>()
                            .is_some()
                            && attempt < 2 =>
                    {
                        attempt += 1;
                        self.routes.refresh((self.clock)()).await?;
                        if !self.current() {
                            return Err(crate::node::internet::RoutesStale.into());
                        }
                    }
                    Err(err) => return Err(err),
                }
            };
            if let Some(reply) = replies.iter().find(|r| r.2.is_some()) {
                let mut pending = self.node.pending_group_replies.lock().unwrap();
                if pending.len() >= TOTAL {
                    pending.pop_front();
                }
                pending.push_back((outer, reply.clone()));
                #[cfg(test)]
                ensure!(
                    !self
                        .fail_group_commit
                        .swap(false, std::sync::atomic::Ordering::SeqCst),
                    "stale"
                );
            }
            replies
        };
        if !self.current() {
            return Err(crate::node::internet::RoutesStale.into());
        }
        let id = hex::encode(p.work.outer);
        let now = (self.clock)();
        self.store
            .guarded(
                "returns".into(),
                Some(self.policy.clone()),
                move |q: &mut Returns| {
                    // The replies sweep removes expired markers. Avoid a full scan per packet.
                    q.packets.retain(|_, (_, e)| *e > now);
                    q.answered.retain(|_, until| *until > now);
                    for (packet, receipt_for, group) in replies {
                        if let Some(message) = receipt_for {
                            let key = digest(&(peer, message))?;
                            if q.answered.contains_key(&key) {
                                continue;
                            }
                            q.answered.insert(key, now.saturating_add(60));
                        }
                        ensure!(packet.destination == peer, "reply scope");
                        if let Some(group) = group {
                            q.groups.insert(packet.id, group);
                        }
                        q.packets
                            .insert(packet.id, (packet, now.saturating_add(86400)));
                    }
                    bound(q, peer);
                    q.groups.retain(|id, _| q.packets.contains_key(id));
                    q.done.insert(id, now.saturating_add(HORIZON));
                    Ok(())
                },
            )
            .await?;
        self.node
            .pending_group_replies
            .lock()
            .unwrap()
            .retain(|r| r.0 != outer);
        Ok(Delivery::Delivered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::{Identity, Payload};

    #[test]
    fn a_silent_peer_cannot_fill_the_return_queue() {
        let me = Identity::from_seed([1; 32]).unwrap();
        let peers: Vec<_> = (2..12u8)
            .map(|n| Identity::from_seed([n; 32]).unwrap())
            .collect();
        let mut q = Returns::default();
        let push = |q: &mut Returns, to: &Identity, until: u64| {
            let p = me
                .seal(
                    to.public_key(),
                    Payload::Text {
                        sent_at_ms: 0,
                        reply: None,
                        text: "r".into(),
                    },
                )
                .unwrap();
            q.packets.insert(p.id, (p, until));
            bound(q, to.public_key().node_id());
        };
        for t in 0..40 {
            push(&mut q, &peers[0], t);
        }
        let first = peers[0].public_key().node_id();
        assert_eq!(q.packets.len(), PER_PEER);
        // The oldest replies went first.
        assert!(q.packets.values().all(|(_, e)| *e >= 40 - PER_PEER as u64));
        for (n, p) in peers.iter().enumerate().skip(1) {
            for t in 0..PER_PEER as u64 {
                push(&mut q, p, 100 * n as u64 + t);
            }
        }
        assert_eq!(q.packets.len(), TOTAL);
        // The global cap evicted the oldest peer's replies, not newcomers'.
        assert!(q.packets.values().all(|(p, _)| p.destination != first));
        for t in 0..DONE as u64 + 5 {
            q.done.insert(t.to_string(), t);
        }
        bound(&mut q, first);
        assert_eq!(q.done.len(), DONE - DONE / 100);
        assert!(q.done.values().all(|&t| t >= 505));
        assert!(!q.done.contains_key("0"));
    }
}
