//! Live exchange with group-only peers (E-7 part 2c, step 3; decisions D-24, D-30 and D-31).
//!
//! A group-only peer is a current member of a group the node holds who is not a pinned contact.
//! The node talks to such a peer only over a Protected Link it has dialled itself, and only about
//! one exact group. Three rules keep this narrow.
//!
//! 1. **Over Protected Links only.** A personal Protected Link is anonymous. Two nodes that share
//!    a group prove who they are with a short signed *capability*, sent over the link and signed
//!    over a value unique to that link (`LinkBinding`). The receiver records, in memory and for
//!    that one link, which peer proved which group. A proof replayed on another link, or by a
//!    peer who is not the named member, fails.
//! 2. **One gate.** `scoped_authorized` answers: is this peer, right now, a current member of this
//!    group, with the owner a current member too, not blocked, not a pinned contact, not a pending
//!    or rejected replacement? It is asked before anything is queued, before each send, at each
//!    retry, when a packet arrives, and in the sweep that removes work when a scope ends.
//! 3. **Direct routes only, opt-in per peer.** The owner supplies the address for an exact group
//!    and peer (`group route`). Nothing here uses relays, mailboxes, or the personal route table.
//!    The same route is also the opt-in to *receive*: a node accepts a proof or a scoped packet
//!    from a peer only for a group and peer it has a route for (D-32).
//!
//! Group-only peers get no personal text, app text, mailbox label or contact discovery. Their
//! packets are group-scoped (`Payload::ScopedGroup`), and any other payload from them is refused.
//!
use super::*;
use crate::protected::{LinkContext, Proof, WeakLinkContext};
use pathweft_core::{ScopedGroup, ScopedGroupKind};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Live state of the group-only path that is not saved anywhere. All of it is bounded by the
/// number of live links, or by 16 groups times the 25 members of a group.
#[derive(Default)]
pub(super) struct ScopedLive {
    /// The live Protected Links, as weak references, so the sweep can clear a proof whose scope
    /// has ended. A dead entry is dropped whenever a new link is registered.
    links: Mutex<Vec<WeakLinkContext>>,
    /// Peers that proved a group to this node, with the key they proved with, since the node
    /// started. A removal notice (D-32) goes only to a peer in here.
    proved: Mutex<BTreeMap<(NodeId, NodeId), PublicKey>>,
    ready: Mutex<HashSet<(NodeId, NodeId)>>,
    /// Coalesce summaries held back by the persisted E-43 limit. No retry timer;
    /// rebuild from current membership when the peer next writes back.
    summary_deferred: Mutex<HashSet<(NodeId, NodeId)>>,
    hello_deferred: Mutex<BTreeMap<(NodeId, NodeId), String>>,
    /// The newest verified Hello waiting for each scope's existing pacing interval.
    pending_hellos: Mutex<BTreeMap<(NodeId, NodeId), ScopedHello>>,
    pub(super) removal_sweep: tokio::sync::Mutex<()>,
    removal_retries: Mutex<BTreeMap<(NodeId, NodeId), RemovalRetry>>,
    /// Tests only: fired when the sweep has selected its scoped peers, before it waits for their
    /// session locks.
    #[cfg(test)]
    pub(super) sweep_peer_selection: tokio::sync::Notify,
    /// Tests only: how many sweeps have finished (to wait out startup sweeps in tests).
    #[cfg(test)]
    pub(super) sweeps_completed: AtomicU64,
    #[cfg(test)]
    skip_removal_send: AtomicBool,
}

struct RemovalRetry {
    via: SocketAddr,
    key: PublicKey,
    binding: pathweft_core::link::LinkBinding,
    packet: Envelope,
}

struct ScopedHello {
    link: WeakLinkContext,
    envelope: Uuid,
    id: u64,
    key: [u8; 32],
}

impl State {
    /// True for a sender that is not a pinned contact but is a current member of a group this node
    /// holds. Such a sender's packets take the group-only
    /// path; anyone else is a stranger and gets the ordinary refusal. It runs on every inbound
    /// frame, so it looks at the contact map under the read guard and copies nothing.
    pub(super) fn is_scoped_sender(&self, source: &NodeId) -> bool {
        if self.public_relay {
            return false;
        }
        // Lock order: contacts, then the groups' known state (inside `group_only_key`).
        let contacts = self.contacts.read().unwrap();
        !contacts.contains_key(source)
            && self
                .groups
                .group_only_key(self.identity.id(), *source, &contacts)
                .is_some()
    }

    /// The one gate for group-only exchange. Returns the peer's exact checked identity.
    pub(super) fn scoped_authorized(&self, group: NodeId, peer: NodeId) -> Result<PublicKey> {
        ensure!(!self.public_relay, "a public relay keeps no groups");
        ensure!(!self.is_blocked(&peer), "contact is blocked");
        let contacts = self.contacts.read().unwrap();
        ensure!(
            !contacts.contains_key(&peer),
            "a pinned contact uses the contact path"
        );
        self.groups
            .scoped_peer(group, self.identity.id(), peer, &contacts)
            .context("peer is not an authorised member of this group")
    }

    /// Owner command: where to reach `peer` for `group`. The pair must already be eligible.
    pub(super) fn set_scoped_route(
        &self,
        group: NodeId,
        peer: NodeId,
        via: SocketAddr,
    ) -> Result<Value> {
        self.scoped_routes.set(group, peer, via, || {
            self.scoped_authorized(group, peer).map(|_| ())
        })?;
        self.group_network.announce(peer, group);
        self.hello_wake.notify_one();
        self.outbox_wake.notify_one();
        self.groupmsg.catchup_wake.notify_one();
        self.poke_group_message_rows(group, peer);
        Ok(json!({"group":group,"peer":peer,"via":via}))
    }

    pub(super) fn clear_scoped_route(&self, group: NodeId, peer: NodeId) -> Result<Value> {
        let removed = self.scoped_routes.remove(|g, p| (g, p) == (group, peer))?;
        // The route is the owner's opt-in: with it gone nothing more goes out, what was learned
        // about this member is forgotten, and its sealed packets give their places back.
        self.groupmsg.forget_scoped_support(group, peer);
        self.release_scoped_packets(group, peer);
        self.groupmsg.catchup_wake.notify_one();
        Ok(json!({"group":group,"peer":peer,"removed":!removed.is_empty()}))
    }

    pub(super) fn restore_scoped_routes(&self) -> Result<()> {
        self.scoped_routes
            .remove(|group, peer| self.scoped_authorized(group, peer).is_err())?;
        for (group, peer) in self.scoped_routes.pairs() {
            self.group_network.announce(peer, group);
        }
        Ok(())
    }

    pub(super) fn scoped_status(&self) -> Value {
        let pairs = self.scoped_routes.pairs();
        let routes = pairs.len();
        let exchange = if routes == 0 {
            // Receiving is opt-in per peer through `group route`, so with no route the node
            // accepts nothing from a group-only peer.
            "no_routes"
        } else {
            "enabled"
        };
        let forward_secrecy = routes > 0
            && self.sessions.as_ref().is_some_and(|store| {
                pairs
                    .into_iter()
                    .all(|(group, peer)| store.group_established(peer, group))
            });
        json!({
            "exchange": exchange,
            "routes": routes,
            "sent": self.scoped_sent.load(Ordering::Relaxed),
            "received": self.scoped_received.load(Ordering::Relaxed),
            "proofs_accepted": self.scoped_proofs.load(Ordering::Relaxed),
            "forward_secrecy": forward_secrecy,
            "protection": "Membership events, summaries and receipts use the group ratchet after the handshake",
        })
    }

    pub(super) async fn scoped_route_status(&self, group: NodeId, peer: NodeId) -> Result<Value> {
        self.scoped_authorized(group, peer)?;
        let mut established = false;
        let mut restart = None;
        if let Some(store) = &self.sessions {
            let guard = store.lock_group(peer, group).await?;
            self.scoped_authorized(group, peer)?;
            restart = store.restart_request_time_locked(&guard)?;
            established = store.group_established(peer, group);
        }
        Ok(
            json!({"group":group,"peer":peer,"routed":self.has_scoped_route(group, peer),
            "forward_secrecy":established,"restart_received_ms":restart}),
        )
    }

