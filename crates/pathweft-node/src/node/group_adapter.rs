//! A discovery route can go through a relay. Only an authenticated answer on the very
//! same Protected Link makes an adapter usable for direct contact group work. Discovery
//! never supplies a group-only route, and no local adapter slot is dialled as TCP.
use super::*;

const PROBE: &[u8] = b"PGC1 ";
/// Contacts checked per greeting. A full group has 24 other members; a larger contact
/// book takes turns across links and membership changes.
const GREETING_CHECKS: usize = 32;

impl State {
    /// A nearby adapter link came up or the membership changed. Ask whether it is one of the pinned
    /// contacts this node shares a group with (or has an open invitation with). Without this,
    /// two members who come back into range confirm each other only when one of them has
    /// something to send, so a member who was away, near someone who is not the author, would
    /// never be asked for what it missed.
    ///
    /// Each check is an anonymous sealed box that only the named contact can open, sent on
    /// this one link: no discovery request is flooded and a neighbour that is not the contact
    /// learns neither ID. It does see how many checks were sent.
    pub(super) async fn greet_group_contacts(&self, handle: &OutboundHandle) {
        if self.public_relay || self.discovery.is_none() || handle.peer_identity().is_some() {
            return;
        }
        let mut turn = handle.id() as usize;
        let mut retry = false;
        loop {
            // Subscribe before reading the roster so a join during a write is not lost.
            let changed = self.group_network.membership_updates.notified();
            if handle.is_closed() || handle.context().direct_contact().is_some() {
                return;
            }
            let wait = self.greet_group_candidates(handle, turn, retry).await;
            turn = turn.wrapping_add(GREETING_CHECKS);
            if handle.is_closed() || handle.context().direct_contact().is_some() {
                return;
            }
            if let Some(wait) = wait {
                tokio::select! {
                    _ = changed => retry = false,
                    _ = sleep(wait) => retry = true,
                }
            } else {
                changed.await;
                retry = false;
            }
        }
    }

    /// Send the anonymous checks for this link. After the first pass, early retries with a
    /// growing gap go only to contacts with an open invitation; returns how long until the
    /// next such retry is due, if any.
    async fn greet_group_candidates(
        &self,
        handle: &OutboundHandle,
        turn: usize,
        retry: bool,
    ) -> Option<Duration> {
        let owner = self.identity.id();
        let mut candidates: Vec<NodeId> = self
            .contact_ids()
            .into_iter()
            .filter(|peer| {
                self.invitations.needs_contact(*peer)
                    || (!retry
                        && (self.invitations.has_contact_stage(*peer)
                            || self.groups.shares_group(owner, *peer)))
            })
            .collect();
        if candidates.is_empty() {
            return None;
        }
        candidates.sort_unstable();
        let turn = turn % candidates.len();
        candidates.rotate_left(turn);
        let mut wait: Option<Duration> = None;
        for peer in candidates.into_iter().take(GREETING_CHECKS) {
            // The neighbour answered one of the earlier checks, or the link is gone.
            if handle.is_closed() || handle.context().direct_contact().is_some() {
                return None;
            }
            // Blocked or unpinned since the list was read: `group_contact` refuses it.
            let Ok(key) = self.group_contact(peer) else {
                continue;
            };
            if self.send_contact_probe(handle, key, false).await.is_err() {
                return None;
            }
            if self.invitations.needs_contact(peer) {
                let remaining = handle.context().contact_check_wait(peer);
                wait = Some(wait.map_or(remaining, |current: Duration| current.min(remaining)));
            }
        }
        wait
    }

    pub(super) async fn open_pinned_hop(&self, hop: RouteHop) -> Result<OutboundHandle> {
        let Some(id) = hop.adapter_id else {
            return Ok(self.links.ensure_hop(hop.via, hop.expected_peer).await?);
        };
        self.links
            .lookup_adapter(&hop.via.to_string(), None)?
            .filter(|handle| {
                handle.id() == id && handle.context().direct_contact() == hop.expected_peer
            })
            .context("direct group adapter closed")
    }

    /// A discovery route can keep pointing at a relay even with a direct link in range.
    /// For a pending offer, check the live adapters themselves, just as we do on link-up.
    /// Only the anonymous check goes to an unconfirmed neighbour, never the offer.
    pub(super) async fn seek_group_adapter(&self, peer: NodeId) {
        let Some(rt) = &self.discovery else { return };
        let invitation = self.invitations.needs_contact(peer);
        if self.public_relay
            || self.links.adapter_count() == 0
            || self.links.group_adapter(peer).is_some()
            || (!invitation && self.router.lock().unwrap().next_hop(&peer).is_some())
            || self.group_contact(peer).is_err()
        {
            return;
        }
        if invitation {
            let links: Vec<_> = rt
                .links
                .lock()
                .unwrap()
                .iter()
                .map(|entry| entry.id)
                .collect();
            for link in links {
                if self.links.group_adapter(peer).is_some() {
                    break;
                }
                let _ = self.probe_group_link(rt, link, peer).await;
            }
            return;
        }
        self.discover(Input::Want { destination: peer }).await;
    }

