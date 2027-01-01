//! Group messages to group-only members (E-7 group messages, build step 3b; docs/group-messages-spec.md
//! §13, GM-R1 to GM-R7, GM-R13, GM-R14, D-32, D-34, D-35, D-42, D-43, D-44, D-45).
//!
//! A group-only member is a current member of the group who is not a pinned contact. Its copies
//! travel on ONE path only: a scoped ratchet `Secure` packet written straight to the member over
//! a Protected Link this node dialled, through `scoped_transmit`, at exactly one hop whatever the
//! record's hop budget. They never use the router, discovery, a transit relay, a mailbox, generic
//! app text or the personal `Redelivery` wrapper, and nothing about a message, a retract, a receipt
//! or a receipt query is ever written in the clear or in a sealed scoped bootstrap packet (D-32,
//! GM-Q1). With forward secrecy off there is no scoped ratchet, so such a member gets no copy.
//!
//! Recovery is a receipt query (ratcheted, once, in the row's first round), then the original
//! packet (D-23), then a reseal under a fresh ratchet step with the same delivery ID (GM-R14).
//!
//! Blocking has no exception here: the typed exception of D-42 covers pinned contacts only. A
//! blocked group-only member has no route, no proof and no scoped session (D-24), its live rows
//! end, and its text reaches the blocker only by catch-up (step 4).
//!
//! The support signal (GM-R7) is NOT in the ratchet. A probe in the ratchet costs a step each
//! time, so a 12-second probe to a silent old peer would use up the 950 steps of the session in
//! about three hours and starve the membership traffic on that scope. It is a plain signed
//! `MessageCapability` scoped packet instead (no group message content, no ratchet step). A build
//! that predates it cannot parse the kind and drops the frame before any state changes.
//!
//! Lock order: nothing here holds the group, route and block-list locks together. Each is read
//! alone and the answer copied out before the next. While the contact's scoped session guard is
//! held (`lock_group`) only short, non-blocking reads of those happen.
use super::*;
use pathweft_core::ScopedGroupKind;

/// How a member can be served right now.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::node) enum Eligible {
    /// A pinned contact: the personal session and the ordinary endpoint path.
    Contact(PublicKey),
    /// A group-only member: the scoped ratchet over a direct proven link.
    Scoped(PublicKey),
    /// Nothing can be sent yet; the row stays queued and says why.
    Wait(Reason),
    /// The member is no longer eligible; its live rows end with this reason.
    End(Reason),
}

/// What a ratcheted group-message inner returns to `receive_scoped_secure`.
pub(crate) enum ScopedGroupInnerOutcome {
    Receipt(Option<(NodeId, Uuid)>),
    CatchUp(Option<crate::node::groupmsg::DeferredCatchupReply>),
}

/// A seal that has to wait, with the reason to show the owner. Nothing was spent.
#[derive(Debug)]
pub(in crate::node) struct Waiting(pub(in crate::node) Reason);

impl std::fmt::Display for Waiting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.text())
    }
}

impl std::error::Error for Waiting {}