    pub(super) async fn decide_group_restart(
        &self,
        group: NodeId,
        peer: NodeId,
        received_ms: u64,
        approve: bool,
    ) -> Result<Value> {
        let store = self
            .sessions
            .as_ref()
            .context("forward secrecy is not enabled")?;
        self.scoped_authorized(group, peer)?;
        let guard = store.lock_group(peer, group).await?;
        self.scoped_authorized(group, peer)?;
        if approve {
            store.approve_restart_locked(&guard, received_ms)?;
        } else {
            store.reject_restart_locked(&guard, received_ms)?;
        }
        let decision = json!({"group":group,"peer":peer,"approved":approve});
        self.emit("group_restart_decided", decision.clone());
        self.poke_group_message_rows(group, peer);
        Ok(decision)
    }

    pub(super) fn has_scoped_route(&self, group: NodeId, peer: NodeId) -> bool {
        self.scoped_route(group, peer).is_some()
    }

    /// Does a live link hold `peer`'s proof of `group` right now? Memory only. A group-only copy is sealed only for a member that has: the member opted in with a
    /// route and dialled this node, so it can accept the copy and answer it.
    pub(super) fn scoped_proven(&self, group: NodeId, peer: NodeId) -> bool {
        // The live links, not the remembered pair: the record in `proved` outlives its link
        // (the D-33 removal notices still read it), but a closed link is no proof for delivery.
        let Ok(key) = self.scoped_authorized(group, peer) else {
            return false;
        };
        self.live_links().iter().any(|link| {
            link.proven(group) == Some(key)
                && link
                    .proofs()
                    .iter()
                    .any(|(g, p, _)| (*g, *p) == (group, peer))
        })
    }

    /// The address for `peer` in `group`: the owner's route. Checked again at use.
    pub(super) fn scoped_route(&self, group: NodeId, peer: NodeId) -> Option<SocketAddr> {
        self.scoped_routes.get(group, peer)
    }

    // ---- links ---------------------------------------------------------------------------

    /// Remember a live link's context, so the sweep can clear a proof whose scope has ended.
    /// Dead links drop out of the list each time one is added, so it holds at most the live
    /// links, which the existing link limits already bound.
    pub(crate) fn register_link(&self, context: &LinkContext) {
        let mut links = self.scoped_live.links.lock().unwrap();
        links.retain(|link| link.upgrade().is_some());
        links.push(context.downgrade());
        drop(links);
        // When this link goes, the pairs it had proven are noted, and the group message worker
        // gives back the sealed copies of a pair that has no live proof left.
        let lost = Arc::clone(&self.groupmsg.proof_lost);
        let wake = Arc::clone(&self.groupmsg.wake);
        let catchup_wake = Arc::clone(&self.groupmsg.catchup_wake);
        context.on_close(Arc::new(move |pairs| {
            lost.lock().unwrap().extend(pairs);
            wake.notify_one();
            catchup_wake.notify_one();
        }));
    }

    fn live_links(&self) -> Vec<LinkContext> {
        self.scoped_live
            .links
            .lock()
            .unwrap()
            .iter()
            .filter_map(WeakLinkContext::upgrade)
            .collect()
    }

    /// How many live links hold a proof of `peer` for `group`.
    #[cfg(test)]
    pub(super) fn held_proofs(&self, group: NodeId, peer: NodeId) -> usize {
        self.live_links()
            .iter()
            .filter(|link| {
                link.proofs()
                    .iter()
                    .any(|(g, p, _)| (*g, *p) == (group, peer))
            })
            .count()
    }

    /// Drop the proof of `peer` for `group` on every live link.
    fn clear_link_proofs(&self, group: NodeId, peer: NodeId) {
        for link in self.live_links() {
            link.clear_proof(group, peer);
        }
    }

    /// Drop every proof on a live link whose scope has ended, so a replacement key of the same
    /// member can prove the group on that link instead of meeting the old key's record.
    fn sweep_link_proofs(&self) {
        let owner = self.identity.id();
        for link in self.live_links() {
            for (group, peer, key) in link.proofs() {
                let scoped = self.scoped_authorized(group, peer).ok() == Some(key);
                let contact = self.group_exchange_contact(group, peer).ok() == Some(key)
                    && self.groups.is_current_member(group, owner, peer);
                if !scoped && !contact {
                    link.clear_proof(group, peer);
                }
            }
        }
        let proved: Vec<(NodeId, NodeId)> = self
            .scoped_live
            .proved
            .lock()
            .unwrap()
            .keys()
            .copied()
            .collect();
        for (group, peer) in proved {
            if self.scoped_authorized(group, peer).is_err() {
                self.scoped_live
                    .ready
                    .lock()
                    .unwrap()
                    .remove(&(group, peer));
                self.scoped_live
                    .proved
                    .lock()
                    .unwrap()
                    .remove(&(group, peer));
            }
        }
    }

    // ---- sending -------------------------------------------------------------------------

    /// Seal `payload` inside a signed group-scoped packet for `peer`. Not saved anywhere.
    pub(super) fn scoped_packet(
        &self,
        group: NodeId,
        peer: NodeId,
        kind: ScopedGroupKind,
        payload: &Payload,
    ) -> Result<Envelope> {
        let key = self.scoped_authorized(group, peer)?;
        self.scoped_packet_to(group, key, kind, payload)
    }

    pub(super) fn scoped_packet_to(
        &self,
        group: NodeId,
        key: PublicKey,
        kind: ScopedGroupKind,
        payload: &Payload,
    ) -> Result<Envelope> {
        let body = serde_json::to_vec(payload)?;
        let scoped = ScopedGroup::sign(&self.identity, key, group, kind, &body)?;
        Ok(self.identity.seal(key, Payload::ScopedGroup(scoped))?)
    }

    /// Send this node's own capability for `group` to the member with `key` over `handle`.
    ///
    /// It goes out ahead of every packet it covers, not once per link. Nothing on the wire tells
    /// the sender that a peer refused a proof (its gate may have said no while a log was behind,
    /// a key decision was open or a sweep ran), and a proof remembered per group would also be
    /// wrong after a route moves to another peer at the same address. A repeat is cheap: the
    /// receiver acts on a proof only the first time and ignores the rest.
    pub(in crate::node) async fn offer_capability(
        &self,
        handle: &OutboundHandle,
        group: NodeId,
        key: PublicKey,
    ) -> Result<()> {
        let proof = ScopedGroup::sign_on_link(
            &self.identity,
            key,
            group,
            ScopedGroupKind::Capability,
            b"",
            handle.context().binding(),
        )?;
        let mut packet = self.identity.seal(key, Payload::ScopedGroup(proof))?;
        packet.remaining_hops = 0;
        handle.send_frame(serde_json::to_vec(&packet)?).await
    }

    /// Dial the owner's route for this group and peer and put this node's capability for the
    /// group on that exact link. Frames on one link keep their order, so the proof arrives before
    /// the packet it covers. Returns the link handle.
    pub(super) async fn scoped_link(
        &self,
        group: NodeId,
        peer: NodeId,
    ) -> Result<(SocketAddr, OutboundHandle)> {
        let key = self.scoped_authorized(group, peer)?;
        let via = self
            .scoped_route(group, peer)
            .context("no group route for this peer")?;
        // The link is anonymous, so no expected peer: only the sealed packets name the peer.
        // A dial that waited for the pool's dial lock is checked again before it connects: the
        // route may have been cleared, or the member blocked or removed, while it waited.
        let still_allowed = || {
            self.scoped_authorized(group, peer).ok() == Some(key)
                && self.scoped_route(group, peer) == Some(via)
        };
        let handle = timeout(
            IO_TIMEOUT,
            self.links.ensure_hop_if(via, None, &still_allowed),
        )
        .await
        .context("group link timed out")??;
        ensure!(
            self.scoped_authorized(group, peer)? == key,
            "group key changed"
        );
        ensure!(
            self.scoped_route(group, peer) == Some(via),
            "group route changed"
        );
        self.offer_capability(&handle, group, key).await?;
        #[cfg(test)]
        self.group_network.proof_offers.lock().unwrap().push((
            group,
            peer,
            *handle.context().binding(),
        ));
        Ok((via, handle))
    }

