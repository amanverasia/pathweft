//! First-send check after a re-admission (§4.4). The catalog walk and this
//! collection share the transport, pacing and ratchet reservations, not a
//! cursor or an answer slot. Only the completed result goes to group-state.
use super::*;
use crate::groups::admission::Rejoin;
use pathweft_core::NumberProof;

#[derive(Clone, Copy)]
enum Status {
    Pending,
    Awaiting(Uuid, RequestBinding),
    Answered,
}

struct Attempt {
    via: Via,
    status: Status,
    failures: u8,
    retry_at: Option<Instant>,
    waiting_receive: bool,
}

impl Attempt {
    fn new(via: Via) -> Self {
        Self {
            via,
            status: Status::Pending,
            failures: 0,
            retry_at: None,
            waiting_receive: false,
        }
    }
}

pub(super) struct Collection {
    rejoin: Rejoin,
    armed: bool,
    peers: BTreeMap<NodeId, Attempt>,
    deadline: Option<Instant>,
    probe_at: Option<Instant>,
    /// None means no answer, Some(0) an authenticated empty answer.
    highest: Option<u64>,
    // Independent of routes and retry state. Remember the first request so
    // cancelling an unwritten retry cannot erase an earlier dispatch.
    unanswered: BTreeMap<NodeId, Uuid>,
    full_window: bool,
    save_retry: Option<Instant>,
}

impl Collection {
    fn new(rejoin: Rejoin) -> Self {
        Self {
            rejoin,
            armed: true,
            peers: BTreeMap::new(),
            deadline: None,
            probe_at: None,
            highest: None,
            unanswered: BTreeMap::new(),
            full_window: false,
            save_retry: None,
        }
    }

    fn can_finish_early(&self) -> bool {
        !self.full_window && self.highest.is_some() && self.unanswered.is_empty()
    }

    fn confirm_early(&mut self, floor: u64, reliable: bool) -> bool {
        if !reliable || self.highest != Some(floor) || !self.can_finish_early() {
            self.full_window = true;
            return false;
        }
        // Close reply admission under the same lock as the final floor check.
        self.deadline = Some(Instant::now());
        true
    }

    pub(super) fn next_wait(&self) -> Option<Instant> {
        if !self.armed || self.save_retry.is_some() {
            return self.save_retry;
        }
        self.peers
            .values()
            .filter_map(|peer| peer.retry_at)
            .chain(self.deadline)
            .chain(self.probe_at)
            .min()
    }

    pub(super) fn probing(&self) -> bool {
        self.armed && self.save_retry.is_none()
    }

    pub(super) fn schedule_probe(&mut self, now: Instant, needed: bool) {
        if !needed {
            self.probe_at = None;
        } else if self.probe_at.is_none_or(|due| due <= now) {
            self.probe_at = Some(now + PROBE_INTERVAL);
        }
    }

    fn expire(
        &mut self,
        peers: &mut HashMap<NodeId, PeerCatchUp>,
        now: Instant,
        cooldown: Duration,
    ) {
        for (&peer, attempt) in &mut self.peers {
            if !matches!(attempt.status, Status::Pending) || attempt.failures > 0 {
                peers.entry(peer).or_default().number_cooldown = Some(now + cooldown);
            }
            *attempt = Attempt::new(attempt.via);
        }
        self.unanswered.clear();
        self.full_window = false;
        self.deadline = None;
        self.probe_at = None;
        self.armed = false;
    }

    pub(super) fn contact_changed(&mut self, peer: NodeId, lost: bool) {
        if self
            .peers
            .get(&peer)
            .is_some_and(|row| row.via == Via::Contact)
        {
            if lost {
                self.peers.remove(&peer);
            } else {
                // A configured direct route can be replaced without a
                // separate disconnected notification. Keep its cooldown.
                self.armed = true;
            }
        }
    }

    pub(super) fn received(&mut self, peer: NodeId) -> bool {
        if let Some(row) = self.peers.get_mut(&peer)
            && row.waiting_receive
        {
            row.waiting_receive = false;
            row.retry_at = None;
            return true;
        }
        false
    }

    pub(super) fn register(
        &mut self,
        seed: &RequestSeed,
        peer: NodeId,
        id: Uuid,
        binding: RequestBinding,
        wait: Duration,
    ) -> bool {
        let now = Instant::now();
        if !matches!(seed, RequestSeed::Number(rejoin) if self.rejoin == *rejoin)
            || !self.armed
            || self.deadline.is_some_and(|end| now >= end)
        {
            return false;
        }
        let Some(row) = self.peers.get_mut(&peer) else {
            return false;
        };
        if !matches!(row.status, Status::Pending) {
            return false;
        }
        // Register before transmit: an immediate answer must find its exact
        // request. Later suppliers and retries never extend this window.
        self.deadline.get_or_insert(now + wait);
        self.unanswered.entry(peer).or_insert(id);
        row.status = Status::Awaiting(id, binding);
        true
    }

