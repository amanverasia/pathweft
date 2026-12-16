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
            save_retry: None,
        }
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
        row.status = Status::Awaiting(id, binding);
        true
    }

    pub(super) fn unregister(&mut self, peer: NodeId, id: Uuid) {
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
        check.highest = Some(check.highest.unwrap_or_default().max(floor));
        if let Some(rid) = record {
            runtime.clear_record_request_for_reply(
                peer,
                (via == Via::Scoped).then_some(group),
                rid,
                id,
            );
        }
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
                None
            }
        };
        if let Some(floor) = finish {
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