impl State {
    /// Who may be sent a copy now, and by which path. `scoped_authorized` answers only yes or no,
    /// so the reason a group-only member fails is read apart: removed, blocked and a refused key
    /// end the row, a pinned contact switches the row to the contact path, and a node that
    /// cannot run the scoped path (forward secrecy off) waits.
    pub(in crate::node) fn eligibility(&self, group: NodeId, peer: NodeId) -> Eligible {
        if self.public_relay {
            return Eligible::End(Reason::NotEligible);
        }
        let owner = self.identity.id();
        for _ in 0..2 {
            if self.contact(&peer).is_some() {
                // Whatever was learned about this member as a group-only member is void now.
                self.groupmsg.forget_scoped_support(group, peer);
                return match self.group_copy_allowed(group, peer) {
                    Ok(key) => Eligible::Contact(key),
                    Err(_) => Eligible::End(Reason::NotEligible),
                };
            }
            if !self.groups.is_current_member(group, owner, peer) {
                return Eligible::End(Reason::NotEligible);
            }
            // No exception for a block on this path (D-24, D-42 covers pinned contacts only).
            if self.is_blocked(&peer) {
                return Eligible::End(Reason::Blocked);
            }
            let approved = {
                let contacts = self.contacts.read().unwrap();
                self.groups.allows_replacement(group, peer, &contacts)
            };
            if !approved {
                return Eligible::End(Reason::KeyNotApproved);
            }
            if self.sessions.is_none() {
                return Eligible::Wait(Reason::ScopedUnavailable);
            }
            match self.scoped_authorized(group, peer) {
                Ok(key) => return Eligible::Scoped(key),
                // The member was pinned while we looked: ask again, once, as a contact.
                Err(_) if self.contact(&peer).is_some() => continue,
                // A block that landed between the check above and this one is still a block.
                Err(_) if self.is_blocked(&peer) => {
                    return Eligible::End(Reason::Blocked);
                }
                Err(_) => return Eligible::End(Reason::NotEligible),
            }
        }
        Eligible::Wait(Reason::Refused)
    }

    /// End every live row of `recipient` in `group` for `reason` and tell the owner once.
    pub(in crate::node) fn end_member_rows(
        &self,
        group: NodeId,
        recipient: NodeId,
        reason: Reason,
    ) {
        let Ok(ended) = self.with_boxes(|boxes| boxes.stop_recipient(group, recipient, reason))
        else {
            return;
        };
        if ended > 0 {
            self.emit(
                "group_copies_stopped",
                json!({"group": group, "member": recipient, "rows": ended,
                    "reason": reason.name()}),
            );
        }
    }

    /// The rows of members that are not pinned contacts end as soon as the member stops being
    /// eligible (a block, a removal, a refused key), not at the next retry. Run by the scope
    /// sweep, which every block, group change and key decision triggers.
    pub(in crate::node) fn sweep_group_message_rows(&self) {
        let live = self.groupmsg.outboxes.lock().unwrap().live_recipients();
        for (group, recipient) in live {
            if self.contact(&recipient).is_some() {
                continue;
            }
            if let Eligible::End(reason) = self.eligibility(group, recipient) {
                self.end_member_rows(group, recipient, reason);
            }
        }
        // What was learned about a group-only member goes with its scope: a route cleared, a
        // block, a removal, a refused key, a member who became a pinned contact.
        self.groupmsg.retain_scoped_support(|group, peer| {
            self.scoped_authorized(group, peer).is_ok() && self.has_scoped_route(group, peer)
        });
    }

    /// The pairs whose proof was on a link that has closed: the sealed copies of those that have
    /// no live proof left give their places back (and wait for `no_proof`).
    pub(in crate::node) fn release_lost_proofs(&self) {
        let pairs: Vec<(NodeId, NodeId)> =
            self.groupmsg.proof_lost.lock().unwrap().drain().collect();
        for (group, peer) in pairs {
            if !self.scoped_proven(group, peer) {
                self.release_scoped_packets(group, peer);
            }
        }
    }

    /// Give every sealed group-only packet of `peer` in `group` back (route cleared, scope ended,
    /// member now reached the other way): the places in the window go to rows that can use them.
    /// No ratchet step is spent. Called with no lock held.
    pub(in crate::node) fn release_scoped_packets(&self, group: NodeId, peer: NodeId) {
        let released = self
            .with_boxes(|boxes| {
                let now = crate::outbox::now_ms().unwrap_or(0);
                boxes.give_back(group, peer, Via::Scoped, now)
            })
            .unwrap_or(0);
        if released > 0 {
            self.emit(
                "group_copies_released",
                json!({"group": group, "member": peer, "rows": released}),
            );
            self.groupmsg.wake.notify_one();
        }
    }

    /// Let the waiting rows of one member try again now (a route, a proof, a Hello or a decision
    /// has just arrived), and wake the worker.
    pub(in crate::node) fn poke_group_message_rows(&self, group: NodeId, peer: NodeId) {
        let _ = self.with_boxes(|boxes| boxes.poke(group, peer));
        self.groupmsg.wake.notify_one();
    }