    pub(super) fn unregister(&mut self, peer: NodeId, id: Uuid) {
        // The transport unregisters only when no frame was written.
        if self.unanswered.get(&peer) == Some(&id) {
            self.unanswered.remove(&peer);
        }
        if let Some(row) = self.peers.get_mut(&peer)
            && matches!(row.status, Status::Awaiting(expected, _) if expected == id)
        {
            row.status = Status::Pending;
        }
    }

    pub(super) fn awaiting(&self, id: Uuid) -> bool {
        self.peers
            .values()
            .any(|row| matches!(row.status, Status::Awaiting(expected, _) if id == expected))
    }

    pub(super) fn belongs_to(&self, current: Option<Rejoin>) -> bool {
        current == Some(self.rejoin)
    }

    pub(super) fn matches(&self, peer: NodeId, id: Uuid, via: Via, record: Option<u32>) -> bool {
        let Some(row) = self.peers.get(&peer) else {
            return false;
        };
        let Status::Awaiting(expected, binding) = row.status else {
            return false;
        };
        id == expected
            && via == row.via
            && self.deadline.is_some_and(|end| Instant::now() < end)
            && match (via, record) {
                (Via::Contact, None) => binding == RequestBinding::ContactPlain,
                (Via::Contact, Some(rid)) => binding == RequestBinding::ContactRatchet(rid),
                (Via::Scoped, Some(rid)) => binding == RequestBinding::Scoped(rid),
                _ => false,
            }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Report {
    group: NodeId,
    peer: NodeId,
    via: Via,
    record: Option<u32>,
    id: Uuid,
    floor: u64,
}

impl CatchUpRuntime {
    pub(super) fn number_priority(&self, group: NodeId, peer: NodeId, via: Via) -> bool {
        #[cfg(test)]
        if self.force_number_priority == Some(peer) {
            return true;
        }
        self.groups.iter().any(|(other, state)| {
            (*other == group || via == Via::Contact)
                && state.numbers.as_ref().is_some_and(|check| {
                    check.armed
                        && check.save_retry.is_none()
                        && check.peers.get(&peer).is_some_and(|row| {
                            row.via == via
                                && !matches!(row.status, Status::Answered)
                                && row.failures < REQUEST_ATTEMPTS
                                && state
                                    .peers
                                    .get(&peer)
                                    .and_then(|p| p.number_cooldown)
                                    .is_none_or(|until| Instant::now() >= until)
                        })
                })
        })
    }
}

impl State {
    #[cfg(test)]
    pub(crate) fn check_number_transitions_test(&self, group: NodeId, peer: NodeId) {
        let rejoin = self
            .groups
            .unchecked_rejoin(group, self.identity.id())
            .unwrap();
        let mut check = Collection::new(rejoin);
        check.highest = Some(1); // Another member already answered.
        check.peers.insert(peer, Attempt::new(Via::Contact));
        assert!(check.can_finish_early()); // Never dispatched.
        let register = |check: &mut Collection, id| {
            assert!(check.register(
                &RequestSeed::Number(rejoin),
                peer,
                id,
                RequestBinding::ContactPlain,
                Duration::from_secs(45)
            ));
        };
        let id = Uuid::new_v4();
        register(&mut check, id);
        check.unregister(peer, id);
        assert!(check.can_finish_early()); // No bytes written.
        register(&mut check, Uuid::new_v4());
        check.contact_changed(peer, true);
        assert!(!check.can_finish_early());
        check.peers.insert(peer, Attempt::new(Via::Contact));
        let retry = Uuid::new_v4();
        register(&mut check, retry);
        check.unregister(peer, retry);
        let row = check.peers.get_mut(&peer).unwrap();
        row.failures = REQUEST_ATTEMPTS;
        row.retry_at = Some(Instant::now() + Duration::from_secs(60));
        assert!(!check.can_finish_early());
        check.unanswered.remove(&peer);
        let captured = check.highest.unwrap();
        assert!(check.can_finish_early());
        check.highest = Some(2); // Between capture and the store read returning.
        assert!(!check.confirm_early(captured, true));
        assert_eq!(check.highest, Some(2));
        assert!(!check.can_finish_early());
    }

    #[cfg(test)]
    pub(crate) fn number_report_test(&self, group: NodeId) -> Option<u64> {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)?
            .numbers
            .as_ref()?
            .highest
    }

    #[cfg(test)]
    pub(crate) fn expire_numbers_test(&self, group: NodeId) {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let check = runtime.group_mut(group).numbers.as_mut().unwrap();
        assert!(check.deadline.is_some());
        check.deadline = Some(Instant::now());
        drop(runtime);
        self.groupmsg.catchup_wake.notify_one();
    }

    pub(in crate::node::groupmsg) fn request_number_check(&self, group: NodeId) {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let cooldown = runtime.timing.failed_cooldown;
        let state = runtime.group_mut(group);
        if let Some(check) = &mut state.numbers {
            // The worker may still be draining direct dials at the deadline.
            // Don't lose an explicit attempt made after the window closed.
            if check.highest.is_none() && check.deadline.is_some_and(|end| Instant::now() >= end) {
                check.expire(&mut state.peers, Instant::now(), cooldown);
            }
            check.armed = true;
        }
        drop(runtime);
        self.groupmsg.catchup_wake.notify_one();
    }

    /// A live window still counts if the route vanished after dispatch.
    /// Before dispatch include reachable peers awaiting a capability probe,
    /// but never wait through a failed peer's hour-long cooldown.
    pub(in crate::node) fn checking_numbers(&self, group: NodeId) -> bool {
        let owner = self.identity.id();
        let Some(rejoin) = self.groups.unchecked_rejoin(group, owner) else {
            return false;
        };
        if !self.protected_links {
            return false;
        }
        let eligible = self.eligible_suppliers(group, owner);
        let runtime = self.groupmsg.catchup.lock().unwrap();
        let Some(state) = runtime.groups.get(&group) else {
            return !eligible.is_empty();
        };
        if let Some(check) = &state.numbers
            && check.rejoin == rejoin
        {
            if !check.probing() {
                return false;
            }
            if let Some(end) = check.deadline {
                return Instant::now() < end || check.highest.is_some();
            }
        }
        eligible.iter().any(|peer| {
            state
                .peers
                .get(peer)
                .and_then(|row| row.number_cooldown)
                .is_none_or(|until| until <= Instant::now())
        })
    }

    /// The running collection's deadline for this group's current re-join, if
    /// one has been dispatched.
    fn number_deadline(&self, group: NodeId) -> Option<Instant> {
        let rejoin = self.groups.unchecked_rejoin(group, self.identity.id())?;
        let runtime = self.groupmsg.catchup.lock().unwrap();
        let check = runtime.groups.get(&group)?.numbers.as_ref()?;
        (check.rejoin == rejoin).then_some(check.deadline).flatten()
    }

    /// No send or membership lock is held. The normal commit path checks
    /// membership and the durable floor again after the worker saves it.
    pub(in crate::node::groupmsg) async fn wait_for_numbers(&self, group: NodeId) -> Result<()> {
        let owner = self.identity.id();
        let Some(rejoin) = self.groups.unchecked_rejoin(group, owner) else {
            return Ok(());
        };
        self.request_number_check(group);
        // The collection's deadline starts at its first registered request,
        // which can come a little after this send (a capability probe or a
        // paced lane). Follow that deadline, plus time to save the result, and
        // never wait longer than NUMBER_WAIT_CAP when nothing is dispatched.
        #[cfg(not(test))]
        let cap = Instant::now() + NUMBER_WAIT_CAP;
        #[cfg(test)]
        let cap = Instant::now() + self.groupmsg.catchup.lock().unwrap().timing.number_wait_cap;
        while self.checking_numbers(group) {
            let end = self
                .number_deadline(group)
                .map_or(cap, |deadline| (deadline + Duration::from_secs(2)).min(cap));
            if Instant::now() >= end || self.groups.unchecked_rejoin(group, owner) != Some(rejoin) {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        ensure!(
            self.groups.unchecked_rejoin(group, owner).is_none(),
            crate::groups::admission::NUMBER_WAIT
        );
        Ok(())
    }

    pub(super) fn stage_number_reply(
        &self,
        group: NodeId,
        peer: NodeId,
        id: Uuid,
        via: Via,
        record: Option<u32>,
        proof: Option<&NumberProof>,
    ) -> Option<CatchupEffect> {
        let floor = match proof {
            None => 0,
            Some(proof) => {
                let decoded = proof.decode(group).ok().filter(|item| {
                    let signed = item.signed();
                    signed.author() == self.identity.id()
                        && signed.seq().checked_add(1).is_some()
                        && signed.verify(&self.identity.public_key())
                });
                let Some(item) = decoded else {
                    self.groupmsg.malformed(peer, group);
                    self.groupmsg.catchup.lock().unwrap().stats.malformed += 1;
                    self.groupmsg.refuse_on(via, "invalid_number_proof");
                    return None;
                };
                item.signed().seq()
            }
        };
        Some(CatchupEffect {
            inner: EffectKind::Number(Report {
                group,
                peer,
                via,
                record,
                id,
                floor,
            }),
        })
    }

    /// A reply only counts after its receive commits, and never restores an
    /// own-authored item or changes the walk's awaiting phase.
    pub(super) fn apply_number_reply(&self, report: Report) {
        let Report {
            group,
            peer,
            via,
            record,
            id,
            floor,
        } = report;
        if self.is_blocked(&peer)
            || !self.supplier_ready_v2(group, peer)
            || !self.catchup_authorized(group, peer, via)
            || (via == Via::Contact && self.group_direct_hop(peer).is_none())
        {
            return;
        }
        let current = self.groups.unchecked_rejoin(group, self.identity.id());
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let Some(check) = runtime
            .groups
            .get_mut(&group)
            .and_then(|state| state.numbers.as_mut())
        else {
            return;
        };
        if !check.belongs_to(current) || !check.matches(peer, id, via, record) {
            return;
        }
        check.peers.get_mut(&peer).unwrap().status = Status::Answered;
        check.unanswered.remove(&peer);
        check.highest = Some(check.highest.unwrap_or_default().max(floor));
        self.groupmsg.catchup_wake.notify_one();
        if let Some(rid) = record {
            runtime.clear_record_request_for_reply(
                peer,
                (via == Via::Scoped).then_some(group),
                rid,
                id,
            );
        }
    }

    /// Confirm the last send this process saw durably reserved and queued.
    /// message_job raises the store floor to the forget note, if present.
    /// A marker-only note or a seeded outbox alone cannot qualify.
    async fn reliable_number_floor(&self, group: NodeId, highest: u64) -> bool {
        let Some((_, seq)) = self
            .groupmsg
            .committed_numbers
            .lock()
            .unwrap()
            .iter()
            .find(|(id, _)| *id == group)
            .copied()
        else {
            return false;
        };
        if highest > seq {
            return false;
        }
        let boxes = Arc::clone(&self.groupmsg.outboxes);
        let admission = Arc::clone(&self.groups.admission);
        self.groups
            .message_job(
                Arc::clone(&self.identity),
                group,
                || false,
                move |store, _, _| {
                    let note = admission.message_note(group);
                    let queued = boxes
                        .lock()
                        .unwrap()
                        .get(group)
                        .map(|row| row.enqueued_through());
                    Ok(store.next_seq() - 1 == seq && (note == Some(seq) || queued == Some(seq)))
                },
            )
            .await
            .unwrap_or(false)
    }

    /// Number reports concern only our own signatures, not historical
    /// eligibility for messages. An eligible pinned member can answer empty
    /// even if it blocks our membership summaries (§4.4, §4.5).
    pub(super) async fn drive_numbers(self: &Arc<Self>, group: NodeId) {
        let owner = self.identity.id();
        let Some(rejoin) = self.groups.unchecked_rejoin(group, owner) else {
            if let Some(state) = self.groupmsg.catchup.lock().unwrap().groups.get_mut(&group) {
                state.numbers = None;
            }
            return;
        };
        let mut ready = BTreeMap::new();
        if self.protected_links {
            for peer in self.eligible_suppliers(group, owner) {
                if self.supplier_ready_v2(group, peer) {
                    let via = if self.contact(&peer).is_some() {
                        Via::Contact
                    } else {
                        Via::Scoped
                    };
                    ready.insert(peer, via);
                }
            }
        }
        let now = Instant::now();
        let mut dispatch = Vec::new();
        let mut early = false;
        let finish = {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            let timing = runtime.timing;
            let state = runtime.group_mut(group);
            if state
                .numbers
                .as_ref()
                .is_none_or(|check| check.rejoin != rejoin)
            {
                state.numbers = Some(Collection::new(rejoin));
            }
            let check = state.numbers.as_mut().unwrap();
            if check.save_retry.is_some_and(|until| now < until) {
                return;
            }
            if check.deadline.is_some_and(|end| now >= end) {
                if check.highest.is_none() {
                    check.expire(&mut state.peers, now, timing.failed_cooldown);
                }
                check.highest
            } else {
                check
                    .peers
                    .retain(|peer, row| ready.get(peer) == Some(&row.via));
                // Decided before newly reachable members are added: D-85 counts only members already asked.
                early = check.can_finish_early();
                for (peer, via) in ready {
                    if let std::collections::btree_map::Entry::Vacant(slot) =
                        check.peers.entry(peer)
                    {
                        slot.insert(Attempt::new(via));
                        check.armed = true;
                    }
                }
                if !check.armed {
                    return;
                }
                for (&peer, row) in &mut check.peers {
                    if !matches!(row.status, Status::Pending)
                        || row.retry_at.is_some_and(|at| now < at)
                    {
                        continue;
                    }
                    let pair = state.peers.entry(peer).or_default();
                    row.retry_at = pair.number_cooldown.filter(|at| now < *at);
                    if row.retry_at.is_some() {
                        continue;
                    }
                    if row.waiting_receive {
                        row.waiting_receive = false;
                        row.failures += 1;
                    }
                    if row.failures >= REQUEST_ATTEMPTS {
                        pair.number_cooldown = Some(now + timing.failed_cooldown);
                        row.retry_at = pair.number_cooldown;
                        continue;
                    }
                    dispatch.push((peer, row.via));
                }
                // A round can exhaust every dial before a frame is registered.
                // Don't turn the failure cooldown itself into a periodic trigger.
                if check.deadline.is_none()
                    && !check.peers.is_empty()
                    && check
                        .peers
                        .values()
                        .all(|row| row.failures >= REQUEST_ATTEMPTS)
                {
                    check.expire(&mut state.peers, now, timing.failed_cooldown);
                }
                check.highest.filter(|_| early)
            }
        };
        if let Some(floor) = finish {
            if early {
                let reliable = self.reliable_number_floor(group, floor).await;
                let mut runtime = self.groupmsg.catchup.lock().unwrap();
                let Some(check) = runtime.group_mut(group).numbers.as_mut() else {
                    return;
                };
                if check.rejoin != rejoin {
                    return;
                }
                if !check.confirm_early(floor, reliable) {
                    self.groupmsg.catchup_wake.notify_one();
                    return;
                }
            }
            let saved = self
                .groups
                .complete_number_check(group, owner, rejoin, floor)
                .await;
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            let state = runtime.group_mut(group);
            if saved.is_ok() {
                state.numbers = None;
            } else if let Some(check) = &mut state.numbers {
                // Keep the verified maximum while retrying a failed save.
                check.save_retry = Some(Instant::now() + Duration::from_secs(10));
            }
            return;
        }
        // At most 24 jobs, joined here before any walk can send. A failed
        // direct dial must not consume every other peer's answer window.
        let mut jobs = tokio::task::JoinSet::new();
        for (peer, via) in dispatch {
            let state = Arc::clone(self);
            jobs.spawn(async move { state.send_number(group, rejoin, peer, via).await });
        }
        jobs.join_all().await;
    }

    async fn send_number(&self, group: NodeId, rejoin: Rejoin, peer: NodeId, via: Via) {
        let scope = (via == Via::Scoped).then_some(group);
        if self
            .groupmsg
            .catchup
            .lock()
            .unwrap()
            .record_requests
            .keys()
            .any(|(other, key, _)| *other == peer && *key == scope)
        {
            // The matching commit or the old request's timeout wakes us.
            return;
        }
        let id = Uuid::new_v4();
        let payload = Payload::GroupMsgHave(GroupMsgHave::Number {
            group_id: group,
            id,
        });
        let outcome = self
            .send_frame(
                group,
                peer,
                via,
                &payload,
                Lane::HaveAsk,
                true,
                FrameRole::Request(RequestSeed::Number(rejoin)),
                None,
            )
            .await;
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let timing = runtime.timing;
        let Some(row) = runtime
            .groups
            .get_mut(&group)
            .and_then(|state| state.numbers.as_mut())
            .and_then(|check| check.peers.get_mut(&peer))
        else {
            return;
        };
        if !matches!(row.status, Status::Pending) {
            return;
        }
        match outcome {
            SendOutcome::Sent => {}
            SendOutcome::Wait(until) => row.retry_at = Some(until),
            SendOutcome::WaitReceive => {
                row.waiting_receive = true;
                row.retry_at = Some(Instant::now() + timing.answer_wait);
            }
            SendOutcome::Failed => {
                row.failures += 1;
                row.retry_at = Some(Instant::now() + timing.lane_interval);
            }
        }
    }
}
