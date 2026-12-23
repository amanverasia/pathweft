//! Rebuild routes after a policy change or at the earliest expiry.
use super::{
    core_adapter::PeerRoute,
    invites::Phase,
    transport_store::{Key, State, TransportStore},
};
use anyhow::{Result, anyhow, ensure};
use pathweft_core::{
    PublicKey,
    internet::keys::{Purpose, Secret},
};

pub struct Inbox {
    pub key: Key,
    pub secret: Secret,
    pub relays: Vec<String>,
    pub expires: u64,
}
pub struct Binding {
    pub local: pathweft_core::internet::records::TransportDescriptor,
    pub remote: pathweft_core::internet::records::TransportDescriptor,
}
pub struct Snapshot {
    pub bindings: Vec<Binding>,
    pub(super) index: std::collections::BTreeMap<Key, usize>,
    pub revision: u64,
    pub valid_until: u64,
    pub peers: Vec<PeerRoute>,
    pub subscriptions: Vec<Inbox>,
    pub invitations: Vec<Inbox>,
    pub pending: Vec<Inbox>,
    pub introduction_relays: Vec<String>,
    pub importing: Vec<PublicKey>,
    pub confirming: Vec<PublicKey>,
    pub incomplete: Vec<PublicKey>,
}
impl State {
    pub fn find_pair(&self, key: Key, now: u64) -> Result<PublicKey> {
        for (&pin, c) in &self.contacts {
            if c.blocked {
                continue;
            }
            if let Some(local) = &c.ours
                && let Ok(d) = local.live(now)
                && (d.receiving_key == key
                    || c.overlap.iter().any(|(g, end, _)| {
                        *end > now
                            && self
                                .derive(Purpose::Pairwise(pin.node_id()), *g)
                                .is_ok_and(|(_, k)| k == key)
                    }))
            {
                return Ok(pin);
            }
        }
        Err(anyhow!("inactive inbox"))
    }
}
impl TransportStore {
    pub async fn snapshot(&self, now: u64) -> Result<Snapshot> {
        self.disk(move |s| {
            let mut st = s.load()?;
            // Project expiry onto this private copy only.
            st.expire(now);
            s.build_snapshot(&st, now)
        })
        .await
    }

    /// Service maintenance only. Serialize pin installation with revocation.
    pub async fn refresh_pins(&self, now: u64) -> Result<Snapshot> {
        self.transaction(now, false, move |s, st| {
            let out = s.build_snapshot(st, now)?;
            if let Some(node) = st.node.upgrade() {
                node.replace_internet_pins(
                    out.bindings.iter().map(|b| b.remote.identity).collect(),
                );
            }
            Ok(out)
        })
        .await
    }

    fn build_snapshot(&self, st: &State, now: u64) -> Result<Snapshot> {
        let mut out = Snapshot {
            // Read before the data below. The state was loaded under this store's
            // disk permit, so no save can be in between; a save after this point
            // only makes the snapshot look older than the store, never newer.
            revision: self.revision(),
            bindings: vec![],
            index: Default::default(),
            valid_until: u64::MAX,
            peers: vec![],
            subscriptions: vec![],
            invitations: vec![],
            pending: vec![],
            introduction_relays: vec![],
            importing: vec![],
            confirming: vec![],
            incomplete: vec![],
        };
        for i in &st.invites {
            let (secret, key) = st.derive(Purpose::Invite(i.id), i.generation)?;
            ensure!(key == i.inbox, "invalid enrollment");
            let invite =
                pathweft_core::internet::records::InternetInvite::decode(&i.signed.0, now)?;
            out.invitations.push(Inbox {
                key,
                secret,
                relays: invite.relays,
                expires: i.expires,
            });
            out.valid_until = out.valid_until.min(i.expires);
        }
        for (&pin, c) in &st.contacts {
            // A blocked contact is not listed, as after `reconcile_blocks` (review E-82 L).
            if c.incomplete
                && !c.blocked
                && !st
                    .node
                    .upgrade()
                    .is_some_and(|n| n.internet_blocked(pin.node_id()))
            {
                out.incomplete.push(pin)
            }
            if c.blocked
                || st
                    .node
                    .upgrade()
                    .is_some_and(|n| n.internet_blocked(pin.node_id()) || !n.permits_internet(pin))
            {
                continue;
            }
            let Some(local) = &c.ours else { continue };
            let d = local.historical()?;
            let (secret, key) = st.derive(Purpose::Pairwise(pin.node_id()), d.generation)?;
            ensure!(key == d.receiving_key, "invalid enrollment");
            if d.expires <= now {
                continue;
            }
            if let Some(e) = st.exchanges.iter().find(|e| e.pin == pin) {
                out.valid_until = out.valid_until.min(e.expires);
                if matches!(e.phase, Phase::Reply { .. }) {
                    out.confirming.push(pin)
                }
                // Only an unanswered import listens for an approval from a
                // not-yet-bound signer. Duplicates after activation use the pair route.
                if let Phase::Import { invite, .. } = &e.phase {
                    if let Ok(i) =
                        pathweft_core::internet::records::InternetInvite::decode(&invite.0, now)
                    {
                        out.introduction_relays.extend(i.relays);
                    }
                    out.importing.push(pin);
                    out.pending.push(Inbox {
                        key,
                        secret,
                        relays: d.relays,
                        expires: e.expires.min(d.expires),
                    });
                }
            }
            if let Ok((ours, peer)) = c.current(now) {
                out.valid_until = out.valid_until.min(ours.expires).min(peer.expires);
                for (generation, end, relays) in c.overlap.iter().cloned().chain([(
                    ours.generation,
                    ours.expires,
                    ours.relays.clone(),
                )]) {
                    out.valid_until = out.valid_until.min(end);
                    let (receiving_secret, key) =
                        st.derive(Purpose::Pairwise(pin.node_id()), generation)?;
                    out.index.insert(key, out.peers.len());
                    out.subscriptions.push(Inbox {
                        key,
                        secret: receiving_secret.clone(),
                        relays,
                        expires: end.min(peer.expires),
                    });
                    out.peers.push(PeerRoute {
                        receiving_secret,
                        sender_transport_key: peer.receiving_key,
                        sender_public_key: pin,
                    });
                }
                out.bindings.push(Binding {
                    local: ours,
                    remote: peer,
                });
            }
        }
        Ok(out)
    }
    pub(super) async fn confirmed(
        &self,
        pin: PublicKey,
        key: Key,
        author: Key,
        now: u64,
    ) -> Result<()> {
        self.transaction(now, true, move |_, st| {
            ensure!(
                st.find_pair(key, now)? == pin
                    && st.contacts[&pin].current(now)?.1.receiving_key == author,
                "stale route"
            );
            st.exchanges
                .retain(|e| e.pin != pin || !matches!(e.phase, Phase::Reply { .. }));
            Ok(())
        })
        .await
    }
}