    /// A route to this contact was just found: let its waiting group copies retry now, also
    /// those paused after a no-route write, and wake the worker.
    pub(in crate::node) fn poke_group_message_rows_for_route(&self, peer: NodeId) {
        let groups = self.with_boxes(|boxes| boxes.groups());
        let mut changed = 0;
        for group in groups {
            if let Ok(count) = self.with_boxes(|boxes| boxes.poke_route(group, peer)) {
                changed += count;
            }
        }
        if changed > 0 {
            self.groupmsg.wake.notify_one();
        }
    }

    // ---- sending ----

    /// One piece of work for a row whose member is a group-only member now.
    pub(in crate::node) async fn scoped_message_work(
        &self,
        work: Work,
        key: PublicKey,
        now: u64,
    ) -> Result<()> {
        let Work {
            group,
            message,
            recipient,
            phase,
        } = work;
        let wait = |reason: Reason| {
            self.with_boxes(|boxes| boxes.wait(group, &message, recipient, reason, now))
        };
        let row = {
            let boxes = self.groupmsg.outboxes.lock().unwrap();
            boxes
                .get(group)
                .and_then(|outbox| outbox.record(&message))
                .and_then(|record| record.row(recipient).cloned())
        };
        let Some(row) = row else {
            return Ok(());
        };
        // A packet sealed for the contact path is no use now that the member is group-only: it
        // goes back and the row is sealed again, on this path, with the same delivery ID.
        if row.packet.is_some() && row.path != Via::Scoped {
            self.with_boxes(|boxes| boxes.reseal_now(group, &message, recipient))?;
            self.groupmsg.wake.notify_one();
            return Ok(());
        }
        // Everything a group-only copy needs: a route, a proof on a live link, and this member's
        // answer to a challenge sent in THIS group. A sealed row that loses one of them gives its
        // packet and its place in the window back (no ratchet step is spent) instead of holding
        // the place while it waits, so it cannot starve another member's copy.
        let missing = if !self.has_scoped_route(group, recipient) {
            Some(Reason::NoRoute)
        } else if !self.scoped_proven(group, recipient) {
            Some(Reason::NoProof)
        } else if !self.groupmsg.supports_scoped(group, recipient) {
            Some(Reason::CapabilityUnknown)
        } else {
            None
        };
        if let Some(reason) = missing {
            match reason {
                Reason::NoProof => {
                    // The startup dial may have failed, or the link may have closed: dial the
                    // owner's route again, paced, and put this node's proof on the link. Only
                    // the proof goes out: no summary and no ratchet step, so a peer that never
                    // proves back costs nothing from the scope's 950 sends.
                    if self.groupmsg.proof_retry_due(group, recipient) {
                        self.group_network.dial_for_proof(recipient, group);
                    }
                }
                Reason::CapabilityUnknown => self.send_scoped_probe(group, recipient).await,
                _ => {}
            }
            if row.packet.is_some() {
                self.release_scoped_packets(group, recipient);
            }
            return wait(reason);
        }
        if let Some(packet) = &row.packet
            && self
                .scoped_packet_orphaned(group, recipient, key, packet)
                .await?
        {
            // The scoped session this copy was sealed under is gone (a reset, an eviction, a
            // restart that lost it): seal it again under the current one.
            self.with_boxes(|boxes| boxes.reseal_now(group, &message, recipient))?;
            self.groupmsg
                .counters
                .scoped_resealed
                .fetch_add(1, Ordering::Relaxed);
            self.emit(
                "group_copy_resealed",
                json!({"group": group, "member": recipient, "message_id": row.delivery_id,
                    "path": "scoped"}),
            );
            self.groupmsg.wake.notify_one();
            return Ok(());
        }
        match phase {
            Phase::Seal => self.scoped_seal_and_write(work, key, now).await,
            Phase::Write => self.scoped_copy_write(work, key, now).await,
            Phase::Recover => self.scoped_copy_recover(work, key, now).await,
        }
    }

