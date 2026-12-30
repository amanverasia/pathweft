//! Rebuild routes after a policy change or at the earliest expiry.
use super::{
    core_adapter::PeerRoute,
    invites::Phase,
    transport_store::{Key, State, TransportStore},
};
use anyhow::{Result, anyhow, ensure};
use pathweft_core::{
    PublicKey,
    internet::keys::{self, Purpose, Secret},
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
    /// Receiving key to the peer routes listening on it. Usually one; two
    /// after an E-90 restore (the restored peer and the repair candidate).
    pub(super) index: std::collections::BTreeMap<Key, Vec<usize>>,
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
    /// Automatic setup (D-95): a relay change or offered descriptor
    /// awaiting the owner's consent, a user-stopped contact, a contact we
    /// have sent an offer to, and a contact whose offer waits here.
    pub proposed: Vec<PublicKey>,
    /// Relays named by live E-90 repair candidates (approved with their
    /// invite), so hosts connect them even beyond the first five eligible.
    pub candidate_relays: Vec<String>,
    pub stopped: Vec<PublicKey>,
    pub offered: Vec<PublicKey>,
    pub pending_offers: Vec<PublicKey>,
}
impl State {
    pub fn find_pair(&self, key: Key, now: u64) -> Result<PublicKey> {
        for (&pin, c) in &self.contacts {
            if c.blocked {
                continue;
            }
            // A live contact's pending invite import listens at its parked
            // rotated descriptor's receiving key until approval promotes it.
            if let Some(e) = self
                .exchanges
                .iter()
                .find(|e| e.pin == pin && matches!(e.phase, Phase::Import { .. }))
                && let Some(pending) = &e.pending_ours
                && let Ok(d) = pending.live(now)
                && d.receiving_key == key
            {
                return Ok(pin);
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
            proposed: vec![],
            candidate_relays: vec![],
            stopped: vec![],
            offered: vec![],
            pending_offers: vec![],
        };
        let offer_policy = self.offer_policy();
        for i in &st.invites {
            if i.closed {
                continue;
            }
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
            if st.setup_stopped(pin, &offer_policy) {
                out.stopped.push(pin);
            }
            if c.proposed.as_ref().is_some_and(|p| p.live(now).is_ok()) {
                out.proposed.push(pin);
            }
            if c.offer.is_some() {
                out.offered.push(pin);
            }
            if c.pending_offer.is_some() {
                out.pending_offers.push(pin);
            }
            let Some(local) = &c.ours else { continue };
            let d = local.historical()?;
            let (secret, key) = st.derive(Purpose::Pairwise(pin.node_id()), d.generation)?;
            ensure!(key == d.receiving_key, "invalid enrollment");
            let local_live = d.expires > now;
            if let Some(e) = st.exchanges.iter().find(|e| e.pin == pin) {
                out.valid_until = out.valid_until.min(e.ready_expires.unwrap_or(e.expires));
                if local_live && matches!(e.phase, Phase::Reply { .. }) {
                    out.confirming.push(pin)
                }
                // Only an unanswered import listens for an approval from a
                // not-yet-bound signer. Duplicates after activation use the pair route.
                // A deferred Ready Approval (ready_expires set) already arrived and stays
                // without any binding, peer route or subscription until finish_pending.
                if e.ready_expires.is_none()
                    && let Phase::Import { invite, .. } = &e.phase
                {
                    // With a parked rotated descriptor the approval inbox is
                    // the pending key (even if the older live descriptor has
                    // already expired); otherwise it requires a live `c.ours`.
                    let inbox_info = if let Some(pending) = &e.pending_ours
                        && let Ok(pd) = pending.live(now)
                    {
                        let (secret, key) =
                            st.derive(Purpose::Pairwise(pin.node_id()), pd.generation)?;
                        ensure!(key == pd.receiving_key, "invalid enrollment");
                        Some((key, secret, pd.relays, pd.expires))
                    } else if local_live {
                        Some((key, secret.clone(), d.relays.clone(), d.expires))
                    } else {
                        None
                    };
                    if let Some((key, secret, relays, expires)) = inbox_info {
                        if let Ok(i) =
                            pathweft_core::internet::records::InternetInvite::decode(&invite.0, now)
                        {
                            out.introduction_relays.extend(i.relays);
                        }
                        out.importing.push(pin);
                        out.pending.push(Inbox {
                            key,
                            secret,
                            relays,
                            expires: e.expires.min(expires),
                        });
                    }
                }
            }
            if !local_live {
                continue;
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
                    out.index.entry(key).or_default().push(out.peers.len());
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
                // E-90: while a repair candidate is pending, the peer may
                // still send under its approved new key (a late confirmation
                // or data sent before our restore). Listen for that sender
                // on our current receiving key as well; the candidate is
                // dropped at its expiry, on revoke, or when superseded.
                for cand in &c.repair_candidates {
                    if let Ok(cd) = cand.peer.live(now)
                        && cd.identity == pin
                        && cd.receiving_key != peer.receiving_key
                    {
                        for r in &cd.relays {
                            if !out.candidate_relays.contains(r) {
                                out.candidate_relays.push(r.clone());
                            }
                        }
                        out.valid_until = out.valid_until.min(cd.expires);
                        // Round 3 A: listen for this candidate on our current
                        // key and on the entry's own generation key (when
                        // still live or in overlap) -- the peer may address
                        // the descriptor that approval sent it (gA2 while we
                        // are on gA3). Dedup per (receiving key, sender key).
                        let mut gens = vec![ours.generation];
                        if let Ok(ed) = cand.ours.historical()
                            && ed.generation != ours.generation
                            && c.overlap
                                .iter()
                                .any(|(g, end, _)| *g == ed.generation && *end > now)
                        {
                            gens.push(ed.generation);
                        }
                        for generation in gens {
                            let (receiving_secret, key) =
                                st.derive(Purpose::Pairwise(pin.node_id()), generation)?;
                            let already = out.peers.iter().any(|r| {
                                r.sender_public_key == pin
                                    && r.sender_transport_key == cd.receiving_key
                                    && keys::public_key(&r.receiving_secret).is_ok_and(|k| k == key)
                            });
                            if !already {
                                out.index.entry(key).or_default().push(out.peers.len());
                                out.peers.push(PeerRoute {
                                    receiving_secret,
                                    sender_transport_key: cd.receiving_key,
                                    sender_public_key: pin,
                                });
                            }
                        }
                    }
                }
                out.bindings.push(Binding {
                    local: ours,
                    remote: peer,
                });
            }
        }
        for &pin in &offer_policy.stopped {
            if out.stopped.contains(&pin)
                || st.contacts.get(&pin).is_some_and(|c| c.blocked)
                || st
                    .node
                    .upgrade()
                    .is_some_and(|n| n.internet_blocked(pin.node_id()) || !n.permits_internet(pin))
            {
                continue;
            }
            out.stopped.push(pin);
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
            st.contacts.get_mut(&pin).unwrap().repair_candidates.clear();
            st.exchanges
                .retain(|e| e.pin != pin || !matches!(e.phase, Phase::Reply { .. }));
            Ok(())
        })
        .await
    }
    /// HIGH3a: authenticated data arrived on a repair-candidate route (the
    /// caller has verified the envelope against the pin and rechecked the
    /// route is still current). Promote exactly the stored candidate bytes
    /// for that sender key and complete the pairing, whether or not a Reply
    /// exchange is still confirming.
    pub(super) async fn promote_repair_candidate(
        &self,
        pin: PublicKey,
        author: Key,
        now: u64,
    ) -> Result<()> {
        self.transaction(now, true, move |_, st| {
            let c = st
                .contacts
                .get_mut(&pin)
                .ok_or_else(|| anyhow!("unknown pin"))?;
            ensure!(
                !c.blocked && c.authorized && c.setup_stop != Some(true),
                "candidate inactive"
            );
            let entry = c
                .repair_candidates
                .iter()
                .find(|e| e.peer.live(now).is_ok_and(|cd| cd.receiving_key == author))
                .cloned()
                .ok_or_else(|| anyhow!("no repair candidate"))?;
            let cd = entry.peer.live(now)?;
            // Already the current peer: nothing to promote.
            if c.peer.as_ref().is_some_and(|p| p.bytes == entry.peer.bytes) {
                return Ok(());
            }
            c.accept(&cd, entry.peer.bytes.clone())?;
            c.drop_repair_through(&cd);
            c.drop_proposed_through(&cd);
            c.confirm_if_ours_unchanged(&entry);
            Ok(())
        })
        .await
    }
}