    /// Write one already-sealed scoped packet on `handle`. `written` is set just before the first
    /// byte can leave, so a failure seen while it is false proves nothing left the node.
    pub(super) async fn scoped_write(
        &self,
        link: &(SocketAddr, OutboundHandle),
        group: NodeId,
        peer: NodeId,
        packet: &Envelope,
        written: Option<&AtomicBool>,
    ) -> Result<()> {
        self.scoped_authorized(group, peer)?;
        let (via, handle) = link;
        ensure!(
            self.scoped_route(group, peer) == Some(*via),
            "group route changed"
        );
        let mut packet = packet.clone();
        packet.remaining_hops = 0;
        let bytes = serde_json::to_vec(&packet)?;
        if let Some(written) = written {
            written.store(true, Ordering::SeqCst);
        }
        handle.send_frame(bytes).await?;
        self.emit(
            "originated",
            json!({"message_id":packet.id,"source":packet.source,"destination":packet.destination,
                "remaining_hops":0,"group":group}),
        );
        Ok(())
    }

    /// Send one already-sealed scoped packet over a proven link (one link lookup, one proof).
    pub(super) async fn scoped_transmit(
        &self,
        group: NodeId,
        peer: NodeId,
        packet: &Envelope,
        written: Option<&AtomicBool>,
    ) -> Result<()> {
        let handle = self.scoped_link(group, peer).await?;
        self.scoped_write(&handle, group, peer, packet, written)
            .await
    }

    pub(super) fn scoped_secure_packet(
        &self,
        group: NodeId,
        key: PublicKey,
        sealed: crate::sessions::Sealed,
    ) -> Result<Envelope> {
        self.scoped_packet_to(
            group,
            key,
            ScopedGroupKind::Secure,
            &Payload::secure(&sealed.header, &sealed.ciphertext),
        )
    }

    /// Prefer an active ratchet, or start one with the key from a verified scoped Hello.
    async fn protect_scoped(
        &self,
        group: NodeId,
        peer: NodeId,
        id: Uuid,
        payload: &Payload,
    ) -> Result<Option<Envelope>> {
        let inner = match payload {
            Payload::Receipt { message_id } => Inner::Receipt {
                message_id: *message_id,
            },
            Payload::ReceiptRequest { message_id } => Inner::ReceiptRequest {
                message_id: *message_id,
            },
            Payload::GroupEvents { group_id, .. } | Payload::GroupHave { group_id, .. }
                if *group_id == group =>
            {
                Inner::from_payload(id, payload).context("no group ratchet payload")?
            }
            _ => bail!("payload is outside the group scope"),
        };
        let Some(store) = &self.sessions else {
            return Ok(None);
        };
        let guard = store.lock_group(peer, group).await?;
        let key = self.scoped_authorized(group, peer)?;
        ensure!(
            self.has_scoped_route(group, peer),
            "no group route for this peer"
        );
        if store.active_summary_locked(&guard)?.is_none() {
            let Some(hello) = store.peer_hello_locked(&guard)? else {
                ensure!(
                    !store.peer_secure_seen_locked(&guard)?,
                    "waiting for a new group hello"
                );
                return Ok(None);
            };
            let session = ratchet::start_group_session(
                &self.identity,
                key,
                group,
                Some(hello),
                *random_secret(),
                *random_secret(),
            )
            .map_err(|error| anyhow::anyhow!("could not start group session: {}", error.name()))?;
            let init = session
                .init()
                .context("new group session has no first flight")?;
            if let Err(error) = store.begin_session_initiator_locked(
                &guard,
                &session,
                FirstFlight::Hello,
                init.ek_pub,
                self.session_now_ms()?,
            ) {
                if matches!(
                    error.downcast_ref::<SessionError>(),
                    Some(SessionError::TooManySessions)
                ) && !store.peer_secure_seen_locked(&guard)?
                {
                    return Ok(None);
                }
                return Err(error);
            }
        }
        let bytes = inner.to_bytes()?;
        let sealed = if matches!(payload, Payload::GroupHave { .. }) {
            let result = store.encrypt_scoped_summary_locked(&guard, &bytes);
            let mut deferred = self.scoped_live.summary_deferred.lock().unwrap();
            if result.as_ref().is_err_and(|error| {
                error.downcast_ref::<SessionError>() == Some(&SessionError::SummaryExhausted)
            }) {
                deferred.insert((group, peer));
            } else if result.is_ok() {
                deferred.remove(&(group, peer));
            }
            result?
        } else {
            store.encrypt_locked(&guard, &bytes)?
        };
        Ok(Some(self.scoped_secure_packet(group, key, sealed)?))
    }