    /// The plain, signed support probe: no ratchet step, no message content.
    pub(in crate::node) async fn send_scoped_probe(&self, group: NodeId, peer: NodeId) {
        let Some(challenge) = self.groupmsg.probe_scoped(group, peer) else {
            return;
        };
        let Ok(key) = self.scoped_authorized(group, peer) else {
            return;
        };
        let payload = Payload::GroupMsgCapability(GroupMessageCapability {
            challenge,
            response: false,
        });
        let Ok(packet) =
            self.scoped_packet_to(group, key, ScopedGroupKind::MessageCapability, &payload)
        else {
            return;
        };
        let _ = self.scoped_transmit(group, peer, &packet, None).await;
    }

    async fn scoped_seal_and_write(&self, work: Work, key: PublicKey, now: u64) -> Result<()> {
        let Work {
            group,
            message,
            recipient,
            ..
        } = work;
        // The place in the group's window of eight and the room in the file are reserved BEFORE the
        // ratchet advances, as on the contact path: the window is shared across both paths.
        match self.with_boxes(|boxes| boxes.reserve_seal(group, &message, recipient)) {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(error) => {
                self.with_boxes(|boxes| {
                    boxes.wait(group, &message, recipient, Reason::Refused, now)
                })?;
                return Err(error);
            }
        }
        let _slot = SealSlot {
            node: self,
            group,
            message,
            recipient,
        };
        match self.seal_scoped_copy(work, key).await {
            Ok(true) => self.scoped_copy_write(work, key, now).await,
            Ok(false) => Ok(()),
            Err(error) => {
                if error.downcast_ref::<StepSpent>().is_some() {
                    // The step is gone: count it against the reseal cap, as on the contact path.
                    self.with_boxes(|boxes| boxes.seal_failed(group, &message, recipient, now))?;
                    return Ok(());
                }
                let reason = if let Some(Waiting(reason)) = error.downcast_ref::<Waiting>() {
                    *reason
                } else if error
                    .downcast_ref::<SessionError>()
                    .is_some_and(|error| matches!(error, SessionError::SessionFull))
                {
                    Reason::SessionFull
                } else {
                    Reason::Refused
                };
                self.with_boxes(|boxes| boxes.wait(group, &message, recipient, reason, now))?;
                Ok(())
            }
        }
    }

    /// Seal one copy in the member's scoped ratchet and keep it in the group outbox while the
    /// scope's lock is held, so a reset cannot miss the row. A first flight uses the member's
    /// scoped Hello; with none the copy waits (`no_hello`). Returns whether a packet was kept.
    async fn seal_scoped_copy(&self, work: Work, key: PublicKey) -> Result<bool> {
        let Work {
            group, recipient, ..
        } = work;
        let store = self
            .sessions
            .as_ref()
            .ok_or(Waiting(Reason::ScopedUnavailable))?;
        let guard = store.lock_group(recipient, group).await?;
        let _transaction = self
            .groups
            .live_message_guard(self.identity.id(), group, None)
            .await?;
        // Everything that can say no is asked again under the lock, before a step is spent.
        let Some((wire, _, delivery)) = self.live_copy_wire(work)? else {
            return Ok(false);
        };
        let copy = GroupMessageCopy::new(delivery, group, &wire)?;
        let inner = Inner::from_payload(delivery, &Payload::GroupMsg(copy))
            .context("a group copy has a secure form")?;
        let plaintext = inner.to_bytes()?;
        if self.scoped_authorized(group, recipient).ok() != Some(key) {
            bail!("the member is no longer eligible for a group-only copy");
        }
        if !self.has_scoped_route(group, recipient) {
            return Err(Waiting(Reason::NoRoute).into());
        }
        if !self.scoped_proven(group, recipient) {
            return Err(Waiting(Reason::NoProof).into());
        }
        if store.restart_request_time_locked(&guard)?.is_some() {
            return Err(Waiting(Reason::RestartPending).into());
        }
        let started = self.start_scoped_session_locked(store, &guard, group, key)?;
        let sealed = match store.encrypt_locked(&guard, &plaintext) {
            Ok(sealed) => sealed,
            Err(error) => {
                if matches!(
                    error.downcast_ref::<SessionError>(),
                    Some(SessionError::SessionFull)
                ) {
                    self.counters.session_full.fetch_add(1, Ordering::Relaxed);
                    self.emit(
                        "session_full",
                        json!({"contact": recipient, "group": group}),
                    );
                }
                return Err(error);
            }
        };
        #[cfg(test)]
        self.groupmsg
            .counters
            .steps_spent
            .fetch_add(1, Ordering::Relaxed);
        let packet = self
            .scoped_secure_packet(group, key, sealed)
            .map_err(|error| error.context(StepSpent))?;
        let saved = self
            .with_boxes(|boxes| {
                boxes.sealed(
                    group,
                    &work.message,
                    recipient,
                    packet,
                    started,
                    Via::Scoped,
                )
            })
            .map_err(|error| error.context(StepSpent))?;
        drop(guard);
        if saved {
            self.groupmsg
                .counters
                .sealed
                .fetch_add(1, Ordering::Relaxed);
            self.groupmsg
                .counters
                .scoped_sealed
                .fetch_add(1, Ordering::Relaxed);
        }
        Ok(saved)
    }

