//! The endpoint is deliberately separate from received_on and from hop routing.
use super::*;
use crate::internet::retry::Probe;
use crate::internet::service::RouteAnswer;
use pathweft_core::group_invite::InvitationKind;
use std::cell::RefCell;

// Scoped to one destination dispatch, including across task migrations. This
// capability is only consulted by the typed receipt and session-ack senders.
pub(crate) type Reply = (Envelope, Option<Uuid>, Option<NodeId>);
/// Returned when an incoming internet group packet was checked against a stale
/// `StoreRoutes` snapshot so the dispatcher refreshes and retries instead of
/// silently dropping it.
#[derive(Debug)]
pub(crate) struct RoutesStale;
impl std::fmt::Display for RoutesStale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("internet routes stale")
    }
}
impl std::error::Error for RoutesStale {}
tokio::task_local! { static RETURN: RefCell<Vec<Reply>>; }
pub(super) fn group_reply(packet: Envelope, delivery: Uuid, group: NodeId) {
    RETURN.with(|v| v.borrow_mut().push((packet, Some(delivery), Some(group))));
}

#[derive(Clone)]
pub(crate) struct GroupRow {
    pub group: NodeId,
    pub message: [u8; 32],
    pub delivery: Uuid,
    pub packet: Envelope,
    pub expires: u64,
    pub hops: u8,
}

pub(super) fn has_group_reply() -> bool {
    RETURN
        .try_with(|v| v.borrow().iter().any(|r| r.2.is_some()))
        .unwrap_or(false)
}
/// Test only: run `f` as if it handled an internet packet (inside the endpoint's reply scope).
#[cfg(test)]
pub(super) async fn as_internet<T>(f: impl std::future::Future<Output = T>) -> T {
    RETURN.scope(RefCell::new(Vec::new()), f).await
}

pub(super) fn internet_origin() -> bool {
    RETURN.try_with(|_| ()).is_ok()
}

/// A2: at most this many one-shot internet sends wait for each peer, and in all.
pub(crate) const SENDS_PER_PEER: usize = 4;
pub(crate) const SENDS_TOTAL: usize = 64;
/// A2: an unwritten one-shot send is dropped after an hour (seconds).
pub(crate) const SEND_LIFE_S: u64 = 3600;

/// Drop expired sends, then: is there room for one more to `peer`?
fn send_room(sends: &mut VecDeque<InternetSend>, peer: NodeId, now: u64) -> bool {
    sends.retain(|s| s.expires > now);
    sends.len() < SENDS_TOTAL
        && sends
            .iter()
            .filter(|s| s.packet.destination == peer)
            .count()
            < SENDS_PER_PEER
}

/// A2 / E-117: a node-made sealed envelope for an internet peer that is not an outbox row (a
/// group summary in 5B, an invitation request in 5C, or a one-to-one reaction / `Features`
/// message). Kept in memory only, never receipted or redelivered by the publisher.
#[derive(Clone)]
pub(crate) struct InternetSend {
    pub packet: Envelope,
    /// The group the packet speaks for (`None` for a one-to-one send), so the guard can re-check
    /// membership for group traffic (review A M1, E-117).
    pub group: Option<NodeId>,
    /// For an invitation request (5C): which request it is, so the guard can re-check the stage.
    pub request: Option<InternetRequest>,
    pub expires: u64,
}

/// 5C (A8.1): the invitation request a queued send carries: its offer, kind and `Fetch` page.
#[derive(Clone, Copy)]
pub(crate) struct InternetRequest {
    pub offer: Uuid,
    pub kind: InvitationKind,
    pub page: u16,
}

impl Node {
    pub(crate) fn internet_state(&self) -> Arc<State> {
        self.state.clone()
    }

    /// A7: hold internet membership summary starts (the live relay check counts only copies and
    /// receipts). Test builds only.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_internet_starts(&self, hold: bool) {
        self.state
            .hold_internet_starts
            .store(hold, Ordering::Relaxed);
    }

    /// Cancel the waiting group control rows of a group whose members a test gave the log to by
    /// hand, so the membership traffic does not count against the live relay check. Test builds only.
    #[cfg(any(test, feature = "test-support"))]
    pub fn cancel_group_logs_for_test(&self) -> anyhow::Result<usize> {
        self.state
            .outbox
            .lock()
            .unwrap()
            .cancel_group_logs_for_test(crate::outbox::now_ms()?)
    }
}

/// What the installed internet worker can say about one direct send to `peer` right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InternetDirectAnswer {
    /// No internet worker endpoint is installed (internet chat off or not started).
    Absent,
    /// The endpoint has no verified route to this contact.
    NoRoute,
    /// The route exists, but the endpoint is not current right now.
    NotCurrent,
    /// The endpoint is current and has a route to this contact.
    Allowed,
}

impl State {
    pub(crate) fn note_internet_move_out(
        &self,
        message_id: Uuid,
        contact: NodeId,
        envelope_id: Uuid,
        test: bool,
    ) {
        let at_ms = outbox::now_ms().unwrap_or(0);
        self.view.moved_out(
            message_id,
            contact,
            at_ms,
            Some(network_view::MoveOver::Internet),
            test,
        );
        // testing telemetry (E-131): remember the first way on the outbox row itself so a
        // later receipt counts the delivery as internet, also after a restart.
        let _ =
            self.outbox
                .lock()
                .unwrap()
                .note_internet_left(message_id, contact, envelope_id, at_ms);
    }