    /// Send a control payload (a summary, a receipt) now, with no outbox row.
    pub(super) async fn scoped_control(
        &self,
        group: NodeId,
        peer: NodeId,
        kind: ScopedGroupKind,
        payload: Payload,
    ) -> Result<()> {
        let link = self.scoped_link(group, peer).await?;
        let packet = if let Some(packet) = self
            .protect_scoped(group, peer, Uuid::new_v4(), &payload)
            .await?
        {
            packet
        } else {
            self.scoped_packet(group, peer, kind, &payload)?
        };
        if kind == ScopedGroupKind::Have && self.sessions.is_some() {
            self.scoped_live.ready.lock().unwrap().insert((group, peer));
            self.hello_wake.notify_one();
        }
        self.scoped_write(&link, group, peer, &packet, None).await?;
        self.scoped_sent.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    async fn scoped_entry_packet(
        &self,
        group: NodeId,
        peer: NodeId,
        packet: &Envelope,
    ) -> Result<Envelope> {
        let key = self.scoped_authorized(group, peer)?;
        let Payload::ScopedGroup(scoped) = self.identity.open_sent(key, packet)? else {
            bail!("expected a saved scoped group packet");
        };
        ensure!(
            scoped.group() == group,
            "saved group packet has the wrong scope"
        );
        let payload = scoped
            .verify_payload(self.identity.public_key(), peer)?
            .context("missing scoped group body")?;
        Ok(self
            .protect_scoped(group, peer, packet.id, &payload)
            .await?
            .unwrap_or_else(|| packet.clone()))
    }

    pub(super) fn next_scoped_hello(&self) -> Option<Instant> {
        self.scoped_live
            .pending_hellos
            .lock()
            .unwrap()
            .keys()
            .map(|&(group, peer)| self.group_network.hello_answer_at(peer, group))
            .min()
    }

    pub(super) async fn drive_scoped_hellos(&self, now: u64) {
        let Some(store) = &self.sessions else {
            return;
        };
        let pending: Vec<_> = self
            .scoped_live
            .pending_hellos
            .lock()
            .unwrap()
            .keys()
            .copied()
            .collect();
        for (group, peer) in pending {
            let _ = self.handle_scoped_hello(store, group, peer, None).await;
        }
        let pairs: Vec<_> = self
            .scoped_live
            .ready
            .lock()
            .unwrap()
            .iter()
            .copied()
            .collect();
        for (group, peer) in pairs {
            if !self.has_scoped_route(group, peer)
                || self.scoped_authorized(group, peer).is_err()
                || !self
                    .scoped_live
                    .proved
                    .lock()
                    .unwrap()
                    .contains_key(&(group, peer))
            {
                continue;
            }
            let reason = self
                .drive_scoped_hello(store, group, peer, now)
                .await
                .err()
                .map(|error| error.to_string());
            let previous = {
                let mut deferred = self.scoped_live.hello_deferred.lock().unwrap();
                if let Some(reason) = &reason {
                    deferred.insert((group, peer), reason.clone())
                } else {
                    deferred.remove(&(group, peer))
                }
            };
            if let Some(reason) = reason.filter(|reason| previous.as_ref() != Some(reason)) {
                self.emit(
                    "group_session_deferred",
                    json!({"group":group,"peer":peer,"reason":reason}),
                );
            }
        }
    }

    async fn handle_scoped_hello(
        &self,
        store: &SessionStore,
        group: NodeId,
        peer: NodeId,
        incoming: Option<ScopedHello>,
    ) -> Result<()> {
        let guard = store.lock_group(peer, group).await?;
        let pair = (group, peer);
        let received_now = incoming.is_some();
        let queued = self
            .scoped_live
            .pending_hellos
            .lock()
            .unwrap()
            .remove(&pair);
        let hello = match (incoming, queued) {
            (Some(fresh), Some(old))
                if old.id > fresh.id
                    && old
                        .link
                        .upgrade()
                        .is_some_and(|link| link.proven(group).is_some()) =>
            {
                old
            }
            (Some(fresh), _) => fresh,
            (None, Some(old)) => old,
            (None, None) => return Ok(()),
        };
        let authorized = self.scoped_authorized(group, peer).ok();
        if authorized.is_none()
            || !self.has_scoped_route(group, peer)
            || hello.link.upgrade().and_then(|link| link.proven(group)) != authorized
        {
            self.group_network.drop("authorization_changed");
            return Ok(());
        }
        let now = self.session_now_ms()?;
        if !store.scope_exists_locked(&guard)?
            && (!self.scoped_live.ready.lock().unwrap().contains(&pair)
                || store.issue_hello_locked(&guard, now)?.is_none())
        {
            self.group_network.drop("group_hello_not_offered");
            return Ok(());
        }
        if !self.group_network.hello_answer_due(peer, group) {
            self.scoped_live
                .pending_hellos
                .lock()
                .unwrap()
                .insert(pair, hello);
            if received_now {
                self.group_network.drop("group_hello_paced");
                self.hello_wake.notify_one();
            }
            return Ok(());
        }
        let changed =
            store.record_peer_hello_locked(&guard, hello.id, hello.key, hello.envelope, now)?;
        drop(guard);
        if changed {
            self.group_network.announce(peer, group);
            self.outbox_wake.notify_one();
            // A waiting group message copy was only missing this Hello.
            self.poke_group_message_rows(group, peer);
        }
        let ack = self.scoped_packet(
            group,
            peer,
            ScopedGroupKind::Receipt,
            &Payload::Receipt {
                message_id: hello.envelope,
            },
        )?;
        let _ = self.scoped_transmit(group, peer, &ack, None).await;
        Ok(())
    }

    async fn drive_scoped_hello(
        &self,
        store: &SessionStore,
        group: NodeId,
        peer: NodeId,
        now: u64,
    ) -> Result<()> {
        let guard = store.lock_group(peer, group).await?;
        self.scoped_authorized(group, peer)?;
        ensure!(
            self.has_scoped_route(group, peer),
            "no group route for this peer"
        );
        if let Some(record) = store.ack_due_record_locked(&guard)?
            && let Some(sealed) =
                store.mint_session_ack_locked(&guard, record, &Inner::SessionAck {}.to_bytes()?)?
        {
            let key = self.scoped_authorized(group, peer)?;
            let ack = self.scoped_secure_packet(group, key, sealed)?;
            std::mem::drop(guard);
            return self.scoped_transmit(group, peer, &ack, None).await;
        }
        let (id, hk_public) = if let Some(key) = store
            .list_locked(&guard)?
            .and_then(|scope| scope.keys.into_iter().last())
        {
            if key.acked
                || key
                    .last_queued_ms
                    .is_some_and(|last| now.saturating_sub(last) < HELLO_REQUEUE_MS)
            {
                return Ok(());
            }
            (key.id, key.hk_public)
        } else {
            let Some(issue) = store.issue_hello_locked(&guard, self.session_now_ms()?)? else {
                return Err(SessionError::TooManySessions.into());
            };
            (issue.id, issue.hk_public)
        };
        let packet = self.scoped_packet(
            group,
            peer,
            ScopedGroupKind::Hello,
            &Payload::Hello { id, hk_public },
        )?;
        std::mem::drop(guard);
        let link = self.scoped_link(group, peer).await?;
        let guard = store.lock_group(peer, group).await?;
        self.scoped_authorized(group, peer)?;
        if !store.note_hello_queued_locked(&guard, id, packet.id, now)? {
            return Ok(());
        }
        std::mem::drop(guard);
        self.scoped_write(&link, group, peer, &packet, None).await
    }

    /// Queue one signed, sealed group copy for a group-only peer. It keeps the same reserves as a
    /// contact's group copy: at most four live copies for the peer across all groups, and the last
    /// 32 outbox slots stay free.
    pub(super) async fn queue_scoped_group(&self, peer: NodeId, payload: Payload) -> Result<Uuid> {
        let group = groupnet::group_id(&payload).context("group payload required")?;
        self.scoped_authorized(group, peer)?;
        let kind = match payload {
            Payload::GroupEvents { .. } => ScopedGroupKind::Events,
            Payload::GroupHave { .. } => ScopedGroupKind::Have,
            _ => bail!("group payload required"),
        };
        let packet = self.scoped_packet(group, peer, kind, &payload)?;
        let id = packet.id;
        let summary = {
            // Same lock order as the contact path: blocks, then contacts, then the outbox.
            let blocks = self.blocks.lock().unwrap();
            let contacts = self.contacts.read().unwrap();
            ensure!(!blocks.contains(&peer), "contact is blocked");
            ensure!(
                !contacts.contains_key(&peer)
                    && self
                        .groups
                        .scoped_peer(group, self.identity.id(), peer, &contacts)
                        .is_some(),
                "peer is not an authorised member of this group"
            );
            let now = outbox::now_ms()?;
            let mut outbox = self.outbox.lock().unwrap();
            outbox.sweep_group_entries(now)?;
            outbox.enqueue_scoped_group(packet, group, now, GROUP_RESERVE_SLOTS)?
        };
        self.emit("queued", summary);
        self.outbox_wake.notify_one();
        Ok(id)
    }

    /// One outbox row of a group scope (E-7 part 2c, step 3). Authorisation is checked first; a
    /// row whose scope has ended is cancelled and never sent. A row with no route or no link waits
    /// and says why (`group_link_unavailable`). A row that was sent but not receipted goes out
    /// again as the same sealed packet; the receiver recognises it by its envelope ID.
    pub(super) async fn process_scoped_entry(&self, entry: outbox::Entry, now: u64) -> Result<()> {
        let id = entry.packet.id;
        let peer = entry.packet.destination;
        let Some(group) = entry.group_scope else {
            return Ok(());
        };
        let unconfirmed = entry.state == DeliveryState::Unconfirmed;
        if self.scoped_authorized(group, peer).is_err() {
            let _scope = self.scoped_live.removal_sweep.lock().await;
            if self.scoped_authorized(group, peer).is_ok() {
                return Ok(());
            }
            self.outbox.lock().unwrap().cancel_scope(peer, group, now)?;
            if self
                .scoped_routes
                .remove(|g, p| (g, p) == (group, peer) && self.scoped_authorized(g, p).is_err())
                .is_err()
            {
                self.emit("group_routes_error", json!({}));
            }
            self.scoped_scope_ended(peer, group).await;
            return Ok(());
        }
        let wait = |failure: Failure| -> Result<()> {
            let mut outbox = self.outbox.lock().unwrap();
            if unconfirmed {
                outbox.redelivery_attempt(id, now, Some(failure))?;
                Ok(())
            } else {
                outbox.attempt(id, now, Some(failure))
            }
        };
        if self.scoped_route(group, peer).is_none() {
            return wait(Failure::GroupLinkUnavailable);
        }
        if unconfirmed {
            if !self
                .outbox
                .lock()
                .unwrap()
                .redelivery_attempt(id, now, None)?
            {
                return Ok(());
            }
            let Ok(link) = self.scoped_link(group, peer).await else {
                self.outbox.lock().unwrap().redelivery_failed(id)?;
                return Ok(());
            };
            // E-38 (D-48): the round is counted here, after the link is up and before it spends
            // ratchet steps, and the next one waits for the schedule. A row that had all its
            // rounds sends nothing. The clock is read again: the link setup may have taken a
            // while, and a row that expired meanwhile must not get a round.
            if !self
                .outbox
                .lock()
                .unwrap()
                .scoped_round(id, outbox::now_ms()?)?
            {
                return Ok(());
            }
            let query = self
                .protect_scoped(group, peer, id, &Payload::ReceiptRequest { message_id: id })
                .await?;
            if let Some(query) = query {
                let _ = self.scoped_write(&link, group, peer, &query, None).await;
                let key = self.scoped_authorized(group, peer)?;
                if self.offer_capability(&link.1, group, key).await.is_err() {
                    self.outbox.lock().unwrap().redelivery_failed(id)?;
                    return Ok(());
                }
            }
            let packet = self.scoped_entry_packet(group, peer, &entry.packet).await?;
            if self
                .scoped_write(&link, group, peer, &packet, None)
                .await
                .is_err()
            {
                self.outbox.lock().unwrap().redelivery_failed(id)?;
            } else {
                self.scoped_sent.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(());
        }
        self.outbox.lock().unwrap().attempt(id, now, None)?;
        // One link, one proof: everything that can fail before a byte is written happens here,
        // while the row is still queued.
        let Ok(handle) = self.scoped_link(group, peer).await else {
            return self
                .outbox
                .lock()
                .unwrap()
                .note_failure(id, Failure::GroupLinkUnavailable);
        };
        if self.scoped_authorized(group, peer).is_err() {
            self.outbox.lock().unwrap().cancel_scope(peer, group, now)?;
            return Ok(());
        }
        if !self
            .outbox
            .lock()
            .unwrap()
            .begin_transmission(id, outbox::now_ms()?)?
        {
            return Ok(());
        }
        let packet = match self.scoped_entry_packet(group, peer, &entry.packet).await {
            Ok(packet) => packet,
            Err(_) => {
                self.outbox
                    .lock()
                    .unwrap()
                    .unwritten(id, Failure::GroupLinkUnavailable)?;
                return Ok(());
            }
        };
        let written = AtomicBool::new(false);
        match self
            .scoped_write(&handle, group, peer, &packet, Some(&written))
            .await
        {
            Ok(()) => {
                self.scoped_sent.fetch_add(1, Ordering::Relaxed);
                self.group_network.sent.fetch_add(1, Ordering::Relaxed);
            }
            // Something may have left the node: the receiver may hold it, so wait for a receipt.
            Err(_) if written.load(Ordering::SeqCst) => {
                self.outbox
                    .lock()
                    .unwrap()
                    .unconfirmed(id, Failure::WriteFailed)?;
            }
            // Nothing left the node: the row goes back to the queue, as if it had not started,
            // but the ratchet step its seal spent is charged as a round (E-38, D-48).
            Err(_) => {
                self.outbox.lock().unwrap().unwritten_after_scoped_seal(
                    id,
                    Failure::GroupLinkUnavailable,
                    outbox::now_ms()?,
                )?;
            }
        }
        Ok(())
    }

    /// A scope has ended for `peer` in `group` (removal, block, a rejected replacement, a group
    /// forgotten): drop its exchange state and its proof on every live link. The caller
    /// handles route removal and outbox cancellation.
    pub(super) async fn scoped_scope_ended(&self, peer: NodeId, group: NodeId) {
        self.scoped_live
            .summary_deferred
            .lock()
            .unwrap()
            .remove(&(group, peer));
        self.scoped_live
            .ready
            .lock()
            .unwrap()
            .remove(&(group, peer));
        self.scoped_live
            .hello_deferred
            .lock()
            .unwrap()
            .remove(&(group, peer));
        self.scoped_live
            .pending_hellos
            .lock()
            .unwrap()
            .remove(&(group, peer));
        self.group_network.forget_peer_group(peer, group);
        self.clear_link_proofs(group, peer);
        self.scoped_live
            .proved
            .lock()
            .unwrap()
            .remove(&(group, peer));
        if let Some(store) = &self.sessions
            && store.scoped_peers().contains(&peer)
        {
            let result = async {
                let guard = store.lock(peer).await?;
                store.retain_group_scopes_locked(&guard, |scope| {
                    scope != group || self.scoped_authorized(scope, peer).is_ok()
                })
            }
            .await;
            if result.is_err() {
                self.emit("sessions_error", json!({"contact":peer,"group":group}));
            }
        }
    }

    /// Cancel everything of a scope whose authorisation has ended. Runs at start and whenever a
    /// block, a group change or a key decision may have ended one, and on the periodic tick.
    pub(super) async fn sweep_scopes(&self) {
        let _scope = self.scoped_live.removal_sweep.lock().await;
        let now = outbox::now_ms().unwrap_or_default();
        self.sweep_removal_notices();
        let pairs = self.outbox.lock().unwrap().scoped_pairs();
        for (peer, group) in pairs {
            if self.scoped_authorized(group, peer).is_err() {
                let _ = self.outbox.lock().unwrap().cancel_scope(peer, group, now);
                self.scoped_scope_ended(peer, group).await;
            }
        }
        match self
            .scoped_routes
            .remove(|group, peer| self.scoped_authorized(group, peer).is_err())
        {
            Ok(ended) => {
                for (group, peer) in ended {
                    self.scoped_scope_ended(peer, group).await;
                }
            }
            Err(_) => self.emit("group_routes_error", json!({})),
        }
        if let Some(store) = self
            .sessions
            .as_ref()
            .or(self.disabled_session_store.as_ref())
        {
            let peers = store.scoped_peers();
            #[cfg(test)]
            self.scoped_live.sweep_peer_selection.notify_waiters();
            for peer in peers {
                let result = async {
                    let guard = store.lock(peer).await?;
                    store.retain_group_scopes_locked(&guard, |group| {
                        self.scoped_authorized(group, peer).is_ok()
                    })
                }
                .await;
                if result.is_err() {
                    self.emit("sessions_error", json!({"contact":peer}));
                }
            }
        }
        self.sweep_link_proofs();
        // The group message rows of a member whose scope ended end now, with the reason.
        self.sweep_group_message_rows();
        #[cfg(test)]
        self.scoped_live
            .sweeps_completed
            .fetch_add(1, Ordering::Relaxed);
    }

    // ---- the removal notice (D-32) -------------------------------------------------------

    /// Snapshot the proved routes for this removal only, before the sweep clears them.
    pub(super) fn removal_notice_routes(
        &self,
        group: NodeId,
        removed: &[NodeId],
    ) -> BTreeMap<NodeId, (SocketAddr, PublicKey)> {
        if self.public_relay {
            return BTreeMap::new();
        }
        let proved = self.scoped_live.proved.lock().unwrap();
        removed
            .iter()
            .filter_map(|&peer| {
                if self.contact(&peer).is_some() || self.is_blocked(&peer) {
                    return None;
                }
                let key = *proved.get(&(group, peer))?;
                let via = self.scoped_route(group, peer)?;
                Some((peer, (via, key)))
            })
            .collect()
    }

    /// The one-minute tick takes ownership of retries. No retry enters this map again.
    pub(super) async fn retry_removal_notices(&self) {
        let planned = std::mem::take(&mut *self.scoped_live.removal_retries.lock().unwrap());
        for ((group, peer), retry) in planned {
            let sent = async {
                self.check_removal_retry(group, peer, retry.via)?;
                let handle = self.links.live_hop(retry.via).context("no open link")?;
                ensure!(
                    *handle.context().binding() == retry.binding,
                    "removal notice link changed"
                );
                self.offer_capability(&handle, group, retry.key).await?;
                self.check_removal_retry(group, peer, retry.via)?;
                handle.send_frame(serde_json::to_vec(&retry.packet)?).await
            }
            .await;
            self.removal_notice_result(group, peer, sent);
        }
    }

    fn check_removal_retry(&self, group: NodeId, peer: NodeId, via: SocketAddr) -> Result<()> {
        ensure!(self.groups.knows_group(group), "group was forgotten");
        ensure!(
            !self.is_blocked(&peer) && self.contact(&peer).is_none(),
            "peer no longer eligible"
        );
        ensure!(
            self.scoped_route(group, peer)
                .is_none_or(|current| current == via),
            "group route changed"
        );
        ensure!(
            self.scoped_authorized(group, peer).is_err(),
            "peer is a member again"
        );
        Ok(())
    }

    fn removal_notice_result(&self, group: NodeId, peer: NodeId, sent: Result<()>) {
        match sent {
            Ok(()) => {
                self.scoped_sent.fetch_add(1, Ordering::Relaxed);
                self.emit("group_removal_notice", json!({"group":group,"peer":peer}));
            }
            Err(_) => self.group_network.drop("removal_notice_skipped"),
        }
    }

    #[cfg(test)]
    pub(super) fn skip_next_removal_notice(&self) {
        self.scoped_live
            .skip_removal_send
            .store(true, Ordering::Relaxed);
    }

    /// Send the one removal notice to a removed group-only member: the events that removed them,
    /// once, over a link this node already holds open to their route, after they proved the group
    /// to this node. It never dials, makes no outbox row and leaves no owed mark. Only
    /// an already sealed packet can be retried on the same open link on the next tick.
    /// The removed member gets no catch-up afterwards. Pinned contacts
    /// get the same notice through the outbox and their owed mark (D-23).
    pub(super) async fn send_removal_notice(
        &self,
        group: NodeId,
        peer: NodeId,
        payload: &Payload,
        notice: Option<(SocketAddr, PublicKey)>,
    ) {
        let sent = async {
            let (via, key) = notice.context("the member has not proved the group on a link")?;
            ensure!(
                !self.public_relay,
                "a public relay does not exchange group-only traffic"
            );
            ensure!(!self.is_blocked(&peer), "contact is blocked");
            ensure!(
                self.contact(&peer).is_none(),
                "a pinned contact uses the contact path"
            );
            let handle = self
                .links
                .live_hop(via)
                .context("no open link to the member")?;
            let mut protected = None;
            if let Some(store) = &self.sessions {
                let guard = store.lock_group(peer, group).await?;
                ensure!(!self.is_blocked(&peer), "contact is blocked");
                if store.active_summary_locked(&guard)?.is_some() {
                    let inner = Inner::from_payload(Uuid::new_v4(), payload)
                        .context("invalid removal notice")?;
                    let sealed = store.encrypt_locked(&guard, &inner.to_bytes()?)?;
                    protected = Some(self.scoped_secure_packet(group, key, sealed)?);
                } else {
                    ensure!(
                        !store.peer_secure_seen_locked(&guard)?,
                        "group session unavailable"
                    );
                }
            }
            let mut packet = match protected {
                Some(packet) => packet,
                None => self.scoped_packet_to(group, key, ScopedGroupKind::Events, payload)?,
            };
            packet.remaining_hops = 0;
            let attempt = async {
                #[cfg(test)]
                ensure!(
                    !self
                        .scoped_live
                        .skip_removal_send
                        .swap(false, Ordering::Relaxed),
                    "test skipped this send"
                );
                self.offer_capability(&handle, group, key).await?;
                ensure!(!self.is_blocked(&peer), "contact is blocked");
                ensure!(
                    self.scoped_route(group, peer) == Some(via),
                    "group route changed"
                );
                handle.send_frame(serde_json::to_vec(&packet)?).await
            }
            .await;
            if attempt.is_err() {
                self.scoped_live.removal_retries.lock().unwrap().insert(
                    (group, peer),
                    RemovalRetry {
                        via,
                        key,
                        binding: *handle.context().binding(),
                        packet,
                    },
                );
            }
            attempt
        }
        .await;
        self.removal_notice_result(group, peer, sent);
    }

    // ---- receiving -----------------------------------------------------------------------

    /// A packet from a group-only member. `link` is the Protected Link it arrived on.
    pub(super) async fn receive_scoped(
        &self,
        packet: &Envelope,
        link: Option<&LinkContext>,
    ) -> Result<()> {
        let owner = self.identity.id();
        let peer = packet.source;
        let drop = |reason: &str| {
            self.group_network.drop(reason);
            Ok(())
        };
        // Authenticate first, as the contact path does: counters and drop reasons describe only
        // what this member really sent. A forged source fails here and changes nothing.
        let key = {
            let contacts = self.contacts.read().unwrap();
            self.groups.group_only_key(owner, peer, &contacts)
        }
        .context("sender is not a group member")?;
        let Some(payload) = self.open_incoming(key, packet)? else {
            return Ok(());
        };
        // Tests only: a build from before step 3b cannot parse the support signal's packet kind,
        // so it refuses the frame here, before any counter or state changes.
        #[cfg(test)]
        if self.groupmsg.legacy_scoped.load(Ordering::Relaxed)
            && matches!(&payload, Payload::ScopedGroup(scoped)
                if scoped.kind() == ScopedGroupKind::MessageCapability)
        {
            bail!("unknown variant `message_capability` (emulated older build)");
        }
        self.group_network.received.fetch_add(1, Ordering::Relaxed);
        self.scoped_received.fetch_add(1, Ordering::Relaxed);
        // A piece of a group item (step P4): taken only from the member whose
        // offer made the row, on a link that member proved for that group.
        if let Payload::ItemPiece {
            item_id,
            index,
            data,
        } = &payload
        {
            if let Some(link) = link
                && let Some(Some(group)) = self.item_incoming_group(peer, *item_id).await
                && self.scoped_authorized(group, peer).ok() == Some(key)
                && self.has_scoped_route(group, peer)
                && link.proven(group) == Some(key)
            {
                self.item_piece_received(peer, *item_id, *index, data).await;
            }
            return Ok(());
        }
        let Payload::ScopedGroup(scoped) = payload else {
            // A group-only peer gets no text, app message, mailbox label or session of its own.
            self.group_network.drop("not_group_scoped");
            bail!("group-only peers may send only group-scoped packets");
        };
        let Some(link) = link else {
            return drop("non_direct");
        };
        if self.is_blocked(&peer) {
            return drop("blocked");
        }
        let group = scoped.group();
        let Ok(key) = self.scoped_authorized(group, peer) else {
            return drop("unauthorised");
        };
        // Receiving is opt-in per peer (D-32): without an owner route for this exact group and
        // peer, the node accepts neither a proof nor a packet. Clearing the route ends it.
        if !self.has_scoped_route(group, peer) {
            return drop("no_route");
        }
        if scoped.kind() == ScopedGroupKind::Capability {
            if link.proven(group) == Some(key) {
                // Already proven on this link: a repeat changes nothing and counts nothing.
                return Ok(());
            }
            match scoped.verify_payload_on_link(key, owner, link.binding()) {
                Ok(_) => {}
                Err(CoreError::FormatMismatch(supplied)) => {
                    self.note_format(peer, supplied);
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
            }
            match link.prove(group, peer, key) {
                Proof::Conflict => return drop("link_proof_conflict"),
                Proof::Repeat => return Ok(()),
                Proof::New => {}
            }
            self.item_peer_back(peer, true);
            self.scoped_live
                .proved
                .lock()
                .unwrap()
                .insert((group, peer), key);
            self.scoped_proofs.fetch_add(1, Ordering::Relaxed);
            self.emit("group_link_proven", json!({"group":group,"peer":peer}));
            // The peer is ready to talk: tell it what this node holds.
            self.group_network.announce(peer, group);
            self.groupmsg.catchup_wake.notify_one();
            self.poke_group_message_rows(group, peer);
            if let Some(store) = &self.sessions {
                let guard = store.lock_group(peer, group).await?;
                if store.scope_exists_locked(&guard)? {
                    self.scoped_live.ready.lock().unwrap().insert((group, peer));
                }
                self.hello_wake.notify_one();
            }
            return Ok(());
        }
        // Everything else needs the peer to have proved this group on this very link.
        if link.proven(group) != Some(key) {
            return drop("unproven_link");
        }
        let payload = match scoped.verify_payload(key, owner) {
            Ok(Some(payload)) => payload,
            Ok(None) => return Ok(()),
            Err(CoreError::FormatMismatch(supplied)) => {
                self.note_format(peer, supplied);
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        match payload {
            // The support signal for group messages, plain and signed. It is handled here, before
            // the "plain after secure" refusal below, so it works once a session exists.
            Payload::GroupMsgCapability(capability) => {
                return self
                    .receive_scoped_capability(group, peer, key, packet.id, capability)
                    .await;
            }
            Payload::Hello { id, hk_public } => {
                let Some(store) = &self.sessions else {
                    return Ok(());
                };
                ensure!(id >= 1 && hk_public != [0; 32], "invalid hello");
                return self
                    .handle_scoped_hello(
                        store,
                        group,
                        peer,
                        Some(ScopedHello {
                            link: link.downgrade(),
                            envelope: packet.id,
                            id,
                            key: hk_public,
                        }),
                    )
                    .await;
            }
            Payload::SessionReset {
                failed_ratchet_pub,
                hello_floor,
                ..
            } => {
                let Some(store) = &self.sessions else {
                    return Ok(());
                };
                let guard = store.lock_group(peer, group).await?;
                if self.scoped_authorized(group, peer).ok() != Some(key)
                    || !self.has_scoped_route(group, peer)
                    || link.proven(group) != Some(key)
                {
                    return drop("authorization_changed");
                }
                let outcome = store.apply_reset_locked(
                    &guard,
                    failed_ratchet_pub,
                    hello_floor,
                    self.session_now_ms()?,
                )?;
                std::mem::drop(guard);
                if !matches!(outcome, ResetApplied::NoMatch) {
                    self.emit("group_reset_applied", json!({"group":group,"peer":peer}));
                    self.hello_wake.notify_one();
                    self.group_network.announce(peer, group);
                    self.outbox_wake.notify_one();
                    // A group message copy sealed under the lost session is sealed again.
                    self.poke_group_message_rows(group, peer);
                    let ack = self.scoped_packet(
                        group,
                        peer,
                        ScopedGroupKind::Receipt,
                        &Payload::Receipt {
                            message_id: packet.id,
                        },
                    )?;
                    let _ = self.scoped_transmit(group, peer, &ack, None).await;
                }
                return Ok(());
            }
            secure @ Payload::Secure { .. } => {
                // The peer proved this group on this very link; a relay terminates Protected
                // Links and cannot forward the proof, so the link is the direct fact.
                return self
                    .receive_scoped_secure(
                        packet,
                        link,
                        scoped,
                        secure,
                        key,
                        groupmsg::CatchupLane::Direct,
                    )
                    .await;
            }
            _ => {}
        }
        if let Some(store) = &self.sessions {
            let guard = store.lock_group(peer, group).await?;
            if self.scoped_authorized(group, peer).ok() != Some(key)
                || !self.has_scoped_route(group, peer)
                || link.proven(group) != Some(key)
            {
                return drop("authorization_changed");
            }
            if let Payload::Receipt { message_id } = payload
                && (self.acknowledge_scoped_reset(group, peer, message_id)
                    || store.mark_hello_acked_locked(&guard, message_id)?)
            {
                return Ok(());
            }
            if store.peer_secure_seen_locked(&guard)? {
                return drop("group_plain_after_secure");
            }
        }
        if matches!(
            payload,
            Payload::GroupHave { .. } | Payload::GroupEvents { .. }
        ) {
            self.scoped_live.ready.lock().unwrap().insert((group, peer));
            self.hello_wake.notify_one();
        }
        self.dispatch_scoped(packet, group, packet.id, payload)
            .await
    }

    fn acknowledge_scoped_reset(&self, group: NodeId, peer: NodeId, id: Uuid) -> bool {
        let mut sent = self.reset_sent.lock().unwrap();
        let matched = sent.iter_mut().find(|((other, scope, _), reset)| {
            *other == peer && *scope == Some(group) && reset.awaiting_ack == Some(id)
        });
        if let Some((_, reset)) = matched {
            reset.awaiting_ack = None;
            return true;
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    async fn receive_scoped_secure(
        &self,
        packet: &Envelope,
        link: &LinkContext,
        scoped: ScopedGroup,
        secure: Payload,
        key: PublicKey,
        catchup_lane: groupmsg::CatchupLane,
    ) -> Result<()> {
        let Some(store) = &self.sessions else {
            return Ok(());
        };
        let group = scoped.group();
        let peer = packet.source;
        let guard = store.lock_group(peer, group).await?;
        if self.scoped_authorized(group, peer).ok() != Some(key)
            || !self.has_scoped_route(group, peer)
            || link.proven(group) != Some(key)
        {
            self.group_network.drop("authorization_changed");
            return Ok(());
        }
        let (header, ciphertext) = secure.decode_secure()?;
        if header.init.is_some_and(|init| init.hello_id.is_none()) {
            self.group_network.drop("group_hello_required");
            return Ok(());
        }
        let now = self.session_now_ms()?;
        // Tests only: a build from before step 3b has no group message inner types on its
        // allowlist, so it refuses them here, before any commit, reset or acknowledgement.
        #[cfg(test)]
        let legacy = self.groupmsg.legacy_scoped.load(Ordering::Relaxed);
        #[cfg(not(test))]
        let legacy = false;
        let reject = |plaintext: &[u8]| {
            match Inner::format_of(plaintext) {
                Ok(version) => {
                    self.note_format(peer, version);
                    if version != FORMAT {
                        return true;
                    }
                }
                Err(_) => return scoped.verify_inner(plaintext).is_err(),
            }
            scoped.verify_inner(plaintext).is_err()
                || (legacy
                    && Inner::from_authenticated_bytes(plaintext)
                        .is_ok_and(|inner| groupmsg::is_group_family_inner(&inner)))
        };
        let received = store.try_receive_filtered_locked(
            &guard,
            &self.identity,
            key,
            &header,
            &ciphertext,
            false,
            *random_secret(),
            now,
            self.restart_allowed(peer),
            // A scoped peer is never a blocked contact: blocking removes its scope (D-24).
            false,
            Some(&reject),
        )?;
        let pending = match received {
            Received::Message(pending) => pending,
            Received::Duplicate { .. } => {
                return self.dropped(packet, DropReason::Duplicate);
            }
            Received::Deferred { reason } => {
                self.emit(
                    "group_session_deferred",
                    json!({"group":group,"peer":peer,"reason":reason.name()}),
                );
                return Ok(());
            }
            Received::Undecryptable {
                reason,
                live_chain,
                stale,
                first_flight,
                replayed,
                had_established,
                recent_initiator,
                ek_orphaned,
            } => {
                if reset_verdict(
                    reason,
                    live_chain,
                    stale,
                    first_flight,
                    replayed,
                    had_established,
                    recent_initiator,
                    ek_orphaned,
                ) == ResetVerdict::Reset
                    && self.reserve_reset(peer, Some(group), header.ratchet_pub)
                {
                    let reset_key = (peer, Some(group), header.ratchet_pub);
                    let prepare = || -> Result<u64> {
                        if !store.scope_exists_locked(&guard)? {
                            store.issue_hello_locked(&guard, now)?;
                        }
                        store.hello_floor_locked(&guard, now)
                    };
                    let hello_floor = match prepare() {
                        Ok(floor) => floor,
                        Err(error) => {
                            self.reset_sent.lock().unwrap().remove(&reset_key);
                            return Err(error);
                        }
                    };
                    std::mem::drop(guard);
                    let reason = match reason {
                        UndecryptableReason::NoSession => ResetReason::NoSession,
                        UndecryptableReason::UnknownHello => ResetReason::UnknownHello,
                        UndecryptableReason::Auth => ResetReason::Auth,
                        UndecryptableReason::SkipLimit => ResetReason::SkipLimit,
                        UndecryptableReason::Malformed => ResetReason::Malformed,
                    };
                    let reset = self.scoped_packet(
                        group,
                        peer,
                        ScopedGroupKind::Reset,
                        &Payload::SessionReset {
                            failed_ratchet_pub: header.ratchet_pub,
                            reason,
                            hello_floor,
                        },
                    )?;
                    if let Some(sent) = self.reset_sent.lock().unwrap().get_mut(&reset_key) {
                        sent.awaiting_ack = Some(reset.id);
                    }
                    if self
                        .scoped_transmit(group, peer, &reset, None)
                        .await
                        .is_err()
                    {
                        self.reset_sent.lock().unwrap().remove(&(
                            peer,
                            Some(group),
                            header.ratchet_pub,
                        ));
                    }
                    self.scoped_live.ready.lock().unwrap().insert((group, peer));
                    self.hello_wake.notify_one();
                }
                return Ok(());
            }
            Received::RestartRequested {
                duplicate,
                first_flight,
            } => {
                if !duplicate {
                    self.emit("restart_requested", json!({
                        "contact":peer,"group":group,"received_ms":now,"first_flight":first_flight
                    }));
                }
                return Ok(());
            }
            Received::Filtered => return Ok(()),
        };
        let inner = scoped.verify_inner(&pending.plaintext)?;
        let via = pending.session_id;
        let ack = header.init.is_some() || pending.ack_due_session.is_some();
        let restart = pending.pending_created.is_some();
        let promoted = pending.promoted.is_some();
        if self.scoped_authorized(group, peer).ok() != Some(key)
            || !self.has_scoped_route(group, peer)
            || link.proven(group) != Some(key)
        {
            return Ok(());
        }
        // A group message, receipt or receipt query goes through its own intake FIRST (GM-R13):
        // an intake error commits nothing, so the ratchet does not advance for a copy that was
        // refused as malformed. A copy refused for a reason that is not an error (not the author,
        // not a member with an approved key, rate limit) commits with no receipt, so the sender
        // is not stuck on a message key it can never use again. The receipt is minted below,
        // after the commit, on the record the copy arrived on.
        let mut family: Option<Option<(NodeId, Uuid)>> = None;
        let mut catchup_reply: Option<groupmsg::DeferredCatchupReply> = None;
        let inner = if groupmsg::is_group_family_inner(&inner) {
            let still_valid = || {
                self.scoped_authorized(group, peer).ok() == Some(key)
                    && self.has_scoped_route(group, peer)
                    && link.proven(group) == Some(key)
            };
            match self
                .receive_scoped_group_inner(peer, packet.id, via, inner, catchup_lane, &still_valid)
                .await?
            {
                groupmsg::ScopedGroupInnerOutcome::Receipt(answer) => family = Some(answer),
                groupmsg::ScopedGroupInnerOutcome::CatchUp(reply) => catchup_reply = reply,
            }
            // The intake may have waited on file work: the three conditions are read once more
            // before the ratchet commits and a receipt is minted.
            if self.scoped_authorized(group, peer).ok() != Some(key)
                || !self.has_scoped_route(group, peer)
                || link.proven(group) != Some(key)
            {
                self.group_network.drop("authorization_changed");
                return Ok(());
            }
            None
        } else {
            Some(inner)
        };
        store.commit_receive_locked(&guard, pending, now, std::time::Instant::now())?;
        self.catchup_receive_committed(peer, Some(group));
        if self
            .scoped_live
            .summary_deferred
            .lock()
            .unwrap()
            .remove(&(group, peer))
        {
            self.group_network.announce(peer, group);
        }
        if restart {
            self.record_restart_accepted(peer);
            self.emit(
                "session_restart_pending",
                json!({"contact":peer,"group":group}),
            );
        }
        if promoted {
            self.emit(
                "session_restart_confirmed",
                json!({"contact":peer,"group":group}),
            );
        }
        let ack = if ack && let Some(record) = store.reply_record_locked(&guard, Some(via))? {
            store
                .encrypt_on_locked(&guard, record, &Inner::SessionAck {}.to_bytes()?)
                .and_then(|sealed| self.scoped_secure_packet(group, key, sealed))
                .ok()
        } else {
            None
        };
        let receipt = family.flatten().and_then(|(_, delivery)| {
            self.mint_scoped_receipt_locked(store, &guard, group, key, via, delivery)
        });
        std::mem::drop(guard);
        self.hello_wake.notify_one();
        if let Some(ack) = ack {
            let _ = self.scoped_transmit(group, peer, &ack, None).await;
        }
        if let Some(receipt) = receipt {
            self.send_scoped_receipt(group, peer, receipt).await;
        }
        if let Some(reply) = catchup_reply {
            self.deliver_catchup_reply(peer, crate::groups::message_outbox::Via::Scoped, reply)
                .await;
        }
        let Some(inner) = inner else {
            return Ok(());
        };
        let (id, payload) = match inner {
            Inner::GroupHave {
                group_id,
                tips,
                count,
                digest,
                version_hint,
                after,
            } => (
                packet.id,
                Payload::GroupHave {
                    group_id,
                    tips,
                    count,
                    digest,
                    version_hint,
                    after,
                },
            ),
            Inner::Receipt { message_id } => (packet.id, Payload::Receipt { message_id }),
            Inner::ReceiptRequest { message_id } => {
                (packet.id, Payload::ReceiptRequest { message_id })
            }
            Inner::SessionAck {} => return Ok(()),
            // Group reactions are ignored on the group-only path; never an error.
            Inner::Reaction { .. } | Inner::GroupReaction { .. } => {
                return Ok(());
            }
            // Item offers/wants over the scoped session (step P4): the ratchet
            // already committed above; handle after the guard dropped, sender-fit
            // and store checks inside. Group-only members take items this way;
            // pieces still travel as plain envelopes for the member key.
            Inner::ItemOffer {
                item_id,
                item_kind,
                group_id,
                total_len,
                piece_size,
                piece_count,
                hash,
                expiry_ms,
                sent_at_ms,
                key: piece_key,
                photo,
                voice,
                duration_ms,
                codec,
                store,
                page,
            } => {
                self.item_offer_received(
                    key,
                    packet.source,
                    Some(group),
                    super::items::ItemOfferMsg {
                        item_id,
                        kind: item_kind,
                        group_id,
                        total_len,
                        piece_size,
                        piece_count,
                        hash,
                        expiry_ms,
                        sent_at_ms,
                        key: piece_key,
                        photo,
                        voice,
                        duration_ms,
                        codec,
                        store,
                        page,
                    },
                )
                .await;
                return Ok(());
            }
            Inner::ItemWant {
                item_id,
                status,
                ranges,
                reason,
            } => {
                self.item_want_received(
                    packet.source,
                    Some(group),
                    super::items::ItemWantMsg {
                        item_id,
                        status,
                        ranges,
                        reason,
                    },
                );
                return Ok(());
            }
            inner => inner
                .into_payload()
                .context("invalid scoped ratchet payload")?,
        };
        self.dispatch_scoped(packet, group, id, payload).await
    }

    async fn dispatch_scoped(
        &self,
        packet: &Envelope,
        group: NodeId,
        id: Uuid,
        payload: Payload,
    ) -> Result<()> {
        let peer = packet.source;
        let drop = |reason: &str| {
            self.group_network.drop(reason);
            Ok(())
        };
        if !self.has_scoped_route(group, peer) || self.scoped_authorized(group, peer).is_err() {
            return drop("authorization_changed");
        }
        match payload {
            payload @ (Payload::GroupEvents { .. } | Payload::GroupHave { .. }) => {
                if matches!(payload, Payload::GroupHave { .. })
                    && !self.router.lock().unwrap().confirm_delivery(packet.id)
                {
                    return self.dropped(packet, DropReason::Duplicate);
                }
                if self
                    .receive_group_payload(peer, packet, id, payload, Some(group))
                    .await?
                    .receipt()
                {
                    let receipt = Payload::Receipt { message_id: id };
                    // A receipt that cannot go out is asked for again by the sender.
                    let _ = self
                        .scoped_control(group, peer, ScopedGroupKind::Receipt, receipt)
                        .await;
                }
            }
            Payload::Receipt { message_id } => {
                if !self.router.lock().unwrap().confirm_delivery(packet.id) {
                    return self.dropped(packet, DropReason::Duplicate);
                }
                let now = outbox::now_ms()?;
                // The gate takes the block list itself, so it runs before the outbox lock. A block
                // that lands after it also cancels the row, so a confirmation cannot revive it.
                if self.scoped_authorized(group, peer).is_ok() {
                    self.outbox
                        .lock()
                        .unwrap()
                        .confirm_scoped(message_id, peer, group, packet.id, now)?;
                }
            }
            Payload::ReceiptRequest { message_id } => {
                if !self.router.lock().unwrap().confirm_delivery(packet.id) {
                    return self.dropped(packet, DropReason::Duplicate);
                }
                if !self
                    .group_network
                    .knows_scoped_receipt(peer, message_id, group)
                {
                    return Ok(());
                }
                // A fresh envelope ID costs the sender nothing, so answers are paced with the
                // existing spacing between answers for one peer and group.
                if !self.group_network.receipt_answer_due(peer, group) {
                    return drop("receipt_request_paced");
                }
                let receipt = Payload::Receipt { message_id };
                let _ = self
                    .scoped_control(group, peer, ScopedGroupKind::Receipt, receipt)
                    .await;
            }
            _ => return drop("not_group_scoped"),
        }
        Ok(())
    }
}