    /// Make sure the scope has an active ratchet to seal on. With none, start one from the
    /// member's Hello key (a first flight, still a ratchet packet). Returns `Some("hello")` when
    /// this call started it. Nothing is spent when the answer is a wait.
    fn start_scoped_session_locked(
        &self,
        store: &SessionStore,
        guard: &ContactGuard,
        group: NodeId,
        key: PublicKey,
    ) -> Result<Option<String>> {
        if store.active_summary_locked(guard)?.is_some() {
            return Ok(None);
        }
        let Some(hello) = store.peer_hello_locked(guard)? else {
            return Err(Waiting(Reason::NoHello).into());
        };
        let session = ratchet::start_group_session(
            &self.identity,
            key,
            group,
            Some(hello),
            *random_secret(),
            *random_secret(),
        )
        .map_err(|error| anyhow!("could not start group session: {}", error.name()))?;
        let init = session
            .init()
            .context("new group session has no first flight")?;
        if let Err(error) = store.begin_session_initiator_locked(
            guard,
            &session,
            FirstFlight::Hello,
            init.ek_pub,
            self.session_now_ms()?,
        ) {
            if matches!(
                error.downcast_ref::<SessionError>(),
                Some(SessionError::TooManySessions)
            ) {
                return Err(Waiting(Reason::SessionStoreFull).into());
            }
            return Err(error);
        }
        Ok(Some("hello".into()))
    }

    async fn scoped_live_transmit(
        &self,
        work: Work,
        held: Uuid,
        packet: &Envelope,
        written: Option<&AtomicBool>,
    ) -> Result<()> {
        let link = self.scoped_link(work.group, work.recipient).await?;
        self.admit_group_write(work, held).await?;
        self.scoped_write(&link, work.group, work.recipient, packet, written)
            .await
    }