    pub(crate) fn install_group_endpoint(
        &self,
        endpoint: &Arc<crate::internet::endpoint::Endpoint>,
    ) {
        *self.group_endpoint.lock().unwrap() = Arc::downgrade(endpoint);
        self.groupmsg.wake.notify_one();
        self.item_store_in_note_policy_changed();
        self.item_wake();
        self.internet_reachable_changed();
        // A freshly installed internet session is ready for loading ahead over the internet.
        self.page_ahead_session_ready();
    }
    pub(crate) fn internet_group(&self, group: NodeId, peer: NodeId) -> bool {
        self.internet_group_answer(group, peer) == RouteAnswer::Allowed
    }
    /// The single answer for a group copy: the route answer first, so an untrusted cache is
    /// always `Unknown`, then the local reasons (contact, membership, group size).
    pub(super) fn internet_group_answer(&self, group: NodeId, peer: NodeId) -> RouteAnswer {
        let route = self.internet_route_answer(peer);
        if route == RouteAnswer::Unknown {
            return RouteAnswer::Unknown;
        }
        if self.internet_peer(peer).is_none()
            || self.group_copy_allowed(group, peer).is_err()
            || !self
                .groups
                .group_members(group)
                .is_some_and(|m| m.len() <= 8)
        {
            return RouteAnswer::Refused;
        }
        route
    }
    fn internet_route_answer(&self, peer: NodeId) -> RouteAnswer {
        let Some(e) = self.group_endpoint.lock().unwrap().upgrade() else {
            // A worker being replaced is not a refusal: wait for the new one.
            return RouteAnswer::Unknown;
        };
        // Groups off is a definite refusal, current worker or not: group payloads
        // must not wait for a refresh that cannot allow them.
        if !e.routes.internet_groups() {
            return RouteAnswer::Refused;
        }
        if !e.current() {
            return RouteAnswer::Unknown;
        }
        e.routes.group_route(peer, (e.clock)())
    }
    /// Act on one route answer for a received group payload: take it, drop it with a counter,
    /// or delay it. A stale cache is never a refusal.
    fn internet_take(&self, answer: RouteAnswer) -> Result<bool> {
        match answer {
            RouteAnswer::Allowed => Ok(true),
            RouteAnswer::Refused => {
                self.group_network.drop("internet_unauthorized");
                Ok(false)
            }
            RouteAnswer::Unknown => Err(RoutesStale.into()),
        }
    }
    /// 5E: the common part of the member and contact labels. `None` when there is nothing to
    /// say (D-87 off, no active binding, or the member is blocked).
    fn internet_group_label(&self, peer: NodeId) -> Option<&'static str> {
        let e = self.group_endpoint.lock().unwrap().upgrade()?;
        if !e.current() || !e.routes.internet_groups() || self.internet_peer(peer).is_none() {
            return None;
        }
        let now = (e.clock)();
        let support = e.routes.group_support(peer, now);
        let lacks_groups = e.routes.peer_lacks_groups(peer, now);
        crate::internet::service::group_reach_label(support, lacks_groups)
    }
    /// 5E: the internet label for one other member of `group`. `reachable` is the rule of
    /// `internet_group` without its group-size part.
    pub(crate) fn internet_group_member(
        &self,
        group: NodeId,
        peer: NodeId,
    ) -> Option<&'static str> {
        match self.internet_group_label(peer)? {
            "reachable" if self.group_copy_allowed(group, peer).is_ok() => Some("reachable"),
            "reachable" => None,
            label => Some(label),
        }
    }
    /// 5E: the same labels for a contact row of the Network screen (no group).
    pub(crate) fn internet_contact_reach(&self, peer: NodeId) -> Option<&'static str> {
        self.internet_group_label(peer)
    }
    /// 5E: one saved copy is worth showing: a chat message record, not expired, asked for, and
    /// not finished.
    fn internet_copy_shown(
        kind: crate::groups::message_outbox::Kind,
        expires_at_ms: u64,
        now: u64,
        wanted: bool,
        state: crate::groups::message_outbox::State,
    ) -> bool {
        kind == crate::groups::message_outbox::Kind::Message
            && expires_at_ms / 1000 > now
            && wanted
            && !state.terminal()
    }
    /// 5E: every saved group copy by delivery id, with its message and member, for the delivery
    /// ids the journal still holds. Read only.
    pub(crate) fn group_delivery_copies(
        &self,
        wanted: &std::collections::BTreeSet<Uuid>,
        now: u64,
    ) -> std::collections::BTreeMap<Uuid, crate::internet::publisher::GroupCopy> {
        self.with_boxes(|boxes| {
            let mut copies = std::collections::BTreeMap::new();
            for group in boxes.groups() {
                let Some(outbox) = boxes.get(group) else {
                    continue;
                };
                for record in outbox.records() {
                    for row in &record.deliveries {
                        if !Self::internet_copy_shown(
                            record.kind,
                            record.expires_at_ms,
                            now,
                            wanted.contains(&row.delivery_id),
                            row.state,
                        ) {
                            continue;
                        }
                        copies.insert(
                            row.delivery_id,
                            crate::internet::publisher::GroupCopy {
                                message: record.message,
                                recipient: row.recipient,
                                created_at_ms: record.created_at_ms,
                                seq: record.seq,
                                finished: row.state.terminal(),
                            },
                        );
                    }
                }
            }
            copies
        })
    }
    /// Whether an ordinary (non-group) text has an internet way to `peer` now: the same
    /// rule the publisher applies (`InternetService::target`): a pinned, unblocked contact
    /// with a current relay target. No group capability bit is required, unlike
    /// `internet_membership`. The endpoint lock is released before `internet_peer` takes
    /// the contacts/blocks locks, so no lock is held in the wrong order.
    pub(crate) fn internet_text_way(&self, peer: NodeId) -> bool {
        let endpoint = self.group_endpoint.lock().unwrap().upgrade();
        self.internet_peer(peer).is_some()
            && endpoint.is_some_and(|e| e.routes.relays_for(peer).is_some())
    }

    /// 4.1 rules 1–3 for membership traffic (5B): internet chat on with a current worker, an
    /// active binding to this pinned, unblocked contact, and capability bit 1 both ways (D-87).
    pub(crate) fn internet_membership(&self, peer: NodeId) -> bool {
        self.internet_membership_answer(peer) == RouteAnswer::Allowed
    }
    /// 4.1 rules 1–3 as one answer: an untrusted cache is `Unknown`, never a refusal.
    pub(super) fn internet_membership_answer(&self, peer: NodeId) -> RouteAnswer {
        #[cfg(test)]
        if self.stale_membership_before_lock.load(Ordering::Relaxed)
            && !self.membership_locked.load(Ordering::Relaxed)
        {
            return RouteAnswer::Unknown;
        }
        #[cfg(test)]
        if self.revoked_after_lock.load(Ordering::Relaxed)
            && self.membership_locked.load(Ordering::Relaxed)
        {
            return RouteAnswer::Refused;
        }
        #[cfg(test)]
        if self.stale_membership_after_filter.load(Ordering::Relaxed)
            && self.receipt_filter_ran.load(Ordering::Relaxed)
        {
            return RouteAnswer::Unknown;
        }
        #[cfg(test)]
        if self.hold_internet_membership.load(Ordering::Relaxed) {
            return RouteAnswer::Refused;
        }
        let route = self.internet_route_answer(peer);
        if route == RouteAnswer::Unknown {
            return RouteAnswer::Unknown;
        }
        if self.internet_peer(peer).is_none() {
            return RouteAnswer::Refused;
        }
        route
    }

    /// The internet worker's clock in seconds, while a worker is installed.
    pub(super) fn internet_clock(&self) -> Option<u64> {
        self.group_endpoint
            .lock()
            .unwrap()
            .upgrade()
            .map(|e| (e.clock)())
    }

    /// A2: is there room to queue one more one-shot send to `peer`? Asked before anything is
    /// sealed, so a refusal spends no ratchet step.
    pub(super) fn internet_send_room(&self, peer: NodeId) -> bool {
        let Some(now) = self.internet_clock() else {
            return false;
        };
        send_room(&mut self.internet_sends.lock().unwrap(), peer, now)
    }

    /// A2: queue a sealed one-shot group summary send and wake the publisher. False when there is
    /// no room (the caller gives the message number back).
    pub(super) fn queue_internet_send(&self, packet: Envelope, group: NodeId) -> bool {
        self.queue_internet(packet, Some(group), None)
    }

    /// E-117: the direct internet answer for `peer` without looking at the queue room.
    pub(super) fn internet_direct_answer(&self, peer: NodeId) -> InternetDirectAnswer {
        let endpoint = self.group_endpoint.lock().unwrap().upgrade();
        let Some(endpoint) = endpoint else {
            return InternetDirectAnswer::Absent;
        };
        let Some(key) = self.internet_peer(peer) else {
            return InternetDirectAnswer::NoRoute;
        };
        if !endpoint
            .routes
            .routes()
            .iter()
            .any(|route| route.sender_public_key == key)
            || endpoint.routes.relays_for(peer).is_none()
        {
            return InternetDirectAnswer::NoRoute;
        }
        if !endpoint.current() {
            return InternetDirectAnswer::NotCurrent;
        }
        InternetDirectAnswer::Allowed
    }

    /// E-117: guard for a one-to-one one-shot internet send (reactions, `Features`): the contact
    /// is still known, not blocked, and internet chat has an active route to it. Checked before
    /// sealing and again before every relay write.
    pub(super) fn internet_direct_allowed(&self, peer: NodeId) -> bool {
        self.internet_direct_answer(peer) == InternetDirectAnswer::Allowed
    }

    /// E-117: whether a one-to-one one-shot send may be sealed and queued for `peer` now.
    pub(super) fn internet_direct_room(&self, peer: NodeId) -> bool {
        self.internet_direct_allowed(peer) && self.internet_send_room(peer)
    }

    /// E-117: queue a sealed one-to-one one-shot send (reaction or `Features`) and wake the
    /// publisher.
    pub(super) fn queue_internet_direct(&self, packet: Envelope) -> bool {
        if !self.internet_direct_allowed(packet.destination) {
            return false;
        }
        self.queue_internet(packet, None, None)
    }

    /// 5C (A8.1): queue an invitation request.
    pub(super) fn queue_internet_invitation(
        &self,
        packet: Envelope,
        group: NodeId,
        request: InternetRequest,
    ) -> bool {
        self.queue_internet(packet, Some(group), Some(request))
    }

    fn queue_internet(
        &self,
        packet: Envelope,
        group: Option<NodeId>,
        request: Option<InternetRequest>,
    ) -> bool {
        let Some(now) = self.internet_clock() else {
            return false;
        };
        // The room check and the push share one lock, so concurrent senders cannot overshoot the
        // bounds (review B L1).
        {
            let mut sends = self.internet_sends.lock().unwrap();
            if !send_room(&mut sends, packet.destination, now) {
                return false;
            }
            sends.push_back(InternetSend {
                packet,
                group,
                request,
                expires: now.saturating_add(SEND_LIFE_S),
            });
        }
        self.group_publication.notify_one();
        true
    }

    /// 4.1 rules 1–5 for a summary to `peer` about `group`: reachable over the internet, still a
    /// member the group may exchange with, and a group of at most 8. Checked when the summary is
    /// queued and again before every write (review A M1, review B L2).
    pub(super) fn internet_summary_allowed(&self, peer: NodeId, group: NodeId) -> bool {
        self.internet_membership(peer)
            && self.group_exchange_contact(group, peer).is_ok()
            && self
                .groups
                .group_members(group)
                .is_some_and(|m| m.len() <= 8 && m.contains(&peer))
    }

    /// A2: the one-shot sends that are still due, oldest first. Expired ones leave here.
    pub(crate) fn internet_sends(&self, now: u64) -> Vec<InternetSend> {
        let mut sends = self.internet_sends.lock().unwrap();
        sends.retain(|s| s.expires > now);
        sends.iter().cloned().collect()
    }

    /// A2: a one-shot send leaves the queue once written, or when its guard fails.
    pub(crate) fn finish_internet_send(&self, id: Uuid) {
        self.internet_sends
            .lock()
            .unwrap()
            .retain(|s| s.packet.id != id);
    }

    /// A2 / E-117 guard: a group summary must pass 4.1 rules 1–5, an invitation request must
    /// still be valid for its stage (5C), and a one-to-one send (reaction or `Features`) requires
    /// the contact to remain known, unblocked and reachable over internet chat.
    pub(crate) fn internet_send_due(&self, send: &InternetSend) -> bool {
        match (send.group, &send.request) {
            (Some(group), Some(request)) => self.internet_invitation_due(group, request),
            (Some(group), None) => self.internet_summary_allowed(send.packet.destination, group),
            (None, None) => self.internet_direct_allowed(send.packet.destination),
            (None, Some(_)) => false,
        }
    }

    pub(crate) fn internet_log_rows(&self) -> Vec<outbox::Entry> {
        self.outbox
            .lock()
            .unwrap()
            .internet_log_rows()
            .cloned()
            .collect()
    }

    /// A3: may this pinned-contact group control row go over the internet now? Read again just
    /// before every write. The publisher uses `internet_log_due_as`.
    #[cfg(test)]
    pub(crate) fn internet_log_due(&self, id: Uuid, now_ms: u64) -> bool {
        self.internet_log_due_as(id, now_ms, false)
    }

    /// As `internet_log_due`; `counted` says the row's first internet publication was already
    /// counted against the cap, so it keeps its place there.
    pub(crate) fn internet_log_due_as(&self, id: Uuid, now_ms: u64, counted: bool) -> bool {
        let Some(entry) = self
            .outbox
            .lock()
            .unwrap()
            .internet_log_rows()
            .find(|e| e.packet.id == id)
            .cloned()
        else {
            return false;
        };
        if !entry.internet_log_live(now_ms)
            || entry.state == outbox::DeliveryState::InFlight
            || !entry.internet_attempted()
        {
            return false;
        }
        let peer = entry.packet.destination;
        // Rule 1–3: internet on, active binding, bit 1 both ways.
        if !self.internet_membership(peer) {
            return false;
        }
        let Ok(key) = self.group_contact(peer) else {
            return false;
        };
        let Ok(group) = entry.group_id(&self.identity, key) else {
            return false;
        };
        let Some(members) = self.groups.group_members(group) else {
            return false;
        };
        // Rule 2: a current member, or for an E-70 notice, a removal that still holds. The
        // admin's own batch to the member it removes is an ordinary row: it qualifies while it
        // carries that removal and the removal still holds, as a notice would.
        let allowed = if entry.removal_notice {
            matches!(self.removal_holds(&entry), Ok(true))
        } else {
            self.group_exchange_contact(group, peer).is_ok()
                && (members.contains(&peer) || self.carries_held_removal(&entry, key, group, peer))
        };
        // Rule 3: at most 8 members. Rule 4: no direct group route, or its last local attempt
        // failed (a multi-hop route never carries group rows, so it does not hold this back).
        allowed
            && members.len() <= 8
            && (self.group_direct_hop(peer).is_none() || entry.local_attempt_failed())
            && (counted || self.internet_log_cap(&entry, peer, group))
    }

    /// Does this group control row carry only `peer`'s own removal, still held? Anything else in
    /// it (a later event) would tell a removed member more than its removal, so it does not count.
    fn carries_held_removal(
        &self,
        entry: &outbox::Entry,
        key: PublicKey,
        group: NodeId,
        peer: NodeId,
    ) -> bool {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let Ok((_, events)) = entry.group_events(&self.identity, key) else {
            return false;
        };
        !events.is_empty()
            && events.iter().all(|wire| {
                URL_SAFE_NO_PAD
                    .decode(wire)
                    .ok()
                    .and_then(|bytes| pathweft_core::group::Event::decode(&bytes).ok())
                    .is_some_and(|event| {
                        *event.body() == pathweft_core::group::EventBody::Remove(peer)
                            && self.groups.removal_holds(group, peer, event.id())
                    })
            })
    }

    /// A3 rule 5 / A5 per-pair cap: a row already counted keeps its place; a new one waits for
    /// room (it is never cancelled, and can still go locally). E-70 notices are exempt, except
    /// the ones an answer to the removed peer's summary made: that peer can cause those again.
    fn internet_log_cap(&self, entry: &outbox::Entry, peer: NodeId, group: NodeId) -> bool {
        (entry.removal_notice && !entry.removal_answer)
            || self.internet_cap_room(peer, group, entry.packet.id)
    }

    /// A5: a group control row's first internet publication counts against the pair's cap
    /// (E-70 notices do not, except summary answers).
    pub(crate) fn count_internet_log(&self, id: Uuid) {
        let Some(entry) = self
            .outbox
            .lock()
            .unwrap()
            .internet_log_rows()
            .find(|e| e.packet.id == id)
            .cloned()
        else {
            return;
        };
        let peer = entry.packet.destination;
        if entry.removal_notice && !entry.removal_answer {
            return;
        }
        let Ok(key) = self.group_contact(peer) else {
            return;
        };
        if let Ok(group) = entry.group_id(&self.identity, key) {
            self.count_internet_item(peer, group, id);
        }
    }

    pub(super) fn local_group_route(&self, peer: NodeId) -> bool {
        let configured = self.router.lock().unwrap().next_hop(&peer).is_some();
        configured
            || self.links.group_adapter(peer).is_some()
            || self
                .discovery
                .as_ref()
                .is_some_and(|rt| rt.engine.lock().unwrap().has_route(peer))
    }

    pub(crate) fn live_group_deliveries(&self, now: u64) -> std::collections::BTreeSet<Uuid> {
        self.with_boxes(|boxes| {
            let mut ids = std::collections::BTreeSet::new();
            for group in boxes.groups() {
                if let Some(outbox) = boxes.get(group) {
                    for record in outbox
                        .records()
                        .iter()
                        .filter(|r| r.expires_at_ms / 1000 > now)
                    {
                        ids.extend(
                            record
                                .deliveries
                                .iter()
                                .filter(|d| !d.state.terminal())
                                .map(|d| d.delivery_id),
                        );
                    }
                }
            }
            ids
        })
    }
    pub(crate) fn internet_group_rows(&self) -> Vec<GroupRow> {
        let mut rows = vec![];
        self.with_boxes(|boxes| {
            for group in boxes.groups() {
                let Some(outbox) = boxes.get(group) else {
                    continue;
                };
                for record in outbox.records() {
                    for row in &record.deliveries {
                        if let Some(packet) = &row.packet
                            && row.path.is_contact()
                            && row.last_attempt_ms.is_some()
                        {
                            rows.push(GroupRow {
                                group,
                                message: record.message,
                                delivery: row.delivery_id,
                                packet: packet.clone(),
                                expires: record.expires_at_ms / 1000,
                                hops: record.hops,
                            });
                        }
                    }
                }
            }
        });
        rows
    }
    pub(crate) fn group_due(&self, row: &GroupRow) -> bool {
        use crate::groups::message_outbox::Reason;
        let peer = row.packet.destination;
        if !self.internet_group(row.group, peer) {
            return false;
        }
        let local = self.local_group_route(peer);
        self.with_boxes(|boxes| {
            boxes
                .get(row.group)
                .and_then(|b| b.record(&row.message))
                .and_then(|r| r.row(peer))
                .is_some_and(|d| {
                    d.packet.as_ref().is_some_and(|p| p.id == row.packet.id)
                        && d.path.is_contact()
                        && !d.state.terminal()
                        && d.reason.is_some()
                        && (!local
                            || matches!(
                                d.reason,
                                Some(
                                    Reason::ConnectFailed
                                        | Reason::WriteFailed
                                        | Reason::ReceiptTimeout
                                )
                            ))
                })
        })
    }
    pub(crate) fn start_group_write(&self, row: &GroupRow) -> Result<bool> {
        let Some(_guard) = self
            .groups
            .try_live_message_guard(self.identity.id(), row.group)?
        else {
            return Ok(false);
        };
        if !self.group_due(row) {
            return Ok(false);
        }
        let at_ms = outbox::now_ms().unwrap_or(0);
        self.with_boxes(|b| {
            b.internet_started(
                row.group,
                &row.message,
                row.packet.destination,
                row.packet.id,
                at_ms,
            )
        })
    }
    pub(crate) fn group_probes(&self, row: &GroupRow, probe: Probe) -> Result<Vec<Envelope>> {
        let key = self.group_copy_allowed(row.group, row.packet.destination)?;
        let mut query = self.identity.seal(
            key,
            Payload::GroupMsgReceiptRequest(pathweft_core::GroupMessageReceipt {
                group_id: row.group,
                message_id: row.delivery,
            }),
        )?;
        query.remaining_hops = row.hops;
        let mut packets = vec![query];
        if probe == Probe::QueryAndRedeliver
            && let Some(mut p) = redelivery_packet(&self.identity, key, row.packet.clone(), true)
        {
            p.remaining_hops = row.hops;
            packets.push(p);
        }
        Ok(packets)
    }
    pub(crate) fn internet_identity(&self) -> Arc<Identity> {
        self.identity.clone()
    }
    pub(crate) fn internet_notifications(
        &self,
        group_hints: bool,
    ) -> tokio::sync::mpsc::Receiver<Uuid> {
        self.outbox.lock().unwrap().subscribe_internet(group_hints)
    }
    pub(crate) fn internet_rows(&self) -> Vec<outbox::Entry> {
        self.outbox
            .lock()
            .unwrap()
            .internet_rows()
            .cloned()
            .collect()
    }
    /// D-93 exception: this exact 64-byte key is an already SAVED contact (not an
    /// internet_only temporary pin) and is not blocked.
    pub(crate) fn internet_saved_contact(&self, key: PublicKey) -> bool {
        let id = key.node_id();
        if self.is_blocked(&id) {
            return false;
        }
        let temporary = self.internet_only.lock().unwrap();
        !temporary.contains(&id) && self.contact(&id) == Some(key)
    }

    /// D-142: may this key be pinned now? Stable codes let the app explain a full contact list
    /// and keep the request/approval ready for a person to decide.
    pub(crate) fn internet_pin_check(&self, key: PublicKey) -> Result<()> {
        let id = key.node_id();
        if self.contact(&id) == Some(key) {
            return Ok(());
        }
        if self.public_relay {
            bail!("blocked_or_conflict");
        }
        let blocks = self.blocks.lock().unwrap();
        if blocks.contains(&id) {
            bail!("blocked_or_conflict");
        }
        let contacts = self.contacts.read().unwrap();
        if let Some(existing) = contacts.get(&id) {
            if *existing == key {
                return Ok(());
            }
            bail!("blocked_or_conflict");
        }
        if self.is_identity_conflict(key, &contacts) {
            bail!("blocked_or_conflict");
        }
        if contacts.len() >= MAX_CONTACTS {
            bail!("too_many_contacts");
        }
        Ok(())
    }

    /// Maya's side of a far-apart Approve: pin the requester immediately and enter
    /// FinishingInternet (cleared only by Ravi's first real authenticated traffic or deletion).
    pub(crate) fn internet_pair_finishing(&self, key: PublicKey) -> Result<()> {
        let id = key.node_id();
        if self.contact(&id) == Some(key) {
            return Ok(());
        }
        if self.public_relay {
            bail!("blocked or conflict");
        }
        {
            let blocks = self.blocks.lock().unwrap();
            if blocks.contains(&id) {
                bail!("blocked or conflict");
            }
            let mut temporary = self.internet_only.lock().unwrap();
            let mut contacts = self.contacts.write().unwrap();
            if let Some(existing) = contacts.get(&id) {
                if *existing == key {
                    return Ok(());
                }
                bail!("blocked or conflict");
            }
            if self.is_identity_conflict(key, &contacts) {
                bail!("blocked or conflict");
            }
            if contacts.len() >= MAX_CONTACTS {
                bail!("too_many_contacts");
            }
            contacts.insert(id, key);
            temporary.insert(id);
        }
        let _ = self.pair_clear_forgotten_if_unblocked(id);
        if let Some(rt) = &self.discovery
            && !self.is_blocked(&id)
        {
            rt.engine.lock().unwrap().add_contact(key);
            if self.is_blocked(&id) {
                rt.engine.lock().unwrap().remove_contact(key);
            }
        }
        if self.sessions.is_some() && !self.is_blocked(&id) {
            self.hello_wake.notify_one();
        }
        Ok(())
    }

    /// Ravi's phone verified and stored Maya's Approval: ReadyToFinishInternet exists now.
    pub(crate) fn emit_internet_pending_ready(
        &self,
        pin: PublicKey,
        invite_id: [u8; 32],
        name: &str,
    ) {
        self.emit(
            "internet_pending_ready",
            json!({
                "contact": pin.node_id(),
                "public_key": pin,
                "name": name,
                "invite_id": hex::encode(invite_id),
            }),
        );
    }

    pub(crate) fn attach_internet(
        self: &Arc<Self>,
        store: crate::internet::transport_store::TransportStore,
    ) {
        store.attach(self);
        *self.internet_store.lock().unwrap() = Some(store);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let state = self.clone();
            handle.spawn(async move {
                state.pair_sweep_forgotten_internet().await;
                state.pair_apply_declines().await;
                state.pair_auto_finish_ready().await;
            });
        }
    }

    pub(super) async fn internet_revoke(&self, id: NodeId, block: Option<bool>) -> Result<()> {
        let store = self.internet_store.lock().unwrap().clone();
        if let Some(store) = store {
            if block.is_none() && self.blocks.lock().unwrap().is_local_only(id) {
                return Ok(());
            }
            let known = store.contact_change(id, block).await?;
            if block == Some(true) {
                let mut blocks = self.blocks.lock().unwrap();
                if known {
                    blocks.clear_local_only(id)?;
                } else {
                    blocks.mark_local_only(id)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn remove_internet_pin(&self, id: NodeId) {
        let mut temporary = self.internet_only.lock().unwrap();
        if temporary.remove(&id) {
            let key = self.contacts.write().unwrap().remove(&id);
            if let (Some(key), Some(rt)) = (key, &self.discovery)
                && !self.mailbox_route_contacts.read().unwrap().contains(&id)
                && self.mailbox_route_key != Some(key)
            {
                rt.engine.lock().unwrap().remove_contact(key);
            }
        }
    }

    pub(crate) fn internet_blocked(&self, id: NodeId) -> bool {
        self.is_blocked(&id)
    }

    pub(crate) fn permits_internet(&self, key: PublicKey) -> bool {
        let contacts = self.contacts.read().unwrap();
        !self.public_relay
            && !self.is_identity_conflict(key, &contacts)
            && (contacts.contains_key(&key.node_id()) || contacts.len() < MAX_CONTACTS)
    }

    fn is_identity_conflict(&self, key: PublicKey, contacts: &HashMap<NodeId, PublicKey>) -> bool {
        let own = self.identity.public_key();
        key == own
            || contacts.values().chain([&own]).any(|p| {
                *p != key
                    && (p.enc_bytes() == key.enc_bytes() || p.sign_bytes() == key.sign_bytes())
            })
    }

    // Serialized with explicit adds. Only remove pins installed by this service.
    pub(crate) fn replace_internet_pins(&self, keys: Vec<PublicKey>) {
        // Leave out blocked and forgotten keys before touching `internet_only` / `contacts`
        // so lock order stays `blocks` / `forgotten` before `internet_only` -> `contacts`.
        let forgotten = self.pair_forgotten_set();
        let keys: Vec<PublicKey> = keys
            .into_iter()
            .filter(|k| {
                let id = k.node_id();
                !self.is_blocked(&id) && !forgotten.contains(&id)
            })
            .collect();
        let mut temporary = self.internet_only.lock().unwrap();
        let ids: HashSet<_> = keys.iter().map(|p| p.node_id()).collect();
        // Route maintenance may repeat. Skip the write lock when nothing changes.
        {
            let contacts = self.contacts.read().unwrap();
            if temporary.iter().all(|id| ids.contains(id))
                && keys
                    .iter()
                    .all(|k| contacts.get(&k.node_id()).is_some_and(|p| p == k))
            {
                return;
            }
        }
        let mut contacts = self.contacts.write().unwrap();
        let mut removed = Vec::new();
        temporary.retain(|id| {
            if ids.contains(id) {
                return true;
            }
            if let Some(key) = contacts.remove(id) {
                removed.push(key);
            }
            false
        });
        let mut added = Vec::new();
        for key in keys {
            let id = key.node_id();
            if !self.public_relay
                && !contacts.contains_key(&id)
                && contacts.len() < MAX_CONTACTS
                && !self.is_identity_conflict(key, &contacts)
            {
                contacts.insert(id, key);
                temporary.insert(id);
                added.push(key);
            }
        }
        drop(contacts);
        drop(temporary);
        if let Some(rt) = &self.discovery {
            for key in removed {
                if !self
                    .mailbox_route_contacts
                    .read()
                    .unwrap()
                    .contains(&key.node_id())
                    && self.mailbox_route_key != Some(key)
                {
                    rt.engine.lock().unwrap().remove_contact(key);
                }
            }
            for &key in &added {
                if !self.is_blocked(&key.node_id()) {
                    rt.engine.lock().unwrap().add_contact(key);
                }
            }
        }
        if !added.is_empty() {
            self.hello_wake.notify_one();
        }
    }

    pub(crate) fn internet_peer(&self, id: NodeId) -> Option<PublicKey> {
        self.contact(&id)
            .filter(|_| !self.is_blocked(&id) && !self.is_scoped_sender(&id))
    }
    pub(crate) fn internet_eligible(&self, packet: &Envelope, now: u64) -> bool {
        // Release the router lock before taking the discovery engine lock.
        let routed = self
            .router
            .lock()
            .unwrap()
            .next_hop(&packet.destination)
            .is_some();
        let route = routed
            || self
                .discovery
                .as_ref()
                .is_some_and(|rt| rt.engine.lock().unwrap().has_route(packet.destination));
        self.outbox.lock().unwrap().internet_rows().any(|e| {
            e.packet.id == packet.id
                && e.internet_due(now, route)
                && (self.discovery.is_none() || e.internet_attempted())
        })
    }
    /// Whether `id` names a membership log row this node sent to `source`, with no
    /// membership read: the caller takes the three-way answer itself.
    pub(super) fn internet_receipt_log_target(&self, source: NodeId, id: Uuid) -> bool {
        self.outbox
            .lock()
            .unwrap()
            .internet_log_rows()
            .any(|e| e.message_id() == id && e.packet.destination == source)
    }
    pub(super) fn internet_receipt_target(&self, source: NodeId, id: Uuid) -> bool {
        // Lock order: `internet_membership` takes contacts and blocks, which come before the
        // outbox everywhere else, so it must not run under the outbox lock (5B-1 review H1).
        let member = self.internet_membership(source);
        let outbox = self.outbox.lock().unwrap();
        outbox
            .internet_rows()
            .any(|e| e.message_id() == id && e.packet.destination == source)
            || (member
                && outbox
                    .internet_log_rows()
                    .any(|e| e.message_id() == id && e.packet.destination == source))
    }
    /// LOW f: a far-apart finish receipt carries the deterministic id of the invite whose
    /// `FinishingInternet` row it clears, so it is not dropped for having no outbox target.
    async fn pair_finish_receipt_matches(&self, source: NodeId, message_id: Uuid) -> bool {
        let store = self.internet_store.lock().unwrap().clone();
        let Some(store) = store else {
            return false;
        };
        let now = crate::outbox::now_ms().map(|ms| ms / 1000).unwrap_or(0);
        match store.finishing_internet_rows(now).await {
            Ok(rows) => rows.iter().any(|row| {
                row.public_key.node_id() == source
                    && crate::node::pair::finish_receipt_id(row.invite_id) == message_id
            }),
            Err(_) => false,
        }
    }

    pub(super) fn internet_known(&self, source: NodeId, id: Uuid) -> Result<bool> {
        Ok(self
            .inbox
            .lock()
            .unwrap()
            .personal_index()?
            .any(|(peer, msg, _)| peer == source && msg == id))
    }
    pub(super) async fn endpoint_reply(
        &self,
        packet: Envelope,
        receipt_for: Option<Uuid>,
    ) -> Result<bool> {
        if internet_origin() {
            RETURN.with(|v| v.borrow_mut().push((packet, receipt_for, None)));
            Ok(true)
        } else {
            self.originate(packet, None).await
        }
    }

    pub(crate) async fn internet_probe(
        &self,
        row: &outbox::Entry,
        probe: Probe,
        now: u64,
    ) -> Result<Vec<Envelope>> {
        let peer = row.packet.destination;
        let key = self.internet_peer(peer).context("inactive")?;
        let mut packets = Vec::new();
        // The peer consumes a Secure request only once. Subsequent queries
        // follow the local recovery policy and ask for the stored receipt.
        if probe == Probe::QueryAndRedeliver {
            packets.push(self.identity.seal(
                key,
                Payload::ReceiptRequest {
                    message_id: row.message_id(),
                },
            )?);
        } else if let Some(query) = self
            .build_query(peer, key, row.message_id(), now, None, true)
            .await?
        {
            packets.push(query);
            // Count the send so a minted Secure query goes once and later
            // probes ask for the stored receipt, as on the local path.
            self.outbox
                .lock()
                .unwrap()
                .query_attempt(row.message_id(), now, None)?;
        }
        if probe == Probe::QueryAndRedeliver
            && let Some(retry) = redelivery_packet(&self.identity, key, row.packet.clone(), false)
        {
            packets.push(retry);
        }
        Ok(packets)
    }

    /// A plain `GroupEvents` or `GroupHave` over the internet, as the local direct path takes
    /// it. A summary has no receipt to repeat, so a replay of the same envelope is dropped by
    /// the router's seen set. A taken batch is receipted through the endpoint.
    async fn internet_group_log(
        &self,
        key: PublicKey,
        packet: &Envelope,
        body: Payload,
    ) -> Result<()> {
        let scope = groupnet::group_id(&body);
        if matches!(body, Payload::GroupHave { .. })
            && !self.router.lock().unwrap().confirm_delivery(packet.id)
        {
            return Ok(());
        }
        if self
            .receive_group(packet.source, packet, packet.id, body, true)
            .await?
            .receipt()
        {
            self.group_receipt(key, packet.id, None, scope).await?;
        }
        Ok(())
    }

    pub(crate) async fn receive_internet(&self, packet: Envelope) -> Result<Vec<Reply>> {
        RETURN
            .scope(RefCell::new(Vec::new()), async {
                self.internet_destination(packet).await?;
                Ok(RETURN.with(|v| v.take()))
            })
            .await
    }
    async fn internet_destination(&self, mut packet: Envelope) -> Result<()> {
        if packet.destination != self.identity.id() {
            return Ok(());
        }
        let source = packet.source;
        let Some(key) = self.internet_peer(source) else {
            return Ok(());
        };
        let Ok(Some(mut body)) = self.open_incoming(key, &packet) else {
            return Ok(());
        };
        let mut retry = None;
        if let Payload::Redelivery { packet: original } = body {
            if original.source != source
                || original.destination != packet.destination
                || original.id == packet.id
            {
                return Ok(());
            }
            retry = Some(packet.id);
            packet = original;
            let Ok(Some(inner)) = self.open_incoming(key, &packet) else {
                return Ok(());
            };
            body = inner;
        }
        // Authenticated internet message: wake an early stored-copy retry when this
        // is the first one after a quiet period, and look at stored-copy offers now.
        self.item_store_in_note_internet_message();
        self.item_store_note_internet_message(source);
        match body {
            Payload::GroupMsg(ref c) => {
                if self.internet_take(self.internet_group_answer(c.group_id, source))? {
                    self.receive_group_family(key, &packet, body, groupmsg::CatchupLane::NonDirect)
                        .await
                } else {
                    Ok(())
                }
            }
            Payload::GroupMsgReceipt(ref r) | Payload::GroupMsgReceiptRequest(ref r)
                if retry.is_none() =>
            {
                if self.internet_take(self.internet_group_answer(r.group_id, source))? {
                    self.receive_group_family(key, &packet, body, groupmsg::CatchupLane::NonDirect)
                        .await
                } else {
                    Ok(())
                }
            }
            // 5B (A4): membership from a pinned internet contact with bit 1 counts as direct.
            // Authorised by the group code's own checks (not 4.1 rule 4), so D-81 still works.
            Payload::GroupEvents { .. } | Payload::GroupHave { .. } => {
                if self.internet_take(self.internet_membership_answer(source))? {
                    self.internet_group_log(key, &packet, body).await
                } else {
                    Ok(())
                }
            }
            // 5C (A8.2, A9): a plain invitation request or answer, never inside a redelivery.
            Payload::GroupInvitation(invite) if retry.is_none() => {
                if self.internet_take(self.internet_membership_answer(source))? {
                    self.internet_invitation(key, &packet, invite).await
                } else {
                    Ok(())
                }
            }
            Payload::Text { .. } => {
                self.accept_text(key, &packet, retry).await?;
                Ok(())
            }
            // delivery check (D-94): reserved-channel check texts before a session exists.
            Payload::AppText { ref channel, .. }
                if self.check.hook2_allows() && check::is_check_channel(channel) =>
            {
                self.accept_text(key, &packet, retry).await?;
                Ok(())
            }
            Payload::Hello { id, hk_public } => {
                self.accept_hello(key, &packet, retry, id, hk_public)
                    .await?;
                Ok(())
            }
            Payload::Secure { .. } => {
                self.accept_secure_link(key, &packet, &body, retry, None)
                    .await
            }
            Payload::SessionReset {
                failed_ratchet_pub,
                reason,
                hello_floor,
            } => {
                self.accept_reset(key, &packet, retry, failed_ratchet_pub, reason, hello_floor)
                    .await
            }
            Payload::Receipt { message_id } if retry.is_none() => {
                if self.internet_receipt_target(source, message_id) {
                    self.accept_receipt_over(
                        message_id,
                        source,
                        packet.id,
                        Some(network_view::MoveOver::Internet),
                    )?;
                    self.pair_real_contact_traffic(key, "receipt").await;
                } else if self.pair_finish_receipt_matches(source, message_id).await {
                    self.pair_real_contact_traffic(key, "receipt").await;
                }
                Ok(())
            }
            Payload::ReceiptRequest { message_id }
                if retry.is_none()
                    && self.internet_membership(source)
                    && self.group_network.knows_receipt(source, message_id) =>
            {
                self.group_receipt(key, message_id, None, None).await
            }
            Payload::ReceiptRequest { message_id } if retry.is_none() => {
                let mut known = self.internet_known(source, message_id)?
                    || self.check_was_received(source, message_id);
                if !known && let Some(sessions) = &self.sessions {
                    known = sessions.hello_accepted_envelope(source, message_id).await?;
                }
                if known {
                    self.answer_receipt(key, source, message_id, None).await?
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::message_outbox::{Kind, State as OutboxState};

    #[test]
    fn internet_copy_shown_filters_kind_expiry_wanted_and_finished() {
        let shown = State::internet_copy_shown;
        assert!(shown(Kind::Message, 10_000, 5, true, OutboxState::Queued));
        // A retraction record has no chat delivery row.
        assert!(!shown(Kind::Retract, 10_000, 5, true, OutboxState::Queued));
        // Expired at or before now, as live_group_deliveries counts it.
        assert!(!shown(Kind::Message, 5_000, 5, true, OutboxState::Queued));
        assert!(!shown(Kind::Message, 10_000, 5, false, OutboxState::Queued));
        // A finished copy is known only from the group outbox, so it is never shown.
        assert!(!shown(
            Kind::Message,
            10_000,
            5,
            true,
            OutboxState::Delivered
        ));
        assert!(!shown(
            Kind::Message,
            10_000,
            5,
            true,
            OutboxState::Cancelled
        ));
    }
}