    pub(super) async fn probe_group_candidate(&self, peer: NodeId) -> Result<()> {
        let rt = self.discovery.as_ref().context("discovery disabled")?;
        let link = rt
            .engine
            .lock()
            .unwrap()
            .first_link(peer)
            .context("no candidate")?;
        self.probe_group_link(rt, link, peer).await
    }

    async fn probe_group_link(
        &self,
        rt: &DiscoveryRuntime,
        link: LinkId,
        peer: NodeId,
    ) -> Result<()> {
        let Some((DiscoveryTarget::Adapter { slot, link_id }, _)) = rt.target(link) else {
            return Ok(());
        };
        let Some(handle) = self.links.lookup_adapter(&slot, None)? else {
            return Ok(());
        };
        if handle.id() != link_id
            || handle.context().direct_contact().is_some()
            || handle.peer_identity().is_some()
            || slot.parse::<SocketAddr>().is_err()
        {
            return Ok(());
        }
        let sent = self
            .send_contact_probe(&handle, self.group_contact(peer)?, false)
            .await;
        if sent.is_ok() {
            self.nearby_input(pathweft_core::spread::Input::PrivateActivity { link });
        }
        sent
    }

    async fn send_contact_probe(
        &self,
        handle: &OutboundHandle,
        key: PublicKey,
        reply: bool,
    ) -> Result<()> {
        if !reply && !handle.context().contact_check_due(key.node_id()) {
            return Ok(());
        }
        let mut frame = PROBE.to_vec();
        frame.extend(
            handle
                .context()
                .binding()
                .contact_probe(&self.identity, key, reply)?,
        );
        self.refuse_blocked(&key.node_id())?;
        handle.send_frame(frame).await
    }

    pub(super) async fn dispatch_adapter_frame(
        &self,
        frame: &[u8],
        handle: &OutboundHandle,
    ) -> Result<()> {
        let context = handle.context();
        if let Some(sealed) = frame.strip_prefix(PROBE) {
            if self.public_relay || self.discovery.is_none() || handle.peer_identity().is_some() {
                return Ok(());
            }
            // A transit neighbour cannot open this; it silently ignores it. A pinned neighbour
            // also ignores a check copied from another link or sent by a blocked contact.
            let Ok((key, reply)) =
                context
                    .binding()
                    .open_contact_probe(&self.identity, sealed, |id| self.group_contact(id).ok())
            else {
                return Ok(());
            };
            let peer = key.node_id();
            let first = context.confirm_contact(key)?;
            // A full queue must not consume either the peer's chance to get an answer
            // on a later check or our one notification that the peer was confirmed.
            let answer = if !reply && context.contact_answer_due() {
                self.send_contact_probe(handle, key, true)
                    .await
                    .inspect_err(|_| context.contact_answer_failed())
            } else {
                Ok(())
            };
            if first {
                self.adapter_contact_confirmed(peer, context);
            }
            return answer;
        }
        if let Some(batch) = frame.strip_prefix(invitations::ADAPTER_PREFIX) {
            return self.adapter_invitation(handle, batch).await;
        }
        self.dispatch_network_frame_on(frame, Some(context)).await
    }

    /// First confirmation of a pinned contact on one nearby link: wake what waits for that
    /// contact and start its retry gaps fresh on this link.
    pub(super) fn adapter_contact_confirmed(&self, peer: NodeId, context: &LinkContext) {
        self.contact_reconnected(peer, Some(context), true);
        self.group_network.adapter_ready(peer);
        self.invitations.reset_peer_pacing(peer);
        self.invitations.adapter_ready.notify_one();
        self.group_member_in_reach(peer);
    }

    /// A pinned contact was just confirmed on a nearby link. Its waiting live group copies may
    /// go now instead of after their pause, and catch-up is told that this member is in reach
    /// again. Nothing is spent here: a row only loses its wait, and catch-up keeps its own
    /// spacing and allowances.
    fn group_member_in_reach(&self, peer: NodeId) {
        let rows = self.groupmsg.outboxes.lock().unwrap().live_recipients();
        for (group, recipient) in rows {
            if recipient == peer {
                self.poke_group_message_rows(group, peer);
            }
        }
        self.catchup_link_changed(peer);
    }
}