    async fn scoped_copy_write(&self, work: Work, key: PublicKey, now: u64) -> Result<()> {
        let Work {
            group,
            message,
            recipient,
            ..
        } = work;
        let packet = {
            let boxes = self.groupmsg.outboxes.lock().unwrap();
            boxes
                .get(group)
                .and_then(|outbox| outbox.record(&message))
                .and_then(|record| record.row(recipient))
                .and_then(|row| row.packet.clone())
        };
        let Some(packet) = packet else {
            return Ok(());
        };
        // Just before the write: a removal, a block, a refused key or a route clear that landed
        // since the seal stops this copy (an ended scope ends the row; a cleared route waits).
        match self.eligibility(group, recipient) {
            Eligible::Scoped(current) if current == key => {}
            Eligible::End(reason) => {
                self.end_member_rows(group, recipient, reason);
                return Ok(());
            }
            _ => return Ok(()),
        }
        if !self.has_scoped_route(group, recipient) {
            self.with_boxes(|boxes| boxes.wait(group, &message, recipient, Reason::NoRoute, now))?;
            return Ok(());
        }
        let Some(before) =
            self.with_boxes(|boxes| boxes.begin_write(group, &message, recipient, now))?
        else {
            return Ok(());
        };
        let written = AtomicBool::new(false);
        let result = self
            .scoped_live_transmit(work, packet.id, &packet, Some(&written))
            .await;
        let after = outbox::now_ms().unwrap_or(now);
        // D-56: a group-only member is reached only over the route the person set by hand.
        self.copy_left(work, &written, Some(crate::outbox::Left::fixed(now)));
        match result {
            Ok(()) => {
                self.with_boxes(|boxes| boxes.write_done(group, &message, recipient));
                self.scoped_sent.fetch_add(1, Ordering::Relaxed);
                self.groupmsg
                    .counters
                    .written
                    .fetch_add(1, Ordering::Relaxed);
                self.groupmsg
                    .counters
                    .scoped_written
                    .fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(_) if !written.load(Ordering::SeqCst) => {
                let reason = if self.has_scoped_route(group, recipient) {
                    Reason::ConnectFailed
                } else {
                    Reason::NoRoute
                };
                self.with_boxes(|boxes| {
                    boxes.unwritten(group, &message, recipient, before, reason, after)
                })
            }
            Err(_) => {
                self.with_boxes(|boxes| boxes.failed_write(group, &message, recipient, after))
            }
        }
    }

    /// Recovery of a copy that may have been written: ONE ratcheted receipt query in the row's
    /// first round, then the original packet twice (D-23), then the packet and its place are
    /// given back and the row reseals under a fresh ratchet step (GM-R14). A later round sends
    /// no query: a resealed copy of a held item is answered with a receipt anyway, and a plain
    /// query is never allowed on this path, so a query every round would cost a step each and
    /// break the bound of 12 steps per row.
    async fn scoped_copy_recover(&self, work: Work, key: PublicKey, now: u64) -> Result<()> {
        let Work {
            group,
            message,
            recipient,
            ..
        } = work;
        let row = {
            let boxes = self.groupmsg.outboxes.lock().unwrap();
            boxes
                .get(group)
                .and_then(|outbox| outbox.record(&message))
                .and_then(|record| record.row(recipient).cloned())
        };
        let Some(row) = row else {
            return Ok(());
        };
        let Some(packet) = row.packet.clone() else {
            return Ok(());
        };
        match self.eligibility(group, recipient) {
            Eligible::Scoped(current) if current == key => {}
            Eligible::End(reason) => {
                self.end_member_rows(group, recipient, reason);
                return Ok(());
            }
            _ => return Ok(()),
        }
        if !self.has_scoped_route(group, recipient) {
            self.with_boxes(|boxes| boxes.wait(group, &message, recipient, Reason::NoRoute, now))?;
            return Ok(());
        }
        if row.receipt_queries == 0 {
            // The one query of the round is recorded and saved BEFORE the ratchet step is spent:
            // a failed save or a crash cannot let the next pass mint another. An interrupted
            // round falls through to the original-packet redelivery and the reseal.
            self.with_boxes(|boxes| boxes.query_attempt(group, &message, recipient, now))?;
            let mut sent = false;
            if row.reseals == 0
                && let Ok(query) = self
                    .scoped_receipt_query_packet(group, recipient, key, row.delivery_id)
                    .await
            {
                sent = self
                    .scoped_live_transmit(work, packet.id, &query, None)
                    .await
                    .is_ok();
            }
            if sent {
                self.emit(
                    "receipt_request_sent",
                    json!({"message_id": row.delivery_id, "recipient": recipient, "group": group,
                        "path": "scoped"}),
                );
            }
            return Ok(());
        }
        if row.redeliveries < gob::REDELIVERIES_BEFORE_RELEASE {
            // The original packet, as it was sealed. Never the personal redelivery wrapper.
            let sent = self
                .scoped_live_transmit(work, packet.id, &packet, None)
                .await
                .is_ok();
            self.with_boxes(|boxes| boxes.redelivery_attempt(group, &message, recipient, now))?;
            if sent {
                self.emit(
                    "redelivery_sent",
                    json!({"message_id": row.delivery_id, "recipient": recipient, "group": group,
                        "path": "scoped"}),
                );
            }
            return Ok(());
        }
        self.with_boxes(|boxes| boxes.release(group, &message, recipient, now))?;
        self.groupmsg.wake.notify_one();
        Ok(())
    }

    /// The query for a copy, minted in the member's active scoped ratchet. There is no plain
    /// form: without an active session the round simply goes on to the redelivery.
    async fn scoped_receipt_query_packet(
        &self,
        group: NodeId,
        recipient: NodeId,
        key: PublicKey,
        delivery: Uuid,
    ) -> Result<Envelope> {
        let store = self
            .sessions
            .as_ref()
            .ok_or(Waiting(Reason::ScopedUnavailable))?;
        let guard = store.lock_group(recipient, group).await?;
        if self.scoped_authorized(group, recipient).ok() != Some(key)
            || !self.has_scoped_route(group, recipient)
        {
            bail!("the member is no longer reachable on the group-only path");
        }
        let plaintext = Inner::GroupMsgReceiptRequest(GroupMessageReceipt {
            message_id: delivery,
            group_id: group,
        })
        .to_bytes()?;
        let sealed = store.encrypt_locked(&guard, &plaintext)?;
        #[cfg(test)]
        self.groupmsg
            .counters
            .steps_spent
            .fetch_add(1, Ordering::Relaxed);
        self.scoped_secure_packet(group, key, sealed)
    }

    /// Is the ratchet key this packet was sealed under still one of the scope's live sending
    /// keys? Stateless, as the contact path's re-encryption is: it covers a reset, an eviction
    /// and a restart in one place.
    async fn scoped_packet_orphaned(
        &self,
        group: NodeId,
        recipient: NodeId,
        key: PublicKey,
        packet: &Envelope,
    ) -> Result<bool> {
        let Some(store) = &self.sessions else {
            return Ok(true);
        };
        let guard = store.lock_group(recipient, group).await?;
        let live = store.live_sending_keys_locked(&guard)?;
        let Payload::ScopedGroup(scoped) = self.identity.open_sent(key, packet)? else {
            bail!("a saved group-only copy is not a scoped packet");
        };
        let payload = scoped
            .verify_payload(self.identity.public_key(), recipient)?
            .context("a saved group-only copy has no body")?;
        let (header, _) = payload.decode_secure()?;
        Ok(!live.contains(&header.ratchet_pub))
    }

    // ---- receiving ----

    /// The ratcheted form of a copy, a receipt or a query from a group-only member, inside
    /// `receive_scoped_secure` with the scope's lock held and BEFORE the ratchet is committed
    /// (GM-R13): content is saved first and a receipt is confirmed durably first. Returns the
    /// receipt due once the commit is done.
    pub(in crate::node) async fn receive_scoped_group_inner(
        &self,
        peer: NodeId,
        envelope: Uuid,
        record_id: u32,
        inner: Inner,
        lane: super::CatchupLane,
        still_valid: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<ScopedGroupInnerOutcome> {
        // The packet's envelope ID goes to the shared replay log with the same key shape as the
        // contact path (envelope, sender, group, kind): an exact retransmission of a packet whose
        // receive was interrupted before the ratchet committed is charged once, and handled at
        // most three times in all.
        match inner {
            Inner::GroupMsg(copy) => Ok(ScopedGroupInnerOutcome::Receipt(
                self.receive_group_copy_checked(
                    peer,
                    copy,
                    Some(envelope),
                    Via::Scoped,
                    Some(still_valid),
                )
                .await?,
            )),
            Inner::GroupMsgReceipt(receipt) => {
                self.accept_group_receipt(peer, receipt.group_id, receipt.message_id, Via::Scoped);
                Ok(ScopedGroupInnerOutcome::Receipt(None))
            }
            Inner::GroupMsgReceiptRequest(request) => Ok(ScopedGroupInnerOutcome::Receipt(
                self.answer_group_query(
                    peer,
                    request.group_id,
                    request.message_id,
                    Some(envelope),
                    Via::Scoped,
                )
                .await?,
            )),
            catchup
            @ (Inner::GroupMsgHave(_) | Inner::GroupMsgWant(_) | Inner::GroupMsgSync(_)) => {
                let Some(payload) = State::catchup_inner_payload(&catchup) else {
                    bail!("not a group message inner");
                };
                let reply = self
                    .receive_catchup_payload(peer, Via::Scoped, Some(record_id), lane, payload)
                    .await?;
                Ok(ScopedGroupInnerOutcome::CatchUp(reply))
            }
            _ => bail!("not a group message inner"),
        }
    }

    /// Mint the transport receipt for a copy held, on the record the copy arrived on, while the
    /// scope's lock is still held after the commit. The caller sends it once the lock is dropped.
    /// Only a ratchet packet: with no session to answer on, the sender asks again.
    pub(in crate::node) fn mint_scoped_receipt_locked(
        &self,
        store: &SessionStore,
        guard: &ContactGuard,
        group: NodeId,
        key: PublicKey,
        via: u32,
        delivery: Uuid,
    ) -> Option<Envelope> {
        #[cfg(test)]
        if self
            .groupmsg
            .drop_receipts
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return None;
        }
        let record = store.reply_record_locked(guard, Some(via)).ok().flatten()?;
        let plaintext = Inner::GroupMsgReceipt(GroupMessageReceipt {
            message_id: delivery,
            group_id: group,
        })
        .to_bytes()
        .ok()?;
        let sealed = store.encrypt_on_locked(guard, record, &plaintext).ok()?;
        self.scoped_secure_packet(group, key, sealed).ok()
    }

    /// Write a minted receipt over the direct link. A receipt that does not go out is asked for
    /// again by the sender.
    pub(in crate::node) async fn send_scoped_receipt(
        &self,
        group: NodeId,
        peer: NodeId,
        packet: Envelope,
    ) {
        if self
            .scoped_transmit(group, peer, &packet, None)
            .await
            .is_ok()
        {
            self.scoped_sent.fetch_add(1, Ordering::Relaxed);
            self.groupmsg
                .counters
                .receipts_sent
                .fetch_add(1, Ordering::Relaxed);
            self.groupmsg
                .counters
                .scoped_receipts_sent
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A support probe or its answer from a group-only member, plain and signed, after the
    /// proven-link check. An answer is accepted only against a live challenge this node sent to
    /// that exact member. A probe is answered at most once every ten seconds per member, at most
    /// once per envelope, and not at all by a node that cannot take a scoped copy (no ratchet).
    pub(in crate::node) async fn receive_scoped_capability(
        &self,
        group: NodeId,
        peer: NodeId,
        key: PublicKey,
        envelope: Uuid,
        capability: GroupMessageCapability,
    ) -> Result<()> {
        if capability.response {
            if self
                .groupmsg
                .accept_scoped_response(group, peer, &capability)
                .is_some()
            {
                self.poke_group_message_rows(group, peer);
                self.groupmsg.catchup_wake.notify_one();
            }
            return Ok(());
        }
        #[cfg(test)]
        if self.groupmsg.mute.load(Ordering::Relaxed) {
            return Ok(());
        }
        if self.sessions.is_none() {
            self.groupmsg.refuse_on(Via::Scoped, "no_forward_secrecy");
            return Ok(());
        }
        if self.groupmsg.probe_replayed(peer, envelope) {
            self.groupmsg.refuse_on(Via::Scoped, "replayed");
            return Ok(());
        }
        if !self.groupmsg.answer_due(peer) {
            return Ok(());
        }
        self.groupmsg.probe_answered(peer, envelope);
        let payload = Payload::GroupMsgCapability(GroupMessageCapability {
            challenge: capability.challenge,
            response: true,
        });
        let packet =
            self.scoped_packet_to(group, key, ScopedGroupKind::MessageCapability, &payload)?;
        let _ = self.scoped_transmit(group, peer, &packet, None).await;
        Ok(())
    }
}
