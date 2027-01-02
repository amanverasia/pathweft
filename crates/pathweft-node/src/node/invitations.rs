//! Direct invitation exchange. Every request and response begins with a fresh signed
//! proof of the endpoints on this Protected Link.
use super::*;
use crate::groups::admission::ClosedInvitation;
use crate::groups::{MAX_GROUP_INVITATIONS, MAX_INVITATIONS, MAX_WAIT_MS, Operation};
use crate::sessions;
use pathweft_core::MAX_GROUP_EVENTS;
use pathweft_core::group::{Event, EventId, MAX_EVENT_WIRE, MAX_EVENTS, MAX_MEMBERS};
use pathweft_core::group_invite::{
    Invitation, InvitationBinding, InvitationKind as Kind, InvitationPage, InvitationReference,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Instant;

pub(super) const PREFIX: &[u8] = b"PGI1 ";
pub(super) const ADAPTER_PREFIX: &[u8] = b"PGIA1 ";

const SPACING: Duration = Duration::from_millis(groupnet::EXCHANGE_INTERVAL_MS);
const HOUR: Duration = Duration::from_secs(60 * 60);
/// E-143: early repeats of an unanswered nearby exchange, with a growing gap, then one
/// every ten seconds. The 64-request hourly allowance is unchanged.
const EXCHANGE_RETRY_MS: [u64; 5] = [1_000, 2_000, 4_000, 8_000, 10_000];
/// An adapter request waits this long for its answer before the retry schedule can try again;
/// the limit grows with the attempts of this stage and starts again after a success (E-143).
const ADAPTER_REPLY_TIMEOUT_MS: [u64; 4] = [2_000, 4_000, 8_000, 10_000];
/// E-143 review: a nearby inbound request waits this short fixed gap, except proof pages that
/// make progress and follow each other directly.
const INBOUND_GAP: Duration = Duration::from_millis(300);
/// The longest allowed proof has fewer than `MAX_EVENTS` events in pages of at most
/// `MAX_GROUP_EVENTS`, plus the offer and the decision request.
const PROOF_PAGES: usize = MAX_EVENTS.div_ceil(MAX_GROUP_EVENTS);
const PROOF_REQUEST_LIMIT: usize = PROOF_PAGES + 2;
/// Repeated pages and failed requests use the small existing hourly bound.
const SMALL_REQUEST_LIMIT: usize = crate::groups::BATCH_LIMIT;
/// A timer never wakes the worker sooner than this, so a request that fails before it is
/// counted cannot make the worker spin. Progress and new links wake it at once.
const MIN_RETRY_WAKE: Duration = Duration::from_millis(250);
/// E-143: stop repeating an unanswered Decline after this many tries, or at its offer expiry.
const DECLINE_RETRY_LIMIT: usize = 6;
const PROOF_BYTES: usize = MAX_EVENTS * (2 * MAX_EVENT_WIRE + 3) + 1;
// Metadata fits within the same frame bound as the owner invitation list.
const STAGE_BYTES: usize = PROOF_BYTES + wire::MAX_FRAME_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Outbound,
    Delivered,
    Published,
    Collecting,
    Ready,
    Accepted,
    Declined,
    NeedsAdmin,
    Stale,
    Expired,
    Joined,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    version: u8,
    reference: InvitationReference,
    peer: PublicKey,
    outbound: bool,
    unsolicited: bool,
    phase: Phase,
    signed_offer: Option<Invitation>,
    signed_add: Option<String>,
    decision: Option<Invitation>,
    page: u16,
    proof: Vec<String>,
    preview: Option<Value>,
    /// A request for this stage went over the internet. Saved, so a restart keeps the
    /// offer order and the lane. An older build cannot read a stage with this field; that is
    /// accepted, as for `held_for_internet` (Play cannot downgrade).
    #[serde(default, skip_serializing_if = "is_false")]
    internet_sent: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Stage {
    fn group(&self) -> NodeId {
        self.reference.group
    }

    fn offer(&self) -> Uuid {
        self.reference.offer
    }

    fn inviter(&self) -> PublicKey {
        self.reference.inviter
    }

    fn open(&self) -> bool {
        !matches!(
            self.phase,
            Phase::Published
                | Phase::Declined
                | Phase::NeedsAdmin
                | Phase::Stale
                | Phase::Expired
                | Phase::Joined
        )
    }

    /// The request this stage sends next, if any: its own offer while outbound, or the page it
    /// is collecting and then the signed decision it owes. A queued request is written only
    /// while this still names it, so a decision changed after queuing withdraws the old one.
    fn current_request(&self) -> Option<(Kind, u16)> {
        if self.outbound {
            return (self.phase == Phase::Outbound).then_some((Kind::Offer, 0));
        }
        let kind = match self.phase {
            Phase::Collecting => return Some((Kind::Fetch, self.page)),
            Phase::Accepted => Kind::Accept,
            Phase::Declined | Phase::NeedsAdmin => Kind::Decline,
            _ => return None,
        };
        let decision = self.decision.as_ref()?;
        (decision.packet_kind == kind).then_some((kind, 0))
    }

    fn decision_body(&self, owner: PublicKey) -> Result<Vec<u8>> {
        let offer = self
            .signed_offer
            .as_ref()
            .context("waiting for the signed invitation")?;
        let (inviter, recipient) = if self.outbound {
            (owner, self.peer)
        } else {
            (self.peer, owner)
        };
        let signed = offer.verify(inviter, recipient, None)?;
        let mut body = offer.offer_digest(inviter, recipient)?.to_vec();
        body.extend_from_slice(&signed[8..40]);
        Ok(body)
    }

    fn add(&self, owner: PublicKey) -> Result<EventId> {
        Ok(self.decision_body(owner)?[32..].try_into().unwrap())
    }

    fn proposal(&self, owner: PublicKey) -> Result<Vec<u8>> {
        let offer = self.signed_offer.as_ref().context("missing signed offer")?;
        Ok(offer.verify(self.peer, owner, None)?[40..].to_vec())
    }

    fn confirmed_add(&self, owner: PublicKey, signed: &[u8]) -> Result<Event> {
        let event = Event::decode(&signed[64..])?;
        ensure!(
            signed[..64] == self.decision_body(owner)?
                && event.id() == self.add(owner)?
                && event.message() == self.proposal(owner)?
                && event.verify(&self.peer),
            "publication confirms another add or has an invalid signature"
        );
        Ok(event)
    }

    fn marker(&self) -> ClosedInvitation {
        ClosedInvitation {
            group: self.group(),
            offer: self.offer(),
            expires_ms: self.reference.expires_ms,
            peer: Some(self.peer.node_id()),
            decline_unsent: !self.outbound
                && self.decision.is_some()
                && matches!(self.phase, Phase::Declined | Phase::NeedsAdmin),
        }
    }

    fn same_invitation(&self, marker: ClosedInvitation) -> bool {
        self.group() == marker.group
            && self.offer() == marker.offer
            && self.reference.expires_ms == marker.expires_ms
    }

    fn clear_proof(&mut self, phase: Phase) {
        self.phase = phase;
        self.proof.clear();
        self.preview = None;
    }
}

/// What the internet route check and the invitation list need from a stage, without its proof
/// or preview: a row can be built under the stage locks and checked after they are released.
#[derive(Clone)]
struct StageView {
    peer: PublicKey,
    group: NodeId,
    offer: Uuid,
    outbound: bool,
    phase: Phase,
    expires_ms: u64,
    has_signed_offer: bool,
    proof_len: usize,
    request: Option<(Kind, u16)>,
    internet_sent: bool,
}

impl StageView {
    fn of(stage: &Stage) -> Self {
        Self {
            peer: stage.peer,
            group: stage.group(),
            offer: stage.offer(),
            outbound: stage.outbound,
            phase: stage.phase,
            expires_ms: stage.reference.expires_ms,
            has_signed_offer: stage.signed_offer.is_some(),
            proof_len: stage.proof.len(),
            request: stage.current_request(),
            internet_sent: stage.internet_sent,
        }
    }
}

fn exchange_gap(attempts: usize) -> Duration {
    if attempts == 0 {
        Duration::ZERO
    } else {
        Duration::from_millis(EXCHANGE_RETRY_MS[(attempts - 1).min(EXCHANGE_RETRY_MS.len() - 1)])
    }
}

#[derive(Default)]
struct PageRate {
    times: VecDeque<Instant>,
    attempts: usize,
    /// Last send attempt, for the growing retry gap of the outbound side. Legacy `take` also
    /// records it so both modes share the same gap check.
    last_attempt: Option<Instant>,
}

impl PageRate {
    /// Requests taken within the last hour.
    fn within_hour(&self, now: Instant) -> usize {
        self.times
            .iter()
            .filter(|old| now.duration_since(**old) < HOUR)
            .count()
    }

    fn allows_limit(&self, now: Instant, limit: usize) -> bool {
        self.within_hour(now) < limit
    }

    fn allows_burst_limit(&self, now: Instant, limit: usize) -> bool {
        self.allows_limit(now, limit)
    }

    fn allows_fixed(&self, now: Instant, gap: Duration, limit: usize) -> bool {
        self.within_hour(now) < limit
            && self
                .times
                .back()
                .is_none_or(|last| now.duration_since(*last) >= gap)
    }

    fn take_fixed(&mut self, now: Instant, gap: Duration, limit: usize) -> bool {
        self.times.retain(|old| now.duration_since(*old) < HOUR);
        if !self.allows_fixed(now, gap, limit) {
            return false;
        }
        self.times.push_back(now);
        self.last_attempt = Some(now);
        true
    }

    fn take_burst_limit(&mut self, now: Instant, limit: usize) -> bool {
        self.times.retain(|old| now.duration_since(*old) < HOUR);
        if !self.allows_limit(now, limit) {
            return false;
        }
        self.times.push_back(now);
        self.last_attempt = Some(now);
        true
    }

    fn attempt_wait(&self, now: Instant) -> Duration {
        let Some(last) = self.last_attempt else {
            return Duration::ZERO;
        };
        (last + exchange_gap(self.attempts)).saturating_duration_since(now)
    }

    fn attempt_allowed(&self, now: Instant) -> bool {
        self.attempt_wait(now).is_zero()
    }

    fn mark_attempt(&mut self, now: Instant) {
        self.attempts = (self.attempts + 1).min(EXCHANGE_RETRY_MS.len());
        self.last_attempt = Some(now);
    }

    fn record_progress(&mut self, now: Instant) {
        self.times.retain(|old| now.duration_since(*old) < HOUR);
        self.times.push_back(now);
    }

    fn allows(&self, now: Instant) -> bool {
        self.within_hour(now) < crate::groups::BATCH_LIMIT
            && self
                .times
                .back()
                .is_none_or(|last| now.duration_since(*last) >= exchange_gap(self.attempts))
    }

    /// The hourly allowance only, for requests that arrive over the internet: a relay may
    /// deliver a batch at once, so the spacing between two exchanges does not apply.
    fn allows_burst(&self, now: Instant) -> bool {
        self.within_hour(now) < crate::groups::BATCH_LIMIT
    }

    /// Nearby exchanges: the hourly allowance and the growing retry gap.
    fn take(&mut self, now: Instant) -> bool {
        self.record(now, true)
    }

    /// Internet requests: the hourly allowance only, in the same record as nearby ones.
    fn take_burst(&mut self, now: Instant) -> bool {
        self.record(now, false)
    }

    fn record(&mut self, now: Instant, spacing: bool) -> bool {
        self.times.retain(|old| now.duration_since(*old) < HOUR);
        let allowed = if spacing {
            self.allows(now)
        } else {
            self.allows_burst(now)
        };
        if allowed {
            self.times.push_back(now);
            self.attempts = (self.attempts + 1).min(EXCHANGE_RETRY_MS.len());
            self.last_attempt = Some(now);
        }
        allowed
    }

    fn reset_for_link(&mut self) {
        self.attempts = 0;
    }

    fn reset_after_success(&mut self, page_progress: bool) {
        self.attempts = if page_progress { 0 } else { 1 };
    }
}

fn pace_with(rates: &Mutex<BTreeMap<NodeId, PageRate>>, peer: NodeId, spacing: bool) -> Result<()> {
    let now = Instant::now();
    let mut rates = rates.lock().unwrap();
    rates.retain(|_, rate| {
        rate.times
            .back()
            .is_some_and(|last| now.duration_since(*last) < HOUR)
    });
    let allowed = if spacing {
        rates.entry(peer).or_default().take(now)
    } else {
        rates.entry(peer).or_default().take_burst(now)
    };
    ensure!(allowed, "invitation exchange is paced");
    Ok(())
}

/// The nearby lane: the hourly allowance and the spacing between exchanges.
fn pace(rates: &Mutex<BTreeMap<NodeId, PageRate>>, peer: NodeId) -> Result<()> {
    pace_with(rates, peer, true)
}

pub(super) struct Invitations {
    /// Open invitations by group and offer (E-74): one inbound per group, or up to
    /// `MAX_GROUP_INVITATIONS` outbound ones, each to another person.
    stages: Mutex<BTreeMap<(NodeId, Uuid), Stage>>,
    closed: Mutex<BTreeMap<(NodeId, Uuid), Stage>>,
    unreadable: AtomicUsize,
    /// Kept in the status for the owner screens. Closed invitations no longer refuse new
    /// offers (E-143), so it stays at zero and keeps no information about any sender.
    refused: AtomicUsize,
    clock: Mutex<Clock>,
    pub(super) operations: tokio::sync::Mutex<()>,
    inbound_rate: Mutex<BTreeMap<NodeId, PageRate>>,
    /// Failed or refused inbound requests have their own bounded allowance so they do not
    /// spend the allowance a real request from the same contact needs (E-143).
    inbound_failed: Mutex<BTreeMap<NodeId, PageRate>>,
    /// Honest outbound progress has the proof-sized allowance; failed or repeated sends have
    /// their own small bounded allowance (E-143 review).
    outbound_rate: Mutex<BTreeMap<NodeId, PageRate>>,
    outbound_failed: Mutex<BTreeMap<NodeId, PageRate>>,
    /// The last request sent for a stage, so a resend of the same page is a repeat.
    outbound_sent: Mutex<BTreeMap<(NodeId, Uuid), (Kind, u16)>>,
    /// Proof pages already answered for an outbound stage; a repeat of the same page counts
    /// against the small bound instead of the honest page allowance.
    served_pages: Mutex<BTreeMap<(NodeId, Uuid), BTreeSet<u16>>>,
    /// How many adapter requests of this stage ended without an answer; sets the reply limit.
    adapter_reply_attempts: Mutex<BTreeMap<(NodeId, Uuid), usize>>,
    /// Closed decline decisions are paced apart from open stages, so old failures cannot hold
    /// back a new invitation's real Fetch to the same contact (E-143).
    decision_rate: Mutex<BTreeMap<NodeId, PageRate>>,
    /// In-memory tries per inbound closed decline (not saved; a restart starts this again).
    decline_tries: Mutex<BTreeMap<(NodeId, Uuid), usize>>,
    /// Rotates which closed decision gets the one closed turn per pass.
    closed_cursor: Mutex<Option<(NodeId, Uuid)>>,
    /// Changed whenever an open stage gains a new request, to wake the worker and abandon a
    /// closed decision at once. A watch channel has no stale permit to consume later.
    open_changes: tokio::sync::watch::Sender<u64>,
    polls: tokio::sync::Mutex<()>,
    // `polls` serializes all local exchanges, so only one adapter response can be due.
    pending_reply: Mutex<Option<PendingReply>>,
    pub(super) adapter_ready: Notify,
    /// 5C (A8, A11): per stage, the lane of its last request, and the request that went over the
    /// internet and still waits for its answer (in memory only: after a restart the schedule
    /// starts again).
    internet: Mutex<BTreeMap<(NodeId, Uuid), internet::Track>>,
}

struct PendingReply {
    id: Uuid,
    link: u64,
    answer: oneshot::Sender<Vec<Vec<u8>>>,
}

/// Clears only this exchange's pending reply when it ends or its future is dropped (E-143).
struct PendingCleanup<'a> {
    pending: &'a Mutex<Option<PendingReply>>,
    id: Uuid,
}

impl Drop for PendingCleanup<'_> {
    fn drop(&mut self) {
        let mut pending = self.pending.lock().unwrap();
        if pending.as_ref().is_some_and(|reply| reply.id == self.id) {
            pending.take();
        }
    }
}

// Keep the sealed envelopes intact in a single adapter record. No stream on a busy
// duplex link is reserved between the proof and its request (or the two proof-page rows).
fn adapter_batch(id: Uuid, reply: bool, packets: &[Vec<u8>]) -> Result<Vec<u8>> {
    let mut frame = ADAPTER_PREFIX.to_vec();
    frame.push(u8::from(reply));
    frame.extend_from_slice(id.as_bytes());
    for packet in packets {
        frame.extend_from_slice(&u16::try_from(packet.len())?.to_be_bytes());
        frame.extend_from_slice(packet);
    }
    ensure!(
        frame.len() <= wire::MAX_FRAME_BYTES,
        "invitation batch too large"
    );
    Ok(frame)
}

fn read_adapter_batch(bytes: &[u8]) -> Result<(Uuid, bool, Vec<Vec<u8>>)> {
    let (header, mut body) = bytes
        .split_first_chunk::<17>()
        .context("short invitation batch")?;
    let id = Uuid::from_slice(&header[1..])?;
    ensure!(header[0] <= 1 && !id.is_nil(), "invalid invitation batch");
    let reply = header[0] == 1;
    let mut packets = Vec::new();
    while !body.is_empty() {
        ensure!(packets.len() < 3, "too many invitation packets");
        let (length, rest) = body
            .split_first_chunk::<2>()
            .context("short invitation length")?;
        let (packet, rest) = rest
            .split_at_checked(u16::from_be_bytes(*length) as usize)
            .context("short invitation packet")?;
        packets.push(packet.to_vec());
        body = rest;
    }
    ensure!(
        if reply {
            !packets.is_empty()
        } else {
            packets.len() == 2
        },
        "wrong invitation packet count"
    );
    Ok((id, reply, packets))
}

fn reply_count(kind: Kind) -> Result<usize> {
    match kind {
        Kind::Fetch => Ok(2),
        Kind::Offer => Ok(0),
        Kind::Accept | Kind::Decline => Ok(1),
        _ => bail!("invalid invitation request kind"),
    }
}

struct Clock {
    floor: u64,
    anchor: Option<(Instant, u64)>,
}

impl Clock {
    fn new(floor: u64, raw: u64) -> Self {
        let anchor = (raw >= sessions::CLOCK_SET_MS && raw >= floor).then(|| (Instant::now(), raw));
        Self { floor, anchor }
    }

    fn now(&mut self, raw: u64) -> Option<u64> {
        if let Some((start, base)) = self.anchor {
            let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            let monotonic = base.saturating_add(elapsed);
            if raw <= monotonic {
                return Some(monotonic);
            }
        } else if raw < sessions::CLOCK_SET_MS || raw < self.floor {
            return None;
        }
        self.anchor = Some((Instant::now(), raw));
        Some(raw)
    }
}

fn wall() -> u64 {
    outbox::now_ms().unwrap_or_default()
}

impl Invitations {
    #[cfg(test)]
    pub(super) fn advance_pacing_for_test(&self, elapsed: Duration) {
        for map in [
            &self.inbound_rate,
            &self.inbound_failed,
            &self.outbound_rate,
            &self.outbound_failed,
            &self.decision_rate,
        ] {
            for rate in map.lock().unwrap().values_mut() {
                for time in &mut rate.times {
                    *time -= elapsed;
                }
                if let Some(last) = &mut rate.last_attempt {
                    *last -= elapsed;
                }
            }
        }
    }

    /// A nearby exchange succeeded: the retry gaps start again and a proof page that made
    /// progress lets the next page follow at once (E-143 review).
    pub(super) fn exchange_succeeded(&self, peer: NodeId, page_progress: bool) {
        if let Some(rate) = self.outbound_rate.lock().unwrap().get_mut(&peer) {
            rate.reset_after_success(page_progress);
        }
    }

    /// A fresh link to this contact came up or replaced the old one: the hourly allowance
    /// stays, and the next request may go at once.
    pub(super) fn reset_peer_pacing(&self, peer: NodeId) {
        for map in [&self.inbound_rate, &self.outbound_rate, &self.decision_rate] {
            if let Some(rate) = map.lock().unwrap().get_mut(&peer) {
                rate.reset_for_link();
            }
        }
    }

    fn open_changed(&self) {
        let next = (*self.open_changes.borrow()).wrapping_add(1);
        self.open_changes.send_replace(next);
        self.adapter_ready.notify_one();
    }

    pub(super) fn subscribe_open_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.open_changes.subscribe()
    }

    fn decline_tries(&self, group: NodeId, offer: Uuid) -> usize {
        self.decline_tries
            .lock()
            .unwrap()
            .get(&(group, offer))
            .copied()
            .unwrap_or(0)
    }

    fn count_decline_try(&self, group: NodeId, offer: Uuid) -> usize {
        let mut tries = self.decline_tries.lock().unwrap();
        let count = tries.entry((group, offer)).or_default();
        *count += 1;
        *count
    }

    /// Honest inbound page progress uses the proof-sized hourly allowance and no fixed gap;
    /// other nearby requests use the short fixed gap as well.
    fn inbound_honest_allows(&self, peer: NodeId, now: Instant, burst: bool) -> bool {
        let map = self.inbound_rate.lock().unwrap();
        let Some(rate) = map.get(&peer) else {
            return true;
        };
        if burst {
            rate.allows_limit(now, PROOF_REQUEST_LIMIT)
        } else {
            rate.allows_fixed(now, INBOUND_GAP, PROOF_REQUEST_LIMIT)
        }
    }

    fn inbound_small_allows(&self, peer: NodeId, now: Instant) -> bool {
        self.inbound_failed
            .lock()
            .unwrap()
            .get(&peer)
            .is_none_or(|rate| rate.allows_burst_limit(now, SMALL_REQUEST_LIMIT))
    }

    fn inbound_allows(&self, peer: NodeId, now: Instant) -> bool {
        self.inbound_honest_allows(peer, now, false) || self.inbound_small_allows(peer, now)
    }

    fn inbound_allows_internet(&self, peer: NodeId, now: Instant) -> bool {
        self.inbound_honest_allows(peer, now, true) || self.inbound_small_allows(peer, now)
    }

    fn record_inbound_failure(&self, peer: NodeId) {
        let now = Instant::now();
        let _ = self
            .inbound_failed
            .lock()
            .unwrap()
            .entry(peer)
            .or_default()
            .take_burst_limit(now, SMALL_REQUEST_LIMIT);
    }

    fn charge_inbound_honest(&self, peer: NodeId, now: Instant, no_gap: bool) -> bool {
        let mut map = self.inbound_rate.lock().unwrap();
        let rate = map.entry(peer).or_default();
        if no_gap {
            rate.take_burst_limit(now, PROOF_REQUEST_LIMIT)
        } else {
            rate.take_fixed(now, INBOUND_GAP, PROOF_REQUEST_LIMIT)
        }
    }

    fn charge_inbound_small(&self, peer: NodeId, now: Instant) -> bool {
        self.inbound_failed
            .lock()
            .unwrap()
            .entry(peer)
            .or_default()
            .take_burst_limit(now, SMALL_REQUEST_LIMIT)
    }

    fn page_repeated(&self, group: NodeId, offer: Uuid, page: u16) -> bool {
        self.served_pages
            .lock()
            .unwrap()
            .get(&(group, offer))
            .is_some_and(|pages| pages.contains(&page))
    }

    fn mark_page_served(&self, group: NodeId, offer: Uuid, page: u16) {
        self.served_pages
            .lock()
            .unwrap()
            .entry((group, offer))
            .or_default()
            .insert(page);
    }

    fn clear_stage_pacing(&self, group: NodeId, offer: Uuid) {
        self.served_pages.lock().unwrap().remove(&(group, offer));
        self.outbound_sent.lock().unwrap().remove(&(group, offer));
        self.adapter_reply_attempts
            .lock()
            .unwrap()
            .remove(&(group, offer));
    }

    fn adapter_reply_timeout(&self, group: NodeId, offer: Uuid) -> Duration {
        let attempts = self
            .adapter_reply_attempts
            .lock()
            .unwrap()
            .get(&(group, offer))
            .copied()
            .unwrap_or(0);
        Duration::from_millis(
            ADAPTER_REPLY_TIMEOUT_MS[attempts.min(ADAPTER_REPLY_TIMEOUT_MS.len() - 1)],
        )
    }

    fn adapter_reply_failed(&self, group: NodeId, offer: Uuid) {
        let mut attempts = self.adapter_reply_attempts.lock().unwrap();
        let count = attempts.entry((group, offer)).or_default();
        *count = (*count + 1).min(ADAPTER_REPLY_TIMEOUT_MS.len());
    }

    fn adapter_reply_succeeded(&self, group: NodeId, offer: Uuid) {
        self.adapter_reply_attempts
            .lock()
            .unwrap()
            .remove(&(group, offer));
    }

    fn outbound_small_allows(&self, peer: NodeId, now: Instant) -> bool {
        self.outbound_failed
            .lock()
            .unwrap()
            .get(&peer)
            .is_none_or(|rate| rate.allows_burst_limit(now, SMALL_REQUEST_LIMIT))
    }

    fn record_outbound_small(&self, peer: NodeId) {
        let now = Instant::now();
        let _ = self
            .outbound_failed
            .lock()
            .unwrap()
            .entry(peer)
            .or_default()
            .take_burst_limit(now, SMALL_REQUEST_LIMIT);
    }

    fn record_outbound_progress(&self, peer: NodeId, repeated: bool) {
        if repeated {
            self.record_outbound_small(peer);
            return;
        }
        let now = Instant::now();
        self.outbound_rate
            .lock()
            .unwrap()
            .entry(peer)
            .or_default()
            .record_progress(now);
    }

    /// Check and record one outbound request attempt. A repeat of the same stage request uses
    /// the small bound; a new request (a page that makes progress) uses the proof-sized hourly
    /// allowance. Returns whether this attempt is a repeat.
    fn begin_outbound_request(&self, stage: &Stage, request: &Invitation) -> Result<bool> {
        let key = (stage.group(), stage.offer());
        let page = if request.packet_kind == Kind::Fetch {
            stage.page
        } else {
            0
        };
        let request_key = (request.packet_kind, page);
        let repeated = self
            .outbound_sent
            .lock()
            .unwrap()
            .get(&key)
            .is_some_and(|last| *last == request_key);
        let now = Instant::now();
        let peer = stage.peer.node_id();
        let (gap_ok, honest_ok) = {
            let map = self.outbound_rate.lock().unwrap();
            match map.get(&peer) {
                Some(rate) => (
                    rate.attempt_allowed(now),
                    rate.allows_limit(now, PROOF_REQUEST_LIMIT),
                ),
                None => (true, true),
            }
        };
        let allowed = gap_ok
            && if repeated {
                self.outbound_small_allows(peer, now)
            } else {
                honest_ok
            };
        ensure!(allowed, "invitation exchange is paced");
        self.outbound_rate
            .lock()
            .unwrap()
            .entry(peer)
            .or_default()
            .mark_attempt(now);
        self.outbound_sent.lock().unwrap().insert(key, request_key);
        Ok(repeated)
    }

    pub(super) fn exchange_wait_for(&self, peer: NodeId) -> Option<Duration> {
        let now = Instant::now();
        let map = self.outbound_rate.lock().unwrap();
        let rate = map.get(&peer)?;
        let small_ok = self
            .outbound_failed
            .lock()
            .unwrap()
            .get(&peer)
            .is_none_or(|failed| failed.allows_burst_limit(now, SMALL_REQUEST_LIMIT));
        // A spent allowance gives no early wake: the request would be refused without being
        // counted and the wait would stay zero. Progress wakes the worker by itself, and the
        // ordinary tick keeps looking.
        if !small_ok || !rate.allows_limit(now, PROOF_REQUEST_LIMIT) {
            return None;
        }
        Some(rate.attempt_wait(now))
    }

    pub(super) fn new() -> Self {
        let (open_changes, _) = tokio::sync::watch::channel(0u64);
        Self {
            stages: Mutex::default(),
            closed: Mutex::default(),
            unreadable: AtomicUsize::new(0),
            refused: AtomicUsize::new(0),
            clock: Mutex::new(Clock::new(0, 0)),
            operations: tokio::sync::Mutex::new(()),
            inbound_rate: Mutex::default(),
            inbound_failed: Mutex::default(),
            outbound_rate: Mutex::default(),
            outbound_failed: Mutex::default(),
            outbound_sent: Mutex::default(),
            served_pages: Mutex::default(),
            adapter_reply_attempts: Mutex::default(),
            decision_rate: Mutex::default(),
            decline_tries: Mutex::default(),
            closed_cursor: Mutex::default(),
            open_changes,
            polls: tokio::sync::Mutex::new(()),
            pending_reply: Mutex::default(),
            adapter_ready: Notify::new(),
            internet: Mutex::default(),
        }
    }

    fn trusted_now(&self) -> Option<u64> {
        self.clock.lock().unwrap().now(wall())
    }

    /// Does this contact need repeated early contact checks on a link? Only an open stage with
    /// a request to send, or a closed decline with tries left and a live offer.
    pub(super) fn needs_contact(&self, peer: NodeId) -> bool {
        if self
            .stages
            .lock()
            .unwrap()
            .values()
            .any(|s| s.peer.node_id() == peer && s.open() && s.current_request().is_some())
        {
            return true;
        }
        let now = self.trusted_now();
        self.closed.lock().unwrap().values().any(|s| {
            s.peer.node_id() == peer
                && s.decision.is_some()
                && self.decline_tries(s.group(), s.offer()) < DECLINE_RETRY_LIMIT
                && now.is_none_or(|now| s.reference.expires_ms > now)
        })
    }

    /// Any stage at all that deserves the one check when a link comes up.
    pub(super) fn has_contact_stage(&self, peer: NodeId) -> bool {
        self.stages
            .lock()
            .unwrap()
            .values()
            .any(|s| s.peer.node_id() == peer)
            || self
                .closed
                .lock()
                .unwrap()
                .values()
                .any(|s| s.peer.node_id() == peer && s.decision.is_some())
    }

    fn matching(&self, group: NodeId, offer: Uuid) -> Option<Stage> {
        self.stages
            .lock()
            .unwrap()
            .get(&(group, offer))
            .cloned()
            .or_else(|| self.closed.lock().unwrap().get(&(group, offer)).cloned())
    }

    /// The open invitations of `group`, in offer order.
    fn in_group(&self, group: NodeId) -> Vec<Stage> {
        self.stages
            .lock()
            .unwrap()
            .values()
            .filter(|stage| stage.group() == group)
            .cloned()
            .collect()
    }

    /// Tests: the first open invitation of `group`, for groups that have one.
    #[cfg(test)]
    fn get(&self, group: NodeId) -> Option<Stage> {
        self.in_group(group).into_iter().next()
    }

    /// May this node offer `group`, which has `members` members, to `peer`? Not while an
    /// invitation to this node for the group is open, not while one it sent to the same person
    /// for the group is, not when the group has its share of open ones, and not when its members
    /// and open ones would fill it if all were accepted (E-74). These say nothing about other
    /// groups, so an app is told them as they are; the store still checks the share, and the
    /// node's eight, when it reserves the place.
    fn may_offer(&self, group: NodeId, peer: PublicKey, members: usize) -> Result<()> {
        let open = self.in_group(group);
        ensure!(
            open.iter().all(|stage| stage.outbound),
            "group already has an outstanding invitation"
        );
        ensure!(
            !open.iter().any(|stage| stage.peer == peer),
            "this person already has an outstanding invitation to the group"
        );
        ensure!(
            open.len() < MAX_GROUP_INVITATIONS,
            "group already has {MAX_GROUP_INVITATIONS} open invitations; invite the next person \
             once one of them is accepted, declined or expired"
        );
        ensure!(
            members + open.len() < MAX_MEMBERS,
            "the group's members and open invitations already fill its {MAX_MEMBERS} places; \
             invite the next person once an invitation is declined or expires"
        );
        Ok(())
    }

    /// The invitations this group has had on this node, for `group show`: the open ones and the
    /// closed ones still kept (at most eight). Each row names the offer, whether this node sent
    /// it, its phase and its signed expiry. No proof, preview or card is included.
    pub(super) fn phases(&self, group: NodeId) -> Vec<Value> {
        let stages = self.stages.lock().unwrap();
        let closed = self.closed.lock().unwrap();
        stages
            .values()
            .filter(|stage| stage.group() == group)
            .chain(closed.values().filter(|stage| stage.group() == group))
            .map(|stage| {
                json!({"offer":stage.offer(),"outbound":stage.outbound,
                    "phase":stage.phase,"expires_ms":stage.reference.expires_ms})
            })
            .collect()
    }

    pub(super) fn status(&self) -> Value {
        let stages = self.stages.lock().unwrap();
        json!({
            "inbound":stages.values().filter(|stage| !stage.outbound && stage.open()).count(),
            "outbound":stages.values().filter(|stage| stage.outbound && stage.open()).count(),
            "closed":self.closed.lock().unwrap().len(),
            "unreadable":self.unreadable.load(Ordering::Relaxed),
            "refused":self.refused.load(Ordering::Relaxed),
            "limit":MAX_INVITATIONS,
            "group_limit":MAX_GROUP_INVITATIONS,
            // A group's members and its open offers stay within this (E-74 review M1).
            "member_limit":MAX_MEMBERS,
        })
    }
}

struct InvitationLink<'a>(&'a mut ProtectedStream<TcpStream>);

impl InvitationLink<'_> {
    async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.0.send_data(bytes).await
    }

    async fn receive(&mut self) -> Result<Vec<u8>> {
        self.0
            .recv_data()
            .await?
            .context("invitation connection closed")
    }
}

impl State {
    fn invite_now(&self) -> Result<u64> {
        self.invitations
            .clock
            .lock()
            .unwrap()
            .now(wall())
            .context("group invitations require a trusted clock")
    }

    fn invite_guard(&self) -> Result<()> {
        self.ensure_not_personal("keep group invitations")
    }

    /// The current members of `group` in the checked log the node remembers (0 when unknown:
    /// staging then refuses a group it does not hold).
    fn group_member_count(&self, group: NodeId) -> usize {
        self.groups
            .group_members(group)
            .map_or(0, |members| members.len())
    }

    /// The file of a group's first open invitation, as on older nodes.
    fn stage_path(&self, group: NodeId) -> Result<PathBuf> {
        storage::state_path(&self.control_socket, &format!(".group-invite-{group}.json"))
    }

    /// The file of a further open invitation of a group (E-74).
    fn further_stage_path(&self, group: NodeId, offer: Uuid) -> Result<PathBuf> {
        storage::state_path(
            &self.control_socket,
            &format!(".group-offer-{group}-{offer}.json"),
        )
    }

    /// Where the open invitation `offer` of `group` is kept: the store says which of the two.
    fn open_stage_path(&self, group: NodeId, offer: Uuid) -> Result<PathBuf> {
        if self.groups.admission.is_further_invitation(group, offer) {
            self.further_stage_path(group, offer)
        } else {
            self.stage_path(group)
        }
    }

    fn save_stage(&self, stage: Stage) -> Result<()> {
        let offer = stage.offer();
        let group = stage.group();
        self.write_stage(&self.open_stage_path(group, offer)?, &stage)?;
        let ready = !stage.outbound && stage.phase == Phase::Ready;
        let open = stage.open();
        let request = stage.current_request();
        let old = self
            .invitations
            .stages
            .lock()
            .unwrap()
            .insert((group, offer), stage);
        // An open invitation may be the first reason a live adapter link should check a
        // contact; wake the greeting loops on every link.
        self.group_network.membership_updates.notify_waiters();
        // A new or changed open request wakes the worker and abandons a closed decision.
        if open && request.is_some() && old.as_ref().and_then(|s| s.current_request()) != request {
            self.invitations.open_changed();
        }
        if ready && !old.is_some_and(|s| s.offer() == offer && s.phase == Phase::Ready) {
            self.emit(
                "group_invitation_ready",
                json!({"group":group, "offer":offer}),
            );
        }
        Ok(())
    }

    fn write_stage(&self, path: &Path, stage: &Stage) -> Result<()> {
        let owner = self.identity.id();
        let bytes = serde_json::to_vec(stage)?;
        storage::discard_private_temporary(path, owner, STAGE_BYTES)?;
        if let Err(error) = storage::write_private_state(path, owner, &bytes, STAGE_BYTES)
            && !storage::private_state_matches(path, &bytes, STAGE_BYTES)
        {
            return Err(error);
        }
        Ok(())
    }

    fn closed_stage_path(&self, marker: ClosedInvitation) -> Result<PathBuf> {
        storage::state_path(
            &self.control_socket,
            &format!(".group-invite-{}-{}.json", marker.group, marker.offer),
        )
    }

    fn is_closed(&self, group: NodeId, offer: Uuid) -> bool {
        self.groups
            .admission
            .closed_invitations()
            .iter()
            .any(|marker| marker.group == group && marker.offer == offer)
    }

    fn close_stage(&self, mut stage: Stage, now: u64) -> Result<()> {
        stage.signed_add = None;
        let marker = stage.marker();
        let was_closed = self.is_closed(marker.group, marker.offer);
        // Asked before the store forgets which of the two files the open invitation has.
        let open_path = self.open_stage_path(marker.group, marker.offer)?;
        if !was_closed {
            // A crash before the reservation is released must not revive saved consent.
            self.save_stage(stage.clone())?;
        }
        let path = self.closed_stage_path(marker)?;
        self.write_stage(&path, &stage)?;
        let key = (marker.group, marker.offer);
        self.invitations
            .clear_stage_pacing(marker.group, marker.offer);
        let evicted = self.groups.admission.close_invitation(marker, now)?;
        if was_closed {
            debug_assert!(evicted.is_none());
        }
        {
            let mut closed = self.invitations.closed.lock().unwrap();
            closed.insert(key, stage);
            if let Some(evicted) = evicted {
                closed.remove(&(evicted.group, evicted.offer));
            }
        }
        if !was_closed {
            self.invitations
                .stages
                .lock()
                .unwrap()
                .remove(&(marker.group, marker.offer));
            storage::remove_private_state(&open_path, self.identity.id(), STAGE_BYTES)?;
        }
        if let Some(evicted) = evicted {
            storage::remove_private_state(
                &self.closed_stage_path(evicted)?,
                self.identity.id(),
                STAGE_BYTES,
            )?;
        }
        Ok(())
    }

    /// Save a stage that is already closed (a pending Decline), without reviving it: its
    /// place and its closed marker stay as they are.
    fn save_closed_stage(&self, stage: Stage) -> Result<()> {
        let marker = stage.marker();
        self.write_stage(&self.closed_stage_path(marker)?, &stage)?;
        self.invitations
            .closed
            .lock()
            .unwrap()
            .insert((marker.group, marker.offer), stage);
        Ok(())
    }

    fn reserve_stage(&self, stage: Stage, now: u64) -> Result<()> {
        ensure!(
            !self.is_blocked(&stage.peer.node_id()),
            "invitation peer is blocked"
        );
        self.reserve_unblocked_stage(stage, now)
    }

    fn reserve_unblocked_stage(&self, stage: Stage, now: u64) -> Result<()> {
        let group = stage.group();
        ensure!(
            !self.is_closed(group, stage.offer()),
            "invitation is closed"
        );
        ensure!(
            !stage.unsolicited
                || !self
                    .invitations
                    .stages
                    .lock()
                    .unwrap()
                    .values()
                    .any(|pending| pending.unsolicited && pending.peer == stage.peer),
            "contact already has an unsolicited pending invitation"
        );
        let offer = stage.offer();
        self.groups
            .admission
            .reserve_invitation(group, offer, stage.outbound, now)?;
        if let Err(error) = self.save_stage(stage) {
            self.groups.admission.release_invitation(group, offer)?;
            return Err(error);
        }
        Ok(())
    }

    /// The owner blocked `peer`: one from them closes as declined; one to them closes as expired,
    /// because no exchange with a blocked peer can complete it and it would hold one of its
    /// group's places and one of the node's eight for up to its lifetime (E-74). Neither tells them.
    pub(super) async fn close_blocked_invitations(&self, peer: NodeId) -> Result<()> {
        self.close_invitations_with(peer).await.map(|_| ())
    }

    /// The owner deleted `peer` as a contact (E-66): an invitation to them can never be sent any more
    /// and one from them can never finish, and each would hold an invitation place for up to its
    /// lifetime. One to them closes as expired, one from them as declined, without a word
    /// to them, as a block closes it. Returns how many closed.
    pub(super) async fn close_invitations_with(&self, peer: NodeId) -> Result<usize> {
        let _operation = self.invitations.operations.lock().await;
        let stages = self
            .invitations
            .stages
            .lock()
            .unwrap()
            .values()
            .filter(|stage| stage.peer.node_id() == peer)
            .cloned()
            .collect::<Vec<_>>();
        let now = self.invite_now().unwrap_or_default();
        for mut stage in stages.iter().cloned() {
            let phase = if stage.outbound {
                Phase::Expired
            } else {
                Phase::Declined
            };
            stage.clear_proof(phase);
            stage.decision = None;
            self.close_stage(stage, now)?;
        }
        Ok(stages.len())
    }

    /// Close the open invitations this node sent for `group`, if there are any, as expired: they
    /// cannot be completed without the group, and their reservations would refuse forgetting the
    /// group until they expire (E-66, E-74). The caller holds `invitations.operations`. Returns
    /// how many closed.
    pub(super) fn close_own_invitations_locked(&self, group: NodeId) -> Result<usize> {
        let stages = self.invitations.in_group(group);
        let now = self.invite_now().unwrap_or_default();
        let mut closed = 0;
        for mut stage in stages.into_iter().filter(|stage| stage.outbound) {
            stage.clear_proof(Phase::Expired);
            stage.decision = None;
            self.close_stage(stage, now)?;
            closed += 1;
        }
        Ok(closed)
    }

    pub(super) fn open_invitations(&self) -> Result<()> {
        self.open_invitations_at(wall())
    }

    fn open_invitations_at(&self, wall: u64) -> Result<()> {
        if self.public_relay {
            return Ok(());
        }
        let clock = Clock::new(self.groups.admission.invitation_clock_floor(), wall);
        let trusted = clock.anchor.is_some();
        *self.invitations.clock.lock().unwrap() = clock;
        self.invitations.unreadable.store(0, Ordering::Relaxed);
        if trusted {
            self.prune_closed_stages(wall)?;
        }
        for marker in self.groups.admission.closed_invitations() {
            let path = self.closed_stage_path(marker)?;
            match self.read_stage(&path, marker.group) {
                Ok(Some(stage)) if stage.same_invitation(marker) && !stage.open() => {
                    self.invitations
                        .closed
                        .lock()
                        .unwrap()
                        .insert((marker.group, marker.offer), stage);
                }
                Ok(None) => {}
                _ => {
                    self.invitations.unreadable.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        // A group's first open invitation has the old file; each further one (E-74) its own.
        let mut open = Vec::new();
        for group in self.groups.admission.invitation_groups() {
            open.push((group, None, self.stage_path(group)?));
        }
        for further in self.groups.admission.further_invitations() {
            let path = self.further_stage_path(further.group, further.offer)?;
            open.push((further.group, Some(further.offer), path));
        }
        for (group, further, path) in open {
            let mut stage = match self.read_stage(&path, group) {
                Ok(Some(stage)) if further.is_none_or(|offer| stage.offer() == offer) => stage,
                Ok(None) => {
                    // The reservation was saved, its stage never was: the place is free again.
                    match further {
                        Some(offer) => self.groups.admission.release_invitation(group, offer)?,
                        None => self.groups.admission.release_first_invitation(group)?,
                    }
                    continue;
                }
                _ => {
                    self.invitations.unreadable.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            };
            if !trusted
                || stage.reference.expires_ms <= wall
                || (!stage.outbound && self.is_blocked(&stage.peer.node_id()))
            {
                stage.clear_proof(Phase::Expired);
                stage.decision = None;
                self.close_stage(stage, if trusted { wall } else { 0 })?;
            } else if !stage.open() {
                self.close_stage(stage, wall)?;
            } else {
                self.invitations
                    .stages
                    .lock()
                    .unwrap()
                    .insert((group, stage.offer()), stage);
            }
        }
        self.reconcile_stage_files()
    }

    fn reconcile_stage_files(&self) -> Result<()> {
        let base = storage::state_path(&self.control_socket, ".group-invite-")?;
        let prefix = base
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid invitation path")?;
        let further_base = storage::state_path(&self.control_socket, ".group-offer-")?;
        let further_prefix = further_base
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid invitation path")?;
        let pending = self.groups.admission.invitation_groups();
        let further = self.groups.admission.further_invitations();
        let closed = self.groups.admission.closed_invitations();
        for entry in fs::read_dir(base.parent().context("missing invitation folder")?)? {
            let entry = entry?;
            let name = entry.file_name();
            // A further open invitation's file (E-74) is kept while the store lists it.
            if let Some((group, offer)) = name
                .to_str()
                .and_then(|name| name.strip_prefix(further_prefix))
                .and_then(|name| name.strip_suffix(".json"))
                .and_then(|id| id.split_once('-'))
            {
                let (Ok(group), Ok(offer)) = (group.parse::<NodeId>(), offer.parse::<Uuid>())
                else {
                    continue;
                };
                let listed = further
                    .iter()
                    .any(|open| open.group == group && open.offer == offer);
                if !listed && matches!(self.read_stage(&entry.path(), group), Ok(Some(_))) {
                    storage::remove_private_state(&entry.path(), self.identity.id(), STAGE_BYTES)?;
                }
                continue;
            }
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_prefix(prefix))
                .and_then(|name| name.strip_suffix(".json"))
            else {
                continue;
            };
            let (group, offer) = id
                .split_once('-')
                .map_or((id, None), |(group, offer)| (group, Some(offer)));
            let Ok(group) = group.parse::<NodeId>() else {
                continue;
            };
            let keep = if let Some(offer) = offer {
                let Ok(offer) = offer.parse::<Uuid>() else {
                    continue;
                };
                closed
                    .iter()
                    .any(|marker| marker.group == group && marker.offer == offer)
            } else {
                pending.contains(&group)
            };
            if !keep && matches!(self.read_stage(&entry.path(), group), Ok(Some(_))) {
                storage::remove_private_state(&entry.path(), self.identity.id(), STAGE_BYTES)?;
            }
        }
        Ok(())
    }

    fn read_stage(&self, path: &Path, group: NodeId) -> Result<Option<Stage>> {
        storage::discard_private_temporary(path, self.identity.id(), STAGE_BYTES)?;
        let stage = storage::read_private_json::<Stage>(path, STAGE_BYTES)?;
        if let Some(stage) = &stage {
            ensure!(
                stage.version == storage::version::GROUP_INVITE_STAGE
                    && stage.group() == group
                    && stage.proof.len() < MAX_EVENTS,
                "invalid invitation staging file"
            );
            ensure!(
                stage.outbound || stage.signed_add.is_none(),
                "inbound stage holds a signed add"
            );
        }
        Ok(stage)
    }

    /// Drop closed records whose invitation has expired, with their closed stage files. While
    /// an invitation can still be live, its closed record stays and refuses a replay or a
    /// second answer; once expired, `require_live` refuses it without the record.
    fn prune_closed_stages(&self, now: u64) -> Result<()> {
        let expired = self.groups.admission.prune_closed_invitations(now)?;
        for marker in expired {
            self.invitations
                .closed
                .lock()
                .unwrap()
                .remove(&(marker.group, marker.offer));
            storage::remove_private_state(
                &self.closed_stage_path(marker)?,
                self.identity.id(),
                STAGE_BYTES,
            )?;
        }
        Ok(())
    }

    fn reap_stages(&self, now: u64) -> Result<()> {
        let expired = self
            .invitations
            .stages
            .lock()
            .unwrap()
            .values()
            .filter(|stage| stage.reference.expires_ms <= now)
            .cloned()
            .collect::<Vec<_>>();
        for mut stage in expired {
            stage.clear_proof(Phase::Expired);
            stage.decision = None;
            self.close_stage(stage, now)?;
        }
        self.prune_closed_stages(now)
    }

    fn require_live(&self, expiry: u64, now: u64) -> Result<()> {
        ensure!(
            expiry > now && expiry - now <= MAX_WAIT_MS,
            "invitation expiry is outside the seven-day window"
        );
        Ok(())
    }

    fn pinned_invite_route(&self, peer: PublicKey) -> Option<SocketAddr> {
        self.router
            .lock()
            .unwrap()
            .next_hop(&peer.node_id())
            .filter(|hop| hop.expected_peer == Some(peer))
            .map(|hop| hop.via)
    }

    /// A saved nearby offer or decision must not hold Android's one control worker while
    /// waiting for a radio link, a peer's response or an earlier exchange to time out.
    async fn start_invitation_exchange(&self, stage: &Stage) {
        if self.discovery.is_some()
            && (stage.outbound || stage.unsolicited)
            && self.pinned_invite_route(stage.peer).is_none()
        {
            self.invitations.adapter_ready.notify_one();
        } else {
            let _ = self.poll_invitation(stage).await;
        }
    }

    fn sign_invite(&self, stage: &Stage, kind: Kind, body: &[u8]) -> Result<Invitation> {
        Ok(Invitation::sign(
            &self.identity,
            stage.peer,
            stage.group(),
            stage.offer(),
            kind,
            body,
            None,
        )?)
    }

    pub(super) async fn invite_create(
        &self,
        group: NodeId,
        contact: Option<NodeId>,
        card: Option<String>,
        label: String,
        via: Option<SocketAddr>,
        lifetime_ms: Option<u64>,
    ) -> Result<Value> {
        self.invite_guard()?;
        let lifetime = lifetime_ms.unwrap_or(MAX_WAIT_MS);
        ensure!(
            (1..=MAX_WAIT_MS).contains(&lifetime),
            "invitation lifetime must be positive and at most seven days"
        );
        let (peer, stranger) = match (contact, card) {
            (Some(id), None) => (self.contact(&id).context("no pinned contact")?, false),
            (None, Some(card)) => (pathweft_core::ContactCard::parse(&card)?.key, true),
            _ => bail!("provide exactly one contact or recipient card"),
        };
        ensure!(
            peer.node_id() != self.identity.id() && !self.is_blocked(&peer.node_id()),
            "recipient is unavailable"
        );
        let _operation = self.invitations.operations.lock().await;
        let now = self.invite_now()?;
        ensure!(
            !self.is_blocked(&peer.node_id()),
            "recipient is unavailable"
        );
        self.reap_stages(now)?;
        self.invitations
            .may_offer(group, peer, self.group_member_count(group))?;
        let stage = self
            .prepare_outgoing_stage(group, peer, label, via, lifetime, now)
            .await?;
        self.reserve_stage(stage.clone(), now)?;
        drop(_operation);
        if !stranger {
            self.start_invitation_exchange(&stage).await;
        }
        Ok(json!({"group":group,"offer":stage.offer(),"reference":stage.reference.encode()}))
    }

    /// The candidate stays private until reserve_unblocked_stage commits it.
    /// No membership entry is published until the recipient accepts.
    async fn prepare_outgoing_stage(
        &self,
        group: NodeId,
        peer: PublicKey,
        label: String,
        via: Option<SocketAddr>,
        lifetime: u64,
        now: u64,
    ) -> Result<Stage> {
        let staged = self
            .group_operation_raw(
                Some(group),
                Operation::InviteStage {
                    recipient: peer,
                    label,
                },
            )
            .await?;
        let reference = InvitationReference {
            inviter: self.identity.public_key(),
            group,
            offer: Uuid::new_v4(),
            expires_ms: now
                .checked_add(lifetime)
                .context("invitation expiry overflow")?,
            route: via.or_else(|| (!self.listen.ip().is_unspecified()).then_some(self.listen)),
        };
        let mut stage = Stage {
            version: storage::version::GROUP_INVITE_STAGE,
            reference,
            peer,
            outbound: true,
            unsolicited: false,
            phase: Phase::Outbound,
            signed_offer: None,
            signed_add: None,
            decision: None,
            page: 0,
            proof: serde_json::from_value(staged["proof"].clone())?,
            preview: None,
            internet_sent: false,
        };
        let mut body = stage.reference.expires_ms.to_be_bytes().to_vec();
        body.extend(hex::decode(staged["add"].as_str().context("missing add")?)?);
        body.extend(hex::decode(
            staged["proposal"].as_str().context("missing proposal")?,
        )?);
        stage.signed_add = Some(serde_json::from_value(staged["signed_add"].clone())?);
        stage.signed_offer = Some(self.sign_invite(&stage, Kind::Offer, &body)?);
        Ok(stage)
    }

    pub(super) async fn app_group_add(
        &self,
        caller: GroupCaller,
        group: NodeId,
        contact: NodeId,
    ) -> Result<Value> {
        const UNAVAILABLE: &str = "recipient is outside the app grant";
        self.invite_guard()?;
        let owner = self.identity.id();
        let (channel, peer) = self.with_groups_grant(&caller, |grant| {
            ensure!(
                grant.contacts.contains(&contact) && !self.is_blocked(&contact),
                UNAVAILABLE
            );
            Ok((
                grant.channel.clone(),
                self.contact(&contact).context(UNAVAILABLE)?,
            ))
        })?;
        ensure!(
            self.groups.app_group_admin(group, owner, &channel).await?,
            "you are not a group admin"
        );
        let revision = self
            .groups
            .group_revision(group)
            .context("group unavailable to this app")?;
        // Creating the proof can wait for a busy group. Do not hold the
        // invitation lock (needed by block and forget) or grant while waiting.
        let candidate = self
            .prepare_outgoing_stage(
                group,
                peer,
                String::new(),
                None,
                MAX_WAIT_MS,
                self.invite_now()?,
            )
            .await;
        let _operation = self.invitations.operations.lock().await;
        self.groups
            .with_app_group(group, owner, &channel, || {
                self.with_groups_grant(&caller, |grant| {
                    ensure!(grant.channel == &channel, APP_NO_GROUPS_PERMISSION);
                    ensure!(
                        self.groups.checked_app_group(group, owner, &channel)?,
                        "you are not a group admin"
                    );
                    ensure!(
                        self.groups.group_revision(group) == Some(revision),
                        "group changed; retry the invitation"
                    );
                    let blocks = self.blocks.lock().unwrap();
                    ensure!(
                        grant.contacts.contains(&contact)
                            && !blocks.contains(&contact)
                            && self.contact(&contact) == Some(peer),
                        UNAVAILABLE
                    );
                    // Never return a proof, offer, route or owner-only state error.
                    let stage = candidate.context("could not prepare group invitation")?;
                    let now = self.invite_now()?;
                    self.require_live(stage.reference.expires_ms, now)?;
                    const UNSAVED: &str = "could not save group invitation";
                    self.reap_stages(now).context(UNSAVED)?;
                    // The app's own group and the contact it chose: this says nothing about
                    // other groups or other people.
                    self.invitations
                        .may_offer(group, peer, self.group_member_count(group))?;
                    self.reserve_unblocked_stage(stage, now).context(UNSAVED)
                })
            })
            .await?;
        // The durable offer belongs to Pathweft. Wake its ordinary worker
        // instead of holding the app socket open for a network round trip.
        self.invitations.adapter_ready.notify_one();
        Ok(json!({"invited":true}))
    }

    pub(super) async fn invite_import(
        &self,
        reference: &str,
        via: Option<SocketAddr>,
    ) -> Result<Value> {
        self.invite_guard()?;
        let mut reference = InvitationReference::decode(reference)?;
        reference.route = via.or(reference.route);
        ensure!(
            reference.inviter.node_id() != self.identity.id()
                && !self.is_blocked(&reference.inviter.node_id()),
            "inviter is unavailable"
        );
        let _operation = self.invitations.operations.lock().await;
        let now = self.invite_now()?;
        self.reap_stages(now)?;
        self.require_live(reference.expires_ms, now)?;
        ensure!(
            !self.is_blocked(&reference.inviter.node_id()),
            "inviter is unavailable"
        );
        let stage = Stage {
            version: storage::version::GROUP_INVITE_STAGE,
            peer: reference.inviter,
            reference,
            phase: Phase::Collecting,
            outbound: false,
            unsolicited: false,
            signed_offer: None,
            signed_add: None,
            decision: None,
            page: 0,
            proof: Vec::new(),
            preview: None,
            internet_sent: false,
        };
        self.reserve_stage(stage.clone(), now)?;
        drop(_operation);
        let _ = self.poll_invitation(&stage).await;
        Ok(json!({"group":stage.group(),"offer":stage.offer()}))
    }

    pub(super) async fn invite_list(&self) -> Result<Value> {
        self.ensure_not_personal("keep group invitations")?;
        let _operation = self.invitations.operations.lock().await;
        if let Ok(now) = self.invite_now() {
            self.reap_stages(now)?;
        }
        // Build the stage-only fields while the locks are held, without cloning the stages
        // (and their proofs). The lane is worked out afterwards, so no std lock is held while
        // another one is taken.
        let owner_key = self.identity.public_key();
        let mut rows: Vec<(Value, StageView)> = {
            let stages = self.invitations.stages.lock().unwrap();
            let closed = self.invitations.closed.lock().unwrap();
            stages
                .values()
                .chain(closed.values())
                .map(|stage| {
                    let row = json!({
                        "group":stage.group(), "offer":stage.offer(), "peer":stage.peer,
                        "outbound":stage.outbound,"phase":stage.phase,
                        "expires_ms":stage.reference.expires_ms,
                        "add_event_id":stage.add(owner_key).ok().map(hex::encode),
                        "preview":stage.preview,
                    });
                    (row, StageView::of(stage))
                })
                .collect()
        };
        for (row, stage) in &mut rows {
            // With internet groups off, the row keeps exactly the fields it had before 5C.
            let internet = self.internet_membership(stage.peer.node_id())
                || self.invitations.tracked_lane(stage.group, stage.offer)
                    == Some(internet::Lane::Internet)
                || stage.internet_sent;
            if internet {
                row["lane"] = json!(self.lane_of(stage));
                row["internet_proof_too_long"] =
                    json!(stage.outbound && stage.proof_len > internet::INTERNET_PROOF_EVENTS);
            }
        }
        let rows: Vec<Value> = rows.into_iter().map(|(row, _)| row).collect();
        Ok(json!({
            "invitations":rows,
            "refused":self.invitations.refused.load(Ordering::Relaxed),
        }))
    }

    pub(super) async fn invite_decide(
        &self,
        group: NodeId,
        offer: Uuid,
        accept: bool,
        add_event_id: Option<String>,
    ) -> Result<Value> {
        self.invite_guard()?;
        let _operation = self.invitations.operations.lock().await;
        let now = self.invite_now()?;
        self.reap_stages(now)?;
        let mut stage = self
            .invitations
            .matching(group, offer)
            .filter(|s| !s.outbound)
            .context("no matching incoming invitation")?;
        ensure!(
            !self.is_blocked(&stage.peer.node_id()),
            "inviter is blocked"
        );
        if accept {
            ensure!(
                matches!(stage.phase, Phase::Ready | Phase::Accepted),
                "invitation proof is not ready"
            );
            if let Some(shown) = add_event_id {
                let current = hex::encode(stage.add(self.identity.public_key())?);
                ensure!(
                    shown == current,
                    "the invitation's add event changed since it was shown; review it again"
                );
            }
            if stage.phase == Phase::Ready {
                stage.decision = Some(self.sign_invite(
                    &stage,
                    Kind::Accept,
                    &stage.decision_body(self.identity.public_key())?,
                )?);
                stage.phase = Phase::Accepted;
            }
        } else {
            ensure!(stage.phase != Phase::Expired, "invitation expired");
            if !matches!(stage.phase, Phase::Declined | Phase::NeedsAdmin) {
                stage.decision = if stage.signed_offer.is_some() {
                    let mut body = stage.decision_body(self.identity.public_key())?;
                    if matches!(stage.phase, Phase::Accepted | Phase::Joined) {
                        let leave = Event::sign(
                            &self.identity,
                            *group.as_bytes(),
                            &[stage.add(self.identity.public_key())?],
                            pathweft_core::group::EventBody::Leave,
                        )?;
                        body.extend_from_slice(leave.wire());
                    }
                    Some(self.sign_invite(&stage, Kind::Decline, &body)?)
                } else {
                    None
                };
                stage.clear_proof(Phase::Declined);
            }
        }
        self.groups.admission.save_invitation_clock_floor(now)?;
        if stage.open() {
            self.save_stage(stage.clone())?;
        } else {
            self.close_stage(stage.clone(), now)?;
        }
        drop(_operation);
        self.start_invitation_exchange(&stage).await;
        Ok(
            json!({"group":group,"offer":offer,"phase":self.invitations.matching(group, offer).map(|row| row.phase)}),
        )
    }

    fn packet_for(&self, key: PublicKey, invitation: Invitation) -> Result<Vec<u8>> {
        let mut packet = self
            .identity
            .seal(key, Payload::GroupInvitation(invitation))?;
        packet.remaining_hops = 0;
        Ok(serde_json::to_vec(&packet)?)
    }

    fn open_invite_packet(&self, bytes: &[u8], key: PublicKey) -> Result<Invitation> {
        let packet: Envelope = serde_json::from_slice(bytes)?;
        ensure!(
            packet.remaining_hops == 0,
            "invitation used a forwarding hop"
        );
        match self.open_incoming(key, &packet)? {
            Some(Payload::GroupInvitation(invite)) => Ok(invite),
            Some(_) => bail!("expected an invitation packet"),
            None => bail!("invitation content has another format"),
        }
    }

    fn make_invite_proof(
        &self,
        group: NodeId,
        offer: Uuid,
        key: PublicKey,
        binding: InvitationBinding<'_>,
    ) -> Result<Vec<u8>> {
        let proof = Invitation::sign(
            &self.identity,
            key,
            group,
            offer,
            Kind::LinkProof,
            b"",
            Some(binding),
        )?;
        self.packet_for(key, proof)
    }

    fn verify_invite(
        &self,
        packet: &Invitation,
        proof: &Invitation,
        key: PublicKey,
    ) -> Result<Vec<u8>> {
        ensure!(
            packet.group == proof.group && packet.offer == proof.offer,
            "invitation link proof names another offer"
        );
        ensure!(
            !self.is_blocked(&key.node_id()),
            "invitation peer is blocked"
        );
        Ok(packet.verify(key, self.identity.public_key(), None)?)
    }

    pub(super) async fn serve_invitation(
        &self,
        link: &mut ProtectedStream<TcpStream>,
        initial: &[u8],
    ) -> Result<()> {
        self.invite_guard()?;
        let context = link.context();
        self.serve_invite_exchange(
            InvitationLink(link),
            initial,
            InvitationBinding::Protected(context.binding()),
        )
        .await
    }

    async fn serve_invite_exchange(
        &self,
        mut link: InvitationLink<'_>,
        initial: &[u8],
        binding: InvitationBinding<'_>,
    ) -> Result<()> {
        let (key, proof) = self.check_invite_proof(initial, binding)?;
        let bytes = link.receive().await?;
        let packets = self.answer_invite(key, &proof, &bytes, binding).await?;
        for packet in packets {
            self.refuse_blocked(&key.node_id())?;
            link.send(&packet).await?;
        }
        Ok(())
    }

    fn check_invite_proof(
        &self,
        initial: &[u8],
        binding: InvitationBinding<'_>,
    ) -> Result<(PublicKey, Invitation)> {
        let envelope: Envelope = serde_json::from_slice(initial)?;
        let peer = envelope.source;
        ensure!(!self.is_blocked(&peer), "invitation peer is blocked");
        let pinned = self.contact(&peer);
        let key = pinned
            .or_else(|| {
                self.invitations
                    .stages
                    .lock()
                    .unwrap()
                    .values()
                    .find(|stage| stage.peer.node_id() == peer && stage.phase != Phase::Expired)
                    .map(|stage| stage.peer)
            })
            .or_else(|| {
                self.invitations
                    .closed
                    .lock()
                    .unwrap()
                    .values()
                    .find(|stage| {
                        stage.peer.node_id() == peer
                            && matches!(
                                stage.phase,
                                Phase::Published
                                    | Phase::Declined
                                    | Phase::NeedsAdmin
                                    | Phase::Stale
                                    | Phase::Joined
                            )
                    })
                    .map(|stage| stage.peer)
            })
            .context("no invitation for this peer")?;
        ensure!(
            self.invitations.inbound_allows(peer, Instant::now()),
            "invitation exchange is paced"
        );
        let proof = self.open_invite_packet(initial, key)?;
        ensure!(
            proof.packet_kind == Kind::LinkProof,
            "expected an invitation link proof"
        );
        ensure!(
            pinned.is_some()
                || self
                    .invitations
                    .matching(proof.group, proof.offer)
                    .is_some_and(|stage| stage.peer == key && stage.phase != Phase::Expired),
            "no invitation for this link proof"
        );
        proof.verify(key, self.identity.public_key(), Some(binding))?;
        Ok((key, proof))
    }

    async fn answer_invite(
        &self,
        key: PublicKey,
        proof: &Invitation,
        bytes: &[u8],
        binding: InvitationBinding<'_>,
    ) -> Result<Vec<Vec<u8>>> {
        let request = match self.open_invite_packet(bytes, key) {
            Ok(request) => request,
            Err(error) => {
                self.invitations.record_inbound_failure(key.node_id());
                return Err(error);
            }
        };
        let body = match self.verify_invite(&request, proof, key) {
            Ok(body) => body,
            Err(error) => {
                self.invitations.record_inbound_failure(key.node_id());
                return Err(error);
            }
        };
        let peer = key.node_id();
        let kind = request.packet_kind;
        let group = request.group;
        let offer = request.offer;
        let page = (kind == Kind::Fetch && body.len() == 2)
            .then(|| u16::from_be_bytes([body[0], body[1]]));
        let repeated = page.is_some_and(|page| self.invitations.page_repeated(group, offer, page));
        let now = Instant::now();
        let allowed = if repeated {
            self.invitations.inbound_small_allows(peer, now)
        } else {
            // A Fetch page that makes progress follows the previous page without the fixed gap.
            self.invitations
                .inbound_honest_allows(peer, now, kind == Kind::Fetch)
        };
        if !allowed {
            self.invitations.record_inbound_failure(peer);
            bail!("invitation exchange is paced");
        }
        let responses = match self
            .process_invitation(key, request, &body, internet::Lane::Nearby)
            .await
        {
            Ok(responses) => responses,
            Err(error) => {
                self.invitations.record_inbound_failure(peer);
                return Err(error);
            }
        };
        // Only a request that was accepted uses the honest inbound allowance; repeated pages
        // and failed or refused ones use the small allowance (E-143 review).
        let now = Instant::now();
        let charged = if repeated {
            self.invitations.charge_inbound_small(peer, now)
        } else {
            self.invitations
                .charge_inbound_honest(peer, now, kind == Kind::Fetch)
        };
        if !charged {
            self.invitations.record_inbound_failure(peer);
            bail!("invitation exchange is paced");
        }
        if kind == Kind::Fetch
            && let Some(page) = page
        {
            self.invitations.mark_page_served(group, offer, page);
        }
        self.refuse_blocked(&peer)?;
        let mut packets = vec![self.make_invite_proof(proof.group, proof.offer, key, binding)?];
        for response in responses {
            packets.push(self.packet_for(key, response)?);
        }
        Ok(packets)
    }

    pub(super) async fn adapter_invitation(
        &self,
        handle: &OutboundHandle,
        bytes: &[u8],
    ) -> Result<()> {
        if self.public_relay || self.discovery.is_none() || handle.peer_identity().is_some() {
            return Ok(());
        }
        self.invite_guard()?;
        let (id, reply, packets) = read_adapter_batch(bytes)?;
        let context = handle.context();
        let binding = InvitationBinding::Protected(context.binding());
        let key = match context.direct_contact() {
            Some(key) => key,
            None => {
                // One side confirmed the contact and the other did not (a lost probe answer or
                // a changed link). A valid LinkProof on exactly this link binding, from a pinned
                // and not blocked contact, confirms the contact on this link before the batch
                // is answered as usual.
                let first = packets.first().context("unconfirmed invitation adapter")?;
                let envelope: Envelope = serde_json::from_slice(first)?;
                let source = envelope.source;
                let key = self
                    .contact(&source)
                    .context("unconfirmed invitation adapter")?;
                ensure!(!self.is_blocked(&source), "invitation peer is blocked");
                let proof = self.open_invite_packet(first, key)?;
                ensure!(
                    proof.packet_kind == Kind::LinkProof,
                    "expected an invitation link proof"
                );
                proof.verify(key, self.identity.public_key(), Some(binding))?;
                let first_contact = context.confirm_contact(key)?;
                ensure!(self.group_contact(key.node_id())? == key, "contact changed");
                if first_contact {
                    self.adapter_contact_confirmed(key.node_id(), context);
                }
                key
            }
        };
        ensure!(self.group_contact(key.node_id())? == key, "contact changed");
        if reply {
            let mut pending = self.invitations.pending_reply.lock().unwrap();
            if let Some(waiter) = pending.take_if(|p| p.id == id && p.link == handle.id()) {
                let _ = waiter.answer.send(packets);
            }
            return Ok(());
        }
        let (source, proof) =
            self.check_invite_proof(packets.first().context("empty invitation batch")?, binding)?;
        ensure!(source == key, "invitation contact changed");
        let answer = self
            .answer_invite(key, &proof, &packets[1], binding)
            .await?;
        ensure!(self.group_contact(key.node_id())? == key, "contact changed");
        handle.send_frame(adapter_batch(id, true, &answer)?).await?;
        self.invitations.adapter_ready.notify_one();
        Ok(())
    }

    async fn exchange_adapter_invite(
        &self,
        handle: OutboundHandle,
        stage: &Stage,
        request: Invitation,
    ) -> Result<Vec<Invitation>> {
        let peer = stage.peer;
        ensure!(
            handle.context().direct_contact() == Some(peer)
                && self.group_contact(peer.node_id())? == peer,
            "contact changed"
        );
        let binding = InvitationBinding::Protected(handle.context().binding());
        let count = reply_count(request.packet_kind)?;
        let proof = self.make_invite_proof(stage.group(), stage.offer(), peer, binding)?;
        let id = Uuid::new_v4();
        let frame = adapter_batch(id, false, &[proof, self.packet_for(peer, request)?])?;
        let (answer, receive) = oneshot::channel();
        *self.invitations.pending_reply.lock().unwrap() = Some(PendingReply {
            id,
            link: handle.id(),
            answer,
        });
        let cleanup = PendingCleanup {
            pending: &self.invitations.pending_reply,
            id,
        };
        let limit = self
            .invitations
            .adapter_reply_timeout(stage.group(), stage.offer());
        let result = timeout(limit, async {
            handle.send_frame(frame).await?;
            let packets = receive.await?;
            ensure!(
                packets.len() == count + 1,
                "unexpected invitation response count"
            );
            self.check_invite_answer(stage, binding, &packets)
        })
        .await;
        drop(cleanup);
        match result {
            Ok(Ok(answer)) => {
                self.invitations
                    .adapter_reply_succeeded(stage.group(), stage.offer());
                Ok(answer)
            }
            Ok(Err(error)) => {
                self.invitations
                    .adapter_reply_failed(stage.group(), stage.offer());
                Err(error)
            }
            Err(_) => {
                self.invitations
                    .adapter_reply_failed(stage.group(), stage.offer());
                bail!("invitation adapter answer timed out")
            }
        }
    }

    async fn exchange_invite(
        &self,
        stage: &Stage,
        route: SocketAddr,
        request: Invitation,
    ) -> Result<Vec<Invitation>> {
        ensure!(
            !self.is_blocked(&stage.peer.node_id()),
            "invitation peer is blocked"
        );
        timeout(IO_TIMEOUT, async {
            let _permit = self.links.try_acquire_established(LinkClass::OutboundTcp)?;
            let handshake = self.links.try_acquire_handshake(LinkClass::OutboundTcp)?;
            let stream = TcpStream::connect(route).await?;
            let mut link =
                ProtectedStream::connect_initiator(stream, self.links.auth_config_outbound(None))
                    .await?;
            drop(handshake);
            let context = link.context();
            self.run_invite_exchange(
                InvitationLink(&mut link),
                stage,
                request,
                InvitationBinding::Protected(context.binding()),
            )
            .await
        })
        .await?
    }

    async fn run_invite_exchange(
        &self,
        mut link: InvitationLink<'_>,
        stage: &Stage,
        request: Invitation,
        binding: InvitationBinding<'_>,
    ) -> Result<Vec<Invitation>> {
        let mut first = PREFIX.to_vec();
        first.extend(self.make_invite_proof(stage.group(), stage.offer(), stage.peer, binding)?);
        link.send(&first).await?;
        let reply_count = reply_count(request.packet_kind)?;
        link.send(&self.packet_for(stage.peer, request)?).await?;
        let mut packets = Vec::with_capacity(reply_count + 1);
        for _ in 0..=reply_count {
            packets.push(link.receive().await?);
        }
        self.check_invite_answer(stage, binding, &packets)
    }

    fn check_invite_answer(
        &self,
        stage: &Stage,
        binding: InvitationBinding<'_>,
        packets: &[Vec<u8>],
    ) -> Result<Vec<Invitation>> {
        let proof = self.open_invite_packet(&packets[0], stage.peer)?;
        ensure!(
            proof.packet_kind == Kind::LinkProof
                && proof.group == stage.group()
                && proof.offer == stage.offer(),
            "wrong invitation response"
        );
        proof.verify(stage.peer, self.identity.public_key(), Some(binding))?;
        let mut responses = Vec::with_capacity(packets.len() - 1);
        for bytes in &packets[1..] {
            let packet = self.open_invite_packet(bytes, stage.peer)?;
            self.verify_invite(&packet, &proof, stage.peer)?;
            responses.push(packet);
        }
        Ok(responses)
    }

    async fn process_invitation(
        &self,
        peer: PublicKey,
        request: Invitation,
        body: &[u8],
        lane: internet::Lane,
    ) -> Result<Vec<Invitation>> {
        let _operation = self.invitations.operations.lock().await;
        let now = self.invite_now()?;
        let owner = self.identity.public_key();
        ensure!(
            !self.is_blocked(&peer.node_id()),
            "invitation peer is blocked"
        );
        if request.packet_kind == Kind::Offer {
            self.reap_stages(now)?;
            ensure!(
                self.contact(&peer.node_id()) == Some(peer),
                "unsolicited invitation"
            );
            ensure!(
                !self.is_closed(request.group, request.offer),
                "invitation is closed"
            );
            let open = self.invitations.in_group(request.group);
            if !open.is_empty() {
                ensure!(
                    open.iter().any(|stage| stage.peer == peer
                        && stage.offer() == request.offer
                        && stage.signed_offer.as_ref() == Some(&request)),
                    "group already has an outstanding invitation"
                );
                return Ok(Vec::new());
            }
            let expires_ms = u64::from_be_bytes(body[..8].try_into().unwrap());
            self.require_live(expires_ms, now)?;
            self.reserve_stage(
                Stage {
                    version: storage::version::GROUP_INVITE_STAGE,
                    reference: InvitationReference {
                        inviter: peer,
                        group: request.group,
                        offer: request.offer,
                        expires_ms,
                        route: None,
                    },
                    peer,
                    phase: Phase::Collecting,
                    signed_offer: Some(request),
                    signed_add: None,
                    decision: None,
                    page: 0,
                    proof: Vec::new(),
                    preview: None,
                    outbound: false,
                    unsolicited: true,
                    internet_sent: false,
                },
                now,
            )?;
            return Ok(Vec::new());
        }
        let mut stage = self
            .invitations
            .matching(request.group, request.offer)
            .filter(|s| {
                s.outbound
                    && s.peer == peer
                    && s.offer() == request.offer
                    && (s.open()
                        || s.phase == Phase::Published
                            && matches!(request.packet_kind, Kind::Accept | Kind::Decline)
                        || matches!(
                            s.phase,
                            Phase::Declined | Phase::NeedsAdmin | Phase::Expired | Phase::Stale
                        ) && request.packet_kind == Kind::Decline
                        || s.phase == Phase::Stale && request.packet_kind == Kind::Accept)
            })
            .context("no matching outgoing invitation")?;
        let closed_decline = request.packet_kind == Kind::Decline
            && matches!(
                stage.phase,
                Phase::Declined | Phase::NeedsAdmin | Phase::Expired | Phase::Stale
            );
        if !closed_decline {
            self.require_live(stage.reference.expires_ms, now)?;
        }
        // 4.1 rule 3: a full group takes no further internet request from a non-member, so no
        // page or add is produced for the 9th person. A repeated Accept for an offer already
        // published (or refused as stale) is still answered: its reply may have been lost.
        if lane == internet::Lane::Internet
            && matches!(request.packet_kind, Kind::Fetch | Kind::Accept)
            && self
                .groups
                .group_members(request.group)
                .is_some_and(|members| {
                    members.len() >= internet::INTERNET_GROUP_MAX
                        && !members.contains(&peer.node_id())
                })
            && !(request.packet_kind == Kind::Accept
                && matches!(stage.phase, Phase::Published | Phase::Stale))
        {
            bail!("the group is full");
        }
        match request.packet_kind {
            Kind::Fetch => {
                let index = u16::from_be_bytes(body.try_into().unwrap());
                let start = usize::from(index) * MAX_GROUP_EVENTS;
                ensure!(
                    matches!(stage.phase, Phase::Outbound | Phase::Delivered)
                        && start < stage.proof.len(),
                    "no such proof page"
                );
                let end = (start + MAX_GROUP_EVENTS).min(stage.proof.len());
                let wires = stage.proof[start..end]
                    .iter()
                    .map(hex::decode)
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let offer = stage
                    .signed_offer
                    .as_ref()
                    .context("missing signed offer")?;
                let page = InvitationPage {
                    digest: offer.offer_digest(owner, peer)?,
                    index,
                    final_page: end == stage.proof.len(),
                    events: wires.iter().map(Vec::as_slice).collect(),
                };
                let page = self.sign_invite(&stage, Kind::Page, &page.encode()?)?;
                if lane == internet::Lane::Internet {
                    // A10: one reply per request, the page only (the invitee holds the signed
                    // offer), and no proof longer than 24 events over the internet.
                    ensure!(
                        stage.proof.len() <= internet::INTERNET_PROOF_EVENTS,
                        "invitation proof is too long for the internet"
                    );
                    // A8.4: an offer gets no answer, so its first Fetch shows it arrived.
                    if stage.phase == Phase::Outbound {
                        stage.phase = Phase::Delivered;
                        self.save_stage(stage.clone())?;
                    }
                    self.invitations
                        .lane(&stage, internet::Lane::Internet, true);
                    return Ok(vec![page]);
                }
                Ok(vec![offer.clone(), page])
            }
            Kind::Accept => {
                ensure!(
                    body == stage.decision_body(owner)?,
                    "consent refers to another invitation or add"
                );
                if stage.phase == Phase::Stale {
                    return Ok(vec![self.sign_invite(&stage, Kind::Stale, body)?]);
                }
                self.groups.admission.save_invitation_clock_floor(now)?;
                let operation = if stage.phase == Phase::Published {
                    Operation::InviteConfirmation {
                        recipient: peer,
                        add: stage.add(owner)?,
                    }
                } else {
                    Operation::InvitePublish {
                        recipient: peer,
                        wire: stage.signed_add.clone().context("missing staged add")?,
                    }
                };
                let result = self.group_request(Some(stage.group()), operation).await?;
                if result["stale"] == true {
                    let refusal = self.sign_invite(&stage, Kind::Stale, body)?;
                    stage.clear_proof(Phase::Stale);
                    self.close_stage(stage, now)?;
                    return Ok(vec![refusal]);
                }
                let mut confirmation_body = body.to_vec();
                confirmation_body.extend(hex::decode(
                    result["signed_add"]
                        .as_str()
                        .or(stage.signed_add.as_deref())
                        .context("missing signed add")?,
                )?);
                let confirmation = self.sign_invite(&stage, Kind::Published, &confirmation_body)?;
                if stage.phase != Phase::Published {
                    stage.clear_proof(Phase::Published);
                    // Release this offer's pending place for the next member. A duplicate Accept
                    // or a later Decline still finds this exact offer in the closed history.
                    self.close_stage(stage, now)?;
                }
                Ok(vec![confirmation])
            }
            Kind::Decline => {
                let decision = body
                    .get(..64)
                    .context("decline refers to another invitation or add")?;
                ensure!(
                    decision == stage.decision_body(owner)?.as_slice(),
                    "decline refers to another invitation or add"
                );
                let leave = body
                    .get(64..)
                    .filter(|wire| !wire.is_empty())
                    .map(hex::encode);
                if closed_decline {
                    // An exact invited key (no contact check here: the stage match above
                    // already binds it) gets closed or needs admin as before. A repeated
                    // decline carrying a signed leave on a Stale or Expired stage still runs
                    // InviteRevoke, so a member who declined is removed.
                    if !(matches!(stage.phase, Phase::Stale | Phase::Expired) && leave.is_some()) {
                        let kind = if stage.phase == Phase::NeedsAdmin {
                            Kind::NeedsAdmin
                        } else {
                            Kind::Closed
                        };
                        return Ok(vec![self.sign_invite(&stage, kind, decision)?]);
                    }
                }
                self.groups.admission.save_invitation_clock_floor(now)?;
                let result = self
                    .group_request(
                        Some(stage.group()),
                        Operation::InviteRevoke {
                            recipient: peer,
                            add: stage.add(owner)?,
                            leave,
                        },
                    )
                    .await?;
                let needs_admin = result["needs_admin"] == true;
                stage.clear_proof(if needs_admin {
                    Phase::NeedsAdmin
                } else {
                    Phase::Declined
                });
                let kind = if needs_admin {
                    Kind::NeedsAdmin
                } else {
                    Kind::Closed
                };
                let response = vec![self.sign_invite(&stage, kind, decision)?];
                self.close_stage(stage, now)?;
                Ok(response)
            }
            _ => bail!("unexpected invitation request"),
        }
    }

    async fn poll_invitation(&self, current: &Stage) -> Result<()> {
        let _poll = self.invitations.polls.lock().await;
        let stage = self
            .invitations
            .matching(current.group(), current.offer())
            .context("invitation is closed")?;
        self.require_live(stage.reference.expires_ms, self.invite_now()?)?;
        if !stage.open() && !matches!(stage.phase, Phase::Declined | Phase::NeedsAdmin) {
            return Ok(());
        }
        let decision = !stage.outbound
            && stage.decision.is_some()
            && matches!(stage.phase, Phase::Declined | Phase::NeedsAdmin);
        if decision
            && self.invitations.decline_tries(stage.group(), stage.offer()) >= DECLINE_RETRY_LIMIT
        {
            return Ok(());
        }
        let pinned = self.contact(&stage.peer.node_id()) == Some(stage.peer);
        let route = if pinned {
            self.pinned_invite_route(stage.peer).or_else(|| {
                (!stage.outbound && !stage.unsolicited)
                    .then_some(stage.reference.route)
                    .flatten()
            })
        } else {
            stage.reference.route
        };
        let request = if stage.outbound {
            // Strangers pull their offer after importing the reference.
            if !pinned || stage.phase != Phase::Outbound {
                return Ok(());
            }
            stage.signed_offer.clone().context("missing signed offer")?
        } else {
            match stage.phase {
                Phase::Collecting => {
                    self.sign_invite(&stage, Kind::Fetch, &stage.page.to_be_bytes())?
                }
                Phase::Accepted | Phase::Declined | Phase::NeedsAdmin => {
                    let Some(decision) = stage.decision.clone() else {
                        return Ok(());
                    };
                    decision
                }
                _ => return Ok(()),
            }
        };
        let kind = request.packet_kind;
        let peer = stage.peer.node_id();
        let mut repeated = false;
        let exchanged = if let Some(route) = route {
            if decision {
                pace(&self.invitations.decision_rate, peer)?;
            } else {
                repeated = self.invitations.begin_outbound_request(&stage, &request)?;
            }
            let exchanged = self.exchange_invite(&stage, route, request).await;
            if decision {
                // A cancelled exchange never reaches this line, so it is not a try.
                self.invitations
                    .count_decline_try(stage.group(), stage.offer());
            }
            exchanged
        } else {
            if pinned {
                self.seek_group_adapter(peer).await;
            }
            match self.links.group_adapter(peer).filter(|_| pinned) {
                Some((_, handle)) => {
                    if decision {
                        pace(&self.invitations.decision_rate, peer)?;
                    } else {
                        repeated = self.invitations.begin_outbound_request(&stage, &request)?;
                    }
                    let exchanged = self.exchange_adapter_invite(handle, &stage, request).await;
                    if decision {
                        self.invitations
                            .count_decline_try(stage.group(), stage.offer());
                    }
                    exchanged
                }
                // 5C (A8.1): no route and no adapter: the request goes over the internet, and
                // its answer comes back as a separate packet.
                None => return self.internet_invite_request(&stage, request).await,
            }
        };
        let responses = match exchanged {
            Ok(responses) => responses,
            Err(error) => {
                if !decision {
                    self.invitations.record_outbound_small(peer);
                }
                return Err(error);
            }
        };
        self.invitations.lane(
            &stage,
            internet::Lane::Nearby,
            self.internet_membership(peer),
        );
        let result = self.apply_invite_answer(&stage, kind, &responses).await;
        if result.is_ok() {
            // A8.5: an answer on this lane ends the re-issue schedule too.
            self.invitations.clear_waiting(stage.group(), stage.offer());
            if !decision {
                self.invitations.record_outbound_progress(peer, repeated);
            }
        } else if !decision {
            self.invitations.record_outbound_small(peer);
        }
        result
    }

    /// The checks and state changes for the answer to a request, shared by the nearby exchange
    /// and by answers that arrive over the internet (A8.3). `before` is the stage as it was when
    /// the request went out for the nearby exchange, but for an internet answer it is the stage
    /// as it is when the answer arrives; an answer for a stage that has moved on since is
    /// refused.
    async fn apply_invite_answer(
        &self,
        before: &Stage,
        kind: Kind,
        responses: &[Invitation],
    ) -> Result<()> {
        let stage = before;
        let _operation = self.invitations.operations.lock().await;
        let now = self.invite_now()?;
        let mut stage = self
            .invitations
            .matching(stage.group(), stage.offer())
            .filter(|current| current.phase == stage.phase)
            .context("invitation changed while waiting")?;
        self.require_live(stage.reference.expires_ms, now)?;
        ensure!(
            !self.is_blocked(&stage.peer.node_id()),
            "inviter is blocked"
        );
        let owner = self.identity.public_key();
        match (kind, responses) {
            (Kind::Fetch, [offer, page])
                if offer.packet_kind == Kind::Offer && page.packet_kind == Kind::Page =>
            {
                let offer_bytes = offer.verify(stage.peer, owner, None)?;
                ensure!(
                    offer_bytes[..8] == stage.reference.expires_ms.to_be_bytes(),
                    "invitation expiry changed"
                );
                ensure!(
                    stage
                        .signed_offer
                        .as_ref()
                        .is_none_or(|previous| previous == offer),
                    "signed invitation changed"
                );
                let bytes = page.verify(stage.peer, owner, None)?;
                let page = InvitationPage::decode(&bytes)?;
                ensure!(
                    page.digest == offer.offer_digest(stage.peer, owner)?
                        && page.index == stage.page,
                    "wrong invitation proof page"
                );
                ensure!(
                    stage.proof.len() + page.events.len() < MAX_EVENTS,
                    "invitation proof is full"
                );
                ensure!(
                    page.final_page
                        || (page.events.len() == MAX_GROUP_EVENTS
                            && stage.proof.len() + page.events.len() < MAX_EVENTS - 1),
                    "incomplete invitation page"
                );
                stage.signed_offer = Some(offer.clone());
                stage.proof.extend(page.events.into_iter().map(hex::encode));
                stage.page += 1;
                if page.final_page {
                    match crate::groups::invitations::verify_proof(
                        stage.group(),
                        stage.inviter(),
                        owner,
                        stage.add(owner)?,
                        &stage.proposal(owner)?,
                        &stage.proof,
                    ) {
                        Ok(mut preview) => {
                            let retained = self
                                .group_request(
                                    Some(stage.group()),
                                    Operation::InvitePreview {
                                        inviter: stage.inviter(),
                                        proof: stage.proof.clone(),
                                        add: stage.add(owner)?,
                                        message: stage.proposal(owner)?,
                                    },
                                )
                                .await?;
                            if retained["reason"].is_string() {
                                stage.clear_proof(Phase::Declined);
                                stage.preview = Some(retained);
                                return self.close_stage(stage, now);
                            }
                            if retained["former"].is_string() {
                                preview["former"] = retained["former"].clone();
                            }
                            stage.phase = Phase::Ready;
                            stage.preview = Some(preview);
                        }
                        Err(error) => {
                            stage.clear_proof(Phase::Declined);
                            self.close_stage(stage, now)?;
                            return Err(error);
                        }
                    }
                }
            }
            (Kind::Accept, [refusal]) if refusal.packet_kind == Kind::Stale => {
                ensure!(
                    refusal.verify(stage.peer, owner, None)? == stage.decision_body(owner)?,
                    "refusal refers to another add"
                );
                stage.clear_proof(Phase::Stale);
                stage.decision = None;
            }
            (Kind::Accept, [confirmation]) if confirmation.packet_kind == Kind::Published => {
                let signed = confirmation.verify(stage.peer, owner, None)?;
                let event = stage.confirmed_add(owner, &signed)?;
                let add = event.id();
                self.groups.admission.save_invitation_clock_floor(now)?;
                let outcome = self
                    .group_request(
                        Some(stage.group()),
                        Operation::InviteJoin {
                            inviter: stage.peer.node_id(),
                            proof: stage.proof.clone(),
                            add,
                            signed_add: Box::new(event),
                        },
                    )
                    .await?;
                stage.clear_proof(if outcome["stale"] == true {
                    Phase::Stale
                } else if outcome["reason"] == "group_store_full" {
                    Phase::Declined
                } else {
                    Phase::Joined
                });
                if outcome["reason"].is_string() {
                    stage.preview = Some(outcome);
                }
                stage.decision = None;
            }
            (Kind::Decline, [response]) if response.packet_kind == Kind::NeedsAdmin => {
                ensure!(
                    response.verify(stage.peer, owner, None)? == stage.decision_body(owner)?,
                    "leave status refers to another add"
                );
                stage.phase = Phase::NeedsAdmin;
                stage.decision = None;
            }
            (Kind::Decline, [response]) if response.packet_kind == Kind::Closed => {
                ensure!(
                    response.verify(stage.peer, owner, None)? == stage.decision_body(owner)?,
                    "leave confirmation refers to another add"
                );
                stage.phase = Phase::Declined;
                if self.groups.knows_group(stage.group()) {
                    let decision = stage
                        .decision
                        .as_ref()
                        .context("decline decision is missing")?;
                    let signed = decision.verify(owner, stage.peer, None)?;
                    if signed.len() > 64 {
                        self.group_request(
                            Some(stage.group()),
                            Operation::InviteLeave {
                                wire: hex::encode(&signed[64..]),
                            },
                        )
                        .await?;
                    }
                }
                stage.decision = None;
            }
            (Kind::Offer, []) => stage.phase = Phase::Delivered,
            _ => bail!("invitation response was incomplete"),
        }
        self.groups.admission.save_invitation_clock_floor(now)?;
        let peer = stage.peer.node_id();
        let saved = if stage.open() {
            self.save_stage(stage)
        } else {
            self.close_stage(stage, now)
        };
        if saved.is_ok() {
            self.invitations
                .exchange_succeeded(peer, kind == Kind::Fetch);
        }
        saved
    }

    /// How long until the worker should wake for an early retry of a stage that has a live
    /// nearby path. Stages without one (for example an internet wait) use the ordinary tick.
    fn invitation_retry_wait(&self) -> Option<Duration> {
        // Only open stages set an early retry wake. Closed decisions never cause an early
        // wake-up by themselves (E-143).
        let peers: Vec<PublicKey> = {
            let stages = self.invitations.stages.lock().unwrap();
            stages
                .values()
                .filter(|stage| stage.open() && stage.current_request().is_some())
                .map(|stage| stage.peer)
                .collect()
        };
        let mut earliest: Option<Duration> = None;
        for peer in peers {
            let id = peer.node_id();
            if self.contact(&id) != Some(peer) || self.is_blocked(&id) {
                continue;
            }
            if self.pinned_invite_route(peer).is_none() && self.links.group_adapter(id).is_none() {
                continue;
            }
            if let Some(wait) = self.invitations.exchange_wait_for(id) {
                earliest = Some(earliest.map_or(wait, |current: Duration| current.min(wait)));
            }
        }
        earliest
    }

    pub(super) async fn invitation_worker(self: Arc<Self>) {
        if self.public_relay {
            return std::future::pending().await;
        }
        let mut open_changes = self.invitations.subscribe_open_changes();
        let mut backoff = false;
        loop {
            if backoff {
                // A failed pass waits the full SPACING; only a real open-stage change wakes
                // it early (E-143 review).
                tokio::select! {
                    _ = sleep(SPACING) => {},
                    _ = open_changes.changed() => {},
                }
            } else {
                // Wake at the next early retry when one is sooner than the ordinary ten-second
                // housekeeping pass; a link coming up or an open stage changing wakes us at
                // once.
                let wait = self
                    .invitation_retry_wait()
                    .map_or(SPACING, |wait| wait.clamp(MIN_RETRY_WAKE, SPACING));
                tokio::select! {
                    _ = sleep(wait) => {},
                    _ = self.invitations.adapter_ready.notified() => {},
                    _ = open_changes.changed() => {},
                }
            }
            backoff = !self.invitation_pass().await;
        }
    }

    pub(super) async fn invitation_pass(&self) -> bool {
        if self.public_relay {
            return true;
        }
        let now = {
            let _operation = self.invitations.operations.lock().await;
            let Ok(now) = self.invite_now() else {
                return false;
            };
            let result = if self.invitations.stages.lock().unwrap().is_empty() {
                Ok(())
            } else {
                let trusted_wall = wall().min(now);
                self.groups
                    .admission
                    .save_invitation_clock_floor(trusted_wall)
                    .and_then(|()| self.reap_stages(now))
            };
            if result.is_err() {
                self.emit("group_invitations_error", json!({}));
                return false;
            }
            now
        };
        // Subscribe before looking for closed work so a new offer saved at any point during
        // this pass is noticed and cancels the closed exchange.
        let mut open_changes = self.invitations.subscribe_open_changes();
        let mut attempted = BTreeSet::new();
        let mut closed_done = false;
        loop {
            // Open stages always go first: poll each one not yet tried in this pass, then look
            // again so a stage that arrived or changed meanwhile is handled too.
            let mut pending = Vec::new();
            {
                let stages = self.invitations.stages.lock().unwrap();
                for stage in stages.values() {
                    if stage.open()
                        && stage.current_request().is_some()
                        && !attempted.contains(&(stage.group(), stage.offer()))
                    {
                        pending.push(stage.clone());
                    }
                }
            }
            if !pending.is_empty() {
                for stage in pending {
                    attempted.insert((stage.group(), stage.offer()));
                    let _ = self.poll_invitation(&stage).await;
                }
                continue;
            }
            if closed_done {
                break;
            }
            // Only when no open stage has something to send now.
            let open_wants = {
                let stages = self.invitations.stages.lock().unwrap();
                stages
                    .values()
                    .any(|stage| stage.open() && stage.current_request().is_some())
            };
            if open_wants {
                break;
            }
            let closed = {
                let closed = self.invitations.closed.lock().unwrap();
                closed
                    .values()
                    .filter(|stage| {
                        !stage.outbound
                            && stage.decision.is_some()
                            && matches!(stage.phase, Phase::Declined | Phase::NeedsAdmin)
                            && stage.current_request().is_some()
                            && stage.reference.expires_ms > now
                            && self.invitations.decline_tries(stage.group(), stage.offer())
                                < DECLINE_RETRY_LIMIT
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            };
            if closed.is_empty() {
                break;
            }
            // One closed decision per pass, in turn.
            let stage = {
                let mut cursor = self.invitations.closed_cursor.lock().unwrap();
                let chosen = closed
                    .iter()
                    .find(|stage| cursor.is_none_or(|last| (stage.group(), stage.offer()) > last))
                    .or_else(|| closed.first())
                    .cloned();
                if let Some(chosen) = &chosen {
                    *cursor = Some((chosen.group(), chosen.offer()));
                }
                chosen
            };
            let Some(stage) = stage else { break };
            closed_done = true;
            // Give the closed turn up at once when an open stage changes. Dropping the exchange
            // future releases `polls` and clears this exchange's `pending_reply`.
            let _ = tokio::select! {
                biased;
                result = self.poll_invitation(&stage) => result,
                _ = open_changes.changed() => Ok(()),
            };
            // Loop back to handle any new open stage before the pass ends; `closed_done` keeps
            // this to one closed decision per pass.
            continue;
        }
        // Tracks of stages that closed are no longer useful; do this with no lock held.
        self.invitations.trim_tracks();
        true
    }
}

mod internet;
#[cfg(test)]
mod several_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::tests::invitation_test_support::*;
    use crate::protected::{LinkContext, OutboundHandle, Queued};
    use pathweft_core::link::LinkBinding;

    async fn owner(node: &Node, request: Request) -> Value {
        let response = node.request(request).await;
        assert!(response.ok, "{:?}", response.error);
        response.result.unwrap()
    }

    async fn create(node: &Node) -> NodeId {
        let result = owner(
            node,
            Request::GroupCreate {
                name: "Invited group".into(),
                channel: "test.groups".parse().unwrap(),
            },
        )
        .await;
        serde_json::from_value(result["group"].clone()).unwrap()
    }

    /// Does the staged proof, or its file, hold the signed add the admin keeps back?
    fn holds_signed_add(stage: &Stage, owner: PublicKey, signed_add: &str) -> bool {
        let add = stage.add(owner).unwrap();
        stage.signed_add.is_some()
            || stage
                .proof
                .iter()
                .any(|wire| Event::decode(&hex::decode(wire).unwrap()).unwrap().id() == add)
            || serde_json::to_string(stage).unwrap().contains(signed_add)
    }

    fn advance_pacing(peer: &Peer, elapsed: Duration) {
        peer.node()
            .state
            .invitations
            .advance_pacing_for_test(elapsed);
    }

    async fn stage(admin: &Peer, recipient: &Peer, contact: bool) -> (NodeId, Uuid, String) {
        let group = create(admin.node()).await;
        let card = (!contact).then(|| {
            pathweft_core::ContactCard::new(recipient.key, None)
                .unwrap()
                .to_string()
        });
        let result = owner(
            admin.node(),
            Request::GroupInvite {
                group,
                card,
                contact: contact.then_some(recipient.id),
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        (
            group,
            serde_json::from_value(result["offer"].clone()).unwrap(),
            result["reference"].as_str().unwrap().to_owned(),
        )
    }

    enum Departure {
        Removed,
        Left,
        LeftAndForgotten,
        RemovedAndForgotten,
    }

    async fn offer_again(admin: &Peer, recipient: &Peer, group: NodeId, manual: bool) -> Stage {
        let state = &recipient.node().state;
        advance_pacing(admin, SPACING);
        advance_pacing(recipient, SPACING);
        let result = owner(
            admin.node(),
            Request::GroupInvite {
                group,
                contact: (!manual).then_some(recipient.id),
                card: manual.then(|| {
                    pathweft_core::ContactCard::new(recipient.key, None)
                        .unwrap()
                        .to_string()
                }),
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        let offer = serde_json::from_value(result["offer"].clone()).unwrap();
        if manual {
            assert!(state.invitations.matching(group, offer).is_none());
            owner(
                recipient.node(),
                Request::GroupInviteImport {
                    reference: result["reference"].as_str().unwrap().to_owned(),
                    via: None,
                },
            )
            .await;
        }
        if !manual {
            assert_eq!(
                admin.node().state.invitations.get(group).unwrap().phase,
                Phase::Delivered
            );
        }
        let incoming = state.invitations.matching(group, offer).unwrap();
        if incoming.phase == Phase::Collecting {
            advance_pacing(admin, SPACING);
            advance_pacing(recipient, SPACING);
            state.poll_invitation(&incoming).await.unwrap();
        }
        state.invitations.matching(group, offer).unwrap()
    }

    async fn invite_and_join(admin: &Peer, recipient: &Peer, group: NodeId) {
        let incoming = offer_again(admin, recipient, group, false).await;
        assert_eq!(incoming.phase, Phase::Ready);
        accept_offer(admin, recipient, group, incoming.offer()).await;
    }

    async fn accept_offer(admin: &Peer, recipient: &Peer, group: NodeId, offer: Uuid) {
        let state = &recipient.node().state;
        advance_pacing(admin, SPACING);
        advance_pacing(recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteAccept {
                group,
                offer,
                add_event_id: None,
            },
        )
        .await;
        assert_eq!(
            state.invitations.matching(group, offer).unwrap().phase,
            Phase::Joined
        );
        for peer in [admin, recipient] {
            assert!(
                peer.node()
                    .state
                    .groups
                    .group_members(group)
                    .unwrap()
                    .contains(&recipient.id)
            );
        }
    }

    async fn departed(departure: Departure) -> (Peer, Peer, NodeId) {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let group = create(admin.node()).await;
        invite_and_join(&admin, &recipient, group).await;
        if matches!(departure, Departure::Removed | Departure::Left) {
            assert_eq!(post(&recipient, group, "before").await, 1);
        }
        let (author, other) = match departure {
            Departure::Removed | Departure::RemovedAndForgotten => {
                owner(
                    admin.node(),
                    Request::GroupRemove {
                        group,
                        member: recipient.id,
                    },
                )
                .await;
                (&admin, &recipient)
            }
            _ => {
                owner(recipient.node(), Request::GroupLeave { group }).await;
                (&recipient, &admin)
            }
        };
        // Apply the departure on both sides before the second invitation.
        let log = owner(author.node(), Request::GroupExport { group, start: 2 }).await;
        owner(
            other.node(),
            Request::GroupIngest {
                group,
                contact: author.id,
                events: serde_json::from_value(log["events"].clone()).unwrap(),
            },
        )
        .await;
        assert!(
            !other
                .node()
                .state
                .groups
                .group_members(group)
                .unwrap()
                .contains(&recipient.id)
        );
        if matches!(
            departure,
            Departure::LeftAndForgotten | Departure::RemovedAndForgotten
        ) {
            owner(recipient.node(), Request::GroupForget { group }).await;
            assert!(!recipient.node().state.groups.knows_group(group));
        }
        (admin, recipient, group)
    }

    async fn post(peer: &Peer, group: NodeId, text: &str) -> u64 {
        owner(
            peer.node(),
            Request::GroupMessageSend {
                group,
                text: text.into(),
                lifetime_ms: None,
                hops: None,
            },
        )
        .await["seq"]
            .as_u64()
            .unwrap()
    }

    /// The saved group state without the rate-limit history, which is transport bookkeeping
    /// (batch times) and changes with delivery timing; the log, waiting and owed entries are kept.
    fn group_bytes(peer: &Peer, group: NodeId) -> Vec<u8> {
        let raw = fs::read(
            storage::state_path(&peer.node().state.control_socket, ".groups")
                .unwrap()
                .join(format!("{group}.json")),
        )
        .unwrap();
        let mut value: Value = serde_json::from_slice(&raw).unwrap();
        if let Some(object) = value.as_object_mut() {
            object.remove("rates");
        }
        serde_json::to_vec(&value).unwrap()
    }

    async fn reinvite(departure: Departure) {
        let former = match departure {
            Departure::Removed => Some("removed"),
            Departure::Left => Some("left"),
            _ => None,
        };
        let (mut admin, mut recipient, group) = departed(departure).await;
        let incoming = offer_again(&admin, &recipient, group, false).await;
        assert_eq!(incoming.phase, Phase::Ready);
        assert_eq!(
            incoming.preview.as_ref().unwrap()["former"].as_str(),
            former
        );
        accept_offer(&admin, &recipient, group, incoming.offer()).await;
        if former.is_some() {
            // Model the empty number reply from a member (D-50). The retained
            // message store alone must still advance the next sequence.
            let groups = &recipient.node().state.groups;
            if let Some(check) = groups.unchecked_rejoin(group, recipient.id)
                && let Err(error) = groups
                    .complete_number_check(group, recipient.id, check, 0)
                    .await
            {
                // The node's own number-check worker may have finished this check
                // between the read and the locked commit. Accept only that outcome;
                // the next send below still proves the sequence advanced above the
                // retained history.
                if groups.unchecked_rejoin(group, recipient.id).is_some() {
                    panic!("complete_number_check failed: {error}");
                }
            }
            assert_eq!(post(&recipient, group, "after").await, 2);
            let rows = owner(recipient.node(), Request::GroupMessages { group, start: 0 }).await;
            assert!(
                rows["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["text"] == "before" && row["seq"] == 1)
            );
        }
        stop(&mut admin).await;
        stop(&mut recipient).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_after_removal() {
        reinvite(Departure::Removed).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_after_leaving() {
        reinvite(Departure::Left).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_after_removal_and_forgetting() {
        reinvite(Departure::RemovedAndForgotten).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_after_leaving_and_forgetting() {
        reinvite(Departure::LeftAndForgotten).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_reports_only_changes_after_the_first_join() {
        let (a, r, g) = departed(Departure::Left).await;
        for name in ["member_added", "role_changed", "key_change_approved"] {
            assert!(events_named(&r, name).is_empty(), "{name}");
        }
        invite_and_join(&a, &r, g).await;
        assert_eq!(events_named(&r, "member_added").len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_replay_of_the_first_offer_is_refused() {
        let (a, r, g) = departed(Departure::Removed).await;
        let state = &r.node().state;
        let original = state
            .invitations
            .closed
            .lock()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .clone();
        let signed = original.signed_offer.unwrap();
        let body = signed.verify(a.key, r.key, None).unwrap();
        assert!(
            state
                .process_invitation(a.key, signed, &body, internet::Lane::Nearby)
                .await
                .is_err()
        );

        // A fresh live reference with the same signed proposal bypasses the
        // closed offer ID, but its old add has already been removed.
        let sender = &a.node().state;
        let mut stale = sender
            .invitations
            .closed
            .lock()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .clone();
        stale.reference.offer = Uuid::new_v4();
        stale.phase = Phase::Outbound;
        let export = owner(a.node(), Request::GroupExport { group: g, start: 0 }).await;
        stale.proof = vec![export["events"][0].as_str().unwrap().to_owned()];
        stale.signed_add = Some(export["events"][1].as_str().unwrap().to_owned());
        stale.signed_offer = Some(sender.sign_invite(&stale, Kind::Offer, &body).unwrap());
        sender
            .reserve_stage(stale.clone(), sender.invite_now().unwrap())
            .unwrap();
        advance_pacing(&a, SPACING);
        advance_pacing(&r, SPACING);
        let before = group_bytes(&r, g);
        owner(
            r.node(),
            Request::GroupInviteImport {
                reference: stale.reference.encode(),
                via: None,
            },
        )
        .await;
        let closed = state.invitations.matching(g, stale.offer()).unwrap();
        assert_eq!(closed.phase, Phase::Declined);
        assert_eq!(
            closed.preview.unwrap()["reason"],
            "retained_history_conflicts"
        );
        assert_eq!(before, group_bytes(&r, g));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_conflicting_retained_history_is_refused() {
        use pathweft_core::group::EventBody;
        let (a, r, g) = departed(Departure::Removed).await;
        let other = Identity::generate().unwrap();
        let exported = owner(r.node(), Request::GroupExport { group: g, start: 2 }).await;
        let removal =
            Event::decode(&hex::decode(exported["events"][0].as_str().unwrap()).unwrap()).unwrap();
        let admin = &a.node().state.identity;
        let add = Event::sign(
            admin,
            *g.as_bytes(),
            &[removal.id()],
            EventBody::Add {
                identity: other.public_key(),
                replaces: None,
                label: String::new(),
            },
        )
        .unwrap();
        let promote = Event::sign(
            admin,
            *g.as_bytes(),
            &[add.id()],
            EventBody::Promote(other.id()),
        )
        .unwrap();
        let demote = Event::sign(
            &other,
            *g.as_bytes(),
            &[promote.id()],
            EventBody::Demote(a.id),
        )
        .unwrap();
        owner(
            r.node(),
            Request::GroupIngest {
                group: g,
                contact: a.id,
                events: [add, promote, demote]
                    .iter()
                    .map(|e| hex::encode(e.wire()))
                    .collect(),
            },
        )
        .await;
        let before = group_bytes(&r, g);
        let closed = offer_again(&a, &r, g, false).await;
        assert_eq!(closed.phase, Phase::Declined);
        assert_eq!(
            closed.preview.unwrap()["reason"],
            "retained_history_conflicts"
        );
        assert_eq!(before, group_bytes(&r, g));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_decline_leaves_the_retained_log_alone() {
        let (a, r, g) = departed(Departure::Left).await;
        let before = group_bytes(&r, g);
        let offer = offer_again(&a, &r, g, false).await;
        owner(
            r.node(),
            Request::GroupInviteDecline {
                group: g,
                offer: offer.offer(),
            },
        )
        .await;
        assert_eq!(before, group_bytes(&r, g));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_forget_is_refused_while_the_offer_is_open() {
        let (a, r, g) = departed(Departure::Removed).await;
        let offer = offer_again(&a, &r, g, false).await;
        let response = r.node().request(Request::GroupForget { group: g }).await;
        assert!(response.error.unwrap().contains("Accept or decline"));
        owner(r.node(), Request::ContactBlock { contact: a.id }).await;
        assert!(r.node().state.is_closed(g, offer.offer()));
        owner(r.node(), Request::GroupForget { group: g }).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_at_sixteen_groups() {
        let (a, r, g) = departed(Departure::Removed).await;
        let mut groups = Vec::new();
        for _ in 1..16 {
            groups.push(create(r.node()).await);
        }
        let incoming = offer_again(&a, &r, g, false).await;
        assert_eq!(incoming.phase, Phase::Ready);
        let store = &r.node().state.groups.admission;
        for group in &groups[..7] {
            store
                .reserve_invitation(*group, Uuid::new_v4(), true, 0)
                .unwrap();
        }
        assert!(
            store
                .reserve_invitation(groups[7], Uuid::new_v4(), true, 0)
                .unwrap_err()
                .to_string()
                .contains("pending invitation limit")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_by_import_of_a_retained_group() {
        let (mut a, r, g) = departed(Departure::Left).await;
        stop(&mut a).await;
        start(&mut a, &[], false).await;
        let incoming = offer_again(&a, &r, g, true).await;
        assert_eq!(incoming.phase, Phase::Ready);
        accept_offer(&a, &r, g, incoming.offer()).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_restart_between_acceptance_and_confirmation() {
        let (a, mut r, g) = departed(Departure::Left).await;
        let incoming = offer_again(&a, &r, g, false).await;
        // The just-fetched page still holds the contact pacing slot.
        owner(
            r.node(),
            Request::GroupInviteAccept {
                group: g,
                offer: incoming.offer(),
                add_event_id: None,
            },
        )
        .await;
        assert_eq!(
            r.node().state.invitations.get(g).unwrap().phase,
            Phase::Accepted
        );
        stop(&mut r).await;
        start(&mut r, &[&a], false).await;
        accept_offer(&a, &r, g, incoming.offer()).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_published_add_arrives_first_through_d81() {
        published_before_confirmation(false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_removal_racing_confirmation_is_stale() {
        published_before_confirmation(true).await;
    }

    async fn published_before_confirmation(removed_again: bool) {
        let (a, r, g) = departed(Departure::Removed).await;
        let incoming = offer_again(&a, &r, g, false).await;
        let state = &r.node().state;
        owner(
            r.node(),
            Request::GroupInviteAccept {
                group: g,
                offer: incoming.offer(),
                add_event_id: None,
            },
        )
        .await;
        let saved = state.invitations.get(g).unwrap();
        advance_pacing(&a, SPACING);
        let reply = state
            .exchange_invite(&saved, a.addr, saved.decision.clone().unwrap())
            .await
            .unwrap();
        assert_eq!(reply[0].packet_kind, Kind::Published);
        let exported = owner(a.node(), Request::GroupExport { group: g, start: 3 }).await;
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        let events = exported["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|wire| URL_SAFE_NO_PAD.encode(hex::decode(wire.as_str().unwrap()).unwrap()))
            .collect();
        state
            .group_request(
                Some(g),
                Operation::NetworkEvents {
                    sender: a.id,
                    events,
                },
            )
            .await
            .unwrap();
        assert!(state.groups.group_members(g).unwrap().contains(&r.id));
        if removed_again {
            // R sees a signed removal after publication, before the original
            // confirmation. The inviter still answers with the accepted add.
            let removal = Event::sign(
                &a.node().state.identity,
                *g.as_bytes(),
                &[saved.add(r.key).unwrap()],
                pathweft_core::group::EventBody::Remove(r.id),
            )
            .unwrap();
            owner(
                r.node(),
                Request::GroupIngest {
                    group: g,
                    contact: a.id,
                    events: vec![hex::encode(removal.wire())],
                },
            )
            .await;
        }
        let before = group_bytes(&r, g);
        if removed_again {
            advance_pacing(&a, SPACING);
            advance_pacing(&r, SPACING);
            state.poll_invitation(&saved).await.unwrap();
            assert_eq!(
                state
                    .invitations
                    .matching(g, incoming.offer())
                    .unwrap()
                    .phase,
                Phase::Stale
            );
            assert!(!state.groups.group_members(g).unwrap().contains(&r.id));
        } else {
            accept_offer(&a, &r, g, incoming.offer()).await;
        }
        assert_eq!(before, group_bytes(&r, g));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reinvite_of_a_member_who_missed_its_removal() {
        let mut a = Peer::new("admin");
        let mut r = Peer::new("recipient");
        start(&mut a, &[&r], false).await;
        start(&mut r, &[&a], false).await;
        let g = create(a.node()).await;
        invite_and_join(&a, &r, g).await;
        stop(&mut r).await;
        owner(
            a.node(),
            Request::GroupRemove {
                group: g,
                member: r.id,
            },
        )
        .await;
        start(&mut r, &[&a], false).await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        let before = loop {
            let events =
                owner(r.node(), Request::GroupExport { group: g, start: 0 }).await["events"]
                    .clone();
            if events.as_array().unwrap().len() >= 3 || tokio::time::Instant::now() >= deadline {
                break events;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        assert_eq!(
            before.as_array().unwrap().len(),
            3,
            "the missed removal arrived"
        );
        let incoming = offer_again(&a, &r, g, false).await;
        let after =
            owner(r.node(), Request::GroupExport { group: g, start: 0 }).await["events"].clone();
        assert_eq!(before, after, "an offer alone changes no group events");
        accept_offer(&a, &r, g, incoming.offer()).await;
        let exported = owner(r.node(), Request::GroupExport { group: g, start: 0 }).await;
        assert_eq!(exported["events"].as_array().unwrap().len(), 4);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_stranger_wrong_recipient_pending_restart_and_exact_acceptance() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        let mut wrong = Peer::new("wrong");
        start(&mut admin, &[], false).await;
        start(&mut recipient, &[], false).await;
        start(&mut wrong, &[], false).await;
        let (group, offer, reference) = stage(&admin, &recipient, false).await;
        owner(
            wrong.node(),
            Request::GroupInviteImport {
                reference: reference.clone(),
                via: None,
            },
        )
        .await;
        assert_eq!(
            wrong.node().state.invitations.get(group).unwrap().phase,
            Phase::Collecting
        );
        assert!(
            !wrong
                .node()
                .request(Request::GroupInviteAccept {
                    group,
                    offer,
                    add_event_id: None
                })
                .await
                .ok
        );

        owner(
            recipient.node(),
            Request::GroupInviteImport {
                reference,
                via: None,
            },
        )
        .await;
        let pending = recipient.node().state.invitations.get(group).unwrap();
        assert_eq!(pending.phase, Phase::Ready);
        assert_eq!(pending.preview.unwrap()["name"], "Invited group");
        assert!(!recipient.node().state.groups.knows_group(group));
        assert!(
            !recipient
                .node()
                .request(Request::GroupExport { group, start: 0 })
                .await
                .ok
        );
        assert!(
            recipient
                .node()
                .state
                .scoped_authorized(group, admin.id)
                .is_err()
        );
        assert!(
            !recipient
                .node()
                .request(Request::GroupInviteAccept {
                    group,
                    offer: Uuid::new_v4(),
                    add_event_id: None,
                })
                .await
                .ok
        );

        // Persist and restore consent with the inviter unavailable.
        stop(&mut admin).await;
        owner(
            recipient.node(),
            Request::GroupInviteAccept {
                group,
                offer,
                add_event_id: None,
            },
        )
        .await;
        let decision = recipient
            .node()
            .state
            .invitations
            .get(group)
            .unwrap()
            .decision
            .unwrap();
        stop(&mut recipient).await;
        start(&mut admin, &[], false).await;
        let outgoing = admin.node().state.invitations.get(group).unwrap();
        admin
            .node()
            .state
            .group_operation_raw(
                Some(group),
                Operation::InvitePublish {
                    recipient: recipient.key,
                    wire: outgoing.signed_add.clone().unwrap(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            admin.node().state.invitations.get(group).unwrap().phase,
            Phase::Outbound
        );
        stop(&mut admin).await;
        start(&mut admin, &[], false).await;
        start(&mut recipient, &[], false).await;
        let saved = recipient.node().state.invitations.get(group).unwrap();
        assert_eq!(saved.decision.as_ref(), Some(&decision));
        recipient
            .node()
            .state
            .poll_invitation(&saved)
            .await
            .unwrap();
        assert!(recipient.node().state.groups.knows_group(group));
        assert_eq!(
            recipient
                .node()
                .state
                .invitations
                .matching(group, offer)
                .unwrap()
                .phase,
            Phase::Joined
        );
        assert!(
            !recipient
                .node()
                .request(Request::GroupInviteImport {
                    reference: saved.reference.encode(),
                    via: None,
                })
                .await
                .ok
        );
        // The published offer survives a restart in closed history, not in the pending slot.
        stop(&mut admin).await;
        start(&mut admin, &[], false).await;
        let sender = admin
            .node()
            .state
            .invitations
            .matching(group, offer)
            .unwrap();
        assert!(admin.node().state.invitations.get(group).is_none());
        assert!(sender.signed_add.is_none() && sender.proof.is_empty());
        let another = owner(
            admin.node(),
            Request::GroupInvite {
                group,
                card: Some(
                    pathweft_core::ContactCard::new(wrong.key, None)
                        .unwrap()
                        .to_string(),
                ),
                contact: None,
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        advance_pacing(&admin, SPACING);
        let duplicate = recipient
            .node()
            .state
            .exchange_invite(&saved, admin.addr, decision.clone())
            .await
            .unwrap();
        assert_eq!(duplicate[0].packet_kind, Kind::Published);
        assert_eq!(sender.phase, Phase::Published);
        // Every packet kind is paced, not only page fetches: an Accept right away is refused
        // before the admin does any signature work, and passes again once the spacing is over.
        assert!(
            recipient
                .node()
                .state
                .exchange_invite(&saved, admin.addr, decision.clone())
                .await
                .is_err()
        );
        advance_pacing(&admin, SPACING);
        let again = recipient
            .node()
            .state
            .exchange_invite(&saved, admin.addr, decision.clone())
            .await
            .unwrap();
        assert_eq!(again[0].packet_kind, Kind::Published);
        assert_eq!(
            json!(admin.node().state.invitations.get(group).unwrap().offer()),
            another["offer"]
        );
        assert_eq!(
            owner(admin.node(), Request::GroupExport { group, start: 0 }).await["events"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        owner(
            admin.node(),
            Request::GroupRemove {
                group,
                member: recipient.id,
            },
        )
        .await;
        advance_pacing(&admin, SPACING);
        let stale = recipient
            .node()
            .state
            .exchange_invite(&saved, admin.addr, decision)
            .await
            .unwrap();
        assert_eq!(stale[0].packet_kind, Kind::Stale);
        owner(recipient.node(), Request::GroupForget { group }).await;
        assert!(!recipient.node().state.groups.knows_group(group));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_contact_decline_and_public_relay_guards() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        let mut relay = Peer::new("relay");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        start(&mut relay, &[], true).await;
        let (group, offer, reference) = stage(&admin, &recipient, true).await;
        let received = recipient.node().state.invitations.get(group).unwrap();
        assert_eq!(received.phase, Phase::Collecting);
        recipient
            .node()
            .state
            .poll_invitation(&received)
            .await
            .unwrap();
        assert_eq!(
            recipient.node().state.invitations.get(group).unwrap().phase,
            Phase::Ready
        );
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteDecline { group, offer },
        )
        .await;
        for peer in [&admin, &recipient] {
            let stage = peer
                .node()
                .state
                .invitations
                .matching(group, offer)
                .unwrap();
            assert_eq!(stage.phase, Phase::Declined);
            assert!(stage.proof.is_empty());
        }
        assert!(
            !recipient
                .node()
                .request(Request::GroupInviteAccept {
                    group,
                    offer,
                    add_event_id: None
                })
                .await
                .ok
        );
        assert!(
            !recipient
                .node()
                .request(Request::GroupInviteImport {
                    reference: reference.clone(),
                    via: None
                })
                .await
                .ok
        );
        for request in [
            Request::GroupInvite {
                group,
                contact: Some(admin.id),
                card: None,
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
            Request::GroupInviteImport {
                reference,
                via: None,
            },
            Request::GroupInvitations,
            Request::GroupInviteAccept {
                group,
                offer,
                add_event_id: None,
            },
            Request::GroupInviteDecline { group, offer },
        ] {
            assert!(!relay.node().request(request).await.ok);
        }
        assert_eq!(relay.node().status()["group_invitations"]["inbound"], 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_legacy_contact_joins_and_leaves() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start_with_transport(&mut admin, &[&recipient], false, false).await;
        start_with_transport(&mut recipient, &[&admin], false, false).await;
        let group = create(admin.node()).await;
        for _ in 0..3 {
            let member = Identity::generate().unwrap();
            admin
                .node()
                .state
                .group_operation_raw(
                    Some(group),
                    Operation::Write(pathweft_core::group::EventBody::Add {
                        identity: member.public_key(),
                        replaces: None,
                        label: String::new(),
                    }),
                )
                .await
                .unwrap();
        }
        for invalid in [0, MAX_WAIT_MS + 1] {
            assert!(
                !admin
                    .node()
                    .request(Request::GroupInvite {
                        group,
                        contact: Some(recipient.id),
                        card: None,
                        label: String::new(),
                        via: None,
                        lifetime_ms: Some(invalid),
                    })
                    .await
                    .ok
            );
        }
        let result = owner(
            admin.node(),
            Request::GroupInvite {
                group,
                contact: Some(recipient.id),
                card: None,
                label: String::new(),
                via: None,
                lifetime_ms: Some(MAX_WAIT_MS - 1000),
            },
        )
        .await;
        let offer = serde_json::from_value(result["offer"].clone()).unwrap();
        assert_eq!(
            admin.node().state.invitations.get(group).unwrap().phase,
            Phase::Delivered
        );
        assert!(
            admin
                .node()
                .state
                .invitations
                .get(group)
                .unwrap()
                .reference
                .expires_ms
                < wall() + MAX_WAIT_MS
        );
        let started = Instant::now();
        while recipient.node().state.invitations.get(group).unwrap().phase != Phase::Ready
            && started.elapsed() < Duration::from_secs(3)
        {
            recipient.node().state.invitation_pass().await;
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            recipient.node().state.invitations.get(group).unwrap().phase,
            Phase::Ready
        );
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteAccept {
                group,
                offer,
                add_event_id: None,
            },
        )
        .await;
        assert_eq!(
            recipient
                .node()
                .state
                .invitations
                .matching(group, offer)
                .unwrap()
                .phase,
            Phase::Joined
        );
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteDecline { group, offer },
        )
        .await;
        assert_eq!(
            recipient
                .node()
                .state
                .invitations
                .matching(group, offer)
                .unwrap()
                .phase,
            Phase::Declined
        );
        assert_eq!(
            owner(admin.node(), Request::GroupExport { group, start: 0 }).await["events"]
                .as_array()
                .unwrap()
                .len(),
            6
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_nonfinal_page_cannot_admit_and_public_relay_refuses_pending_state() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        let one = Peer::new("one");
        let two = Peer::new("two");
        let three = Peer::new("three");
        start(&mut admin, &[&one, &two, &three], false).await;
        start(&mut recipient, &[], false).await;
        let group = create(admin.node()).await;
        for peer in [&one, &two, &three] {
            owner(
                admin.node(),
                Request::GroupAdd {
                    group,
                    contact: peer.id,
                    label: String::new(),
                },
            )
            .await;
        }
        let card = pathweft_core::ContactCard::new(recipient.key, None)
            .unwrap()
            .to_string();
        let invite = owner(
            admin.node(),
            Request::GroupInvite {
                group,
                card: Some(card),
                contact: None,
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        let offer = serde_json::from_value(invite["offer"].clone()).unwrap();
        owner(
            recipient.node(),
            Request::GroupInviteImport {
                reference: invite["reference"].as_str().unwrap().into(),
                via: None,
            },
        )
        .await;
        let incoming = recipient.node().state.invitations.get(group).unwrap();
        assert_eq!(incoming.phase, Phase::Collecting);
        assert_eq!(incoming.proof.len(), MAX_GROUP_EVENTS);
        assert_eq!(incoming.page, 1);
        assert!(
            !recipient
                .node()
                .request(Request::GroupInviteAccept {
                    group,
                    offer,
                    add_event_id: None
                })
                .await
                .ok
        );
        stop(&mut recipient).await;
        let message = start_as_public_relay_error(&recipient).await;
        assert!(message.contains("group"), "{message}");
        start(&mut recipient, &[], false).await;
        let still_pending = recipient.node().state.invitations.get(group).unwrap();
        assert_eq!(still_pending.page, 1);
        assert_eq!(still_pending.phase, Phase::Collecting);
        let state = &recipient.node().state;
        let floor = state.groups.admission.invitation_clock_floor();
        state.open_invitations_at(0).unwrap();
        let expired = state.invitations.matching(group, offer).unwrap();
        assert_eq!(expired.phase, Phase::Expired);
        assert!(expired.proof.is_empty());
        assert!(expired.signed_add.is_none());
        assert!(state.invitations.get(group).is_none());
        state.open_invitations_at(floor - 1).unwrap();
        assert_eq!(
            state.invitations.matching(group, offer).unwrap().phase,
            Phase::Expired
        );
        state
            .open_invitations_at(expired.reference.expires_ms)
            .unwrap();
        assert!(state.invitations.get(group).is_none());
        assert!(state.is_closed(group, offer));
        assert!(!state.groups.knows_group(group));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_restart_releases_reservations_without_a_stage() {
        let mut peer = Peer::new("owner");
        start(&mut peer, &[], false).await;
        let group = Identity::generate().unwrap().id();
        peer.node()
            .state
            .groups
            .admission
            .reserve_invitation(group, Uuid::new_v4(), false, 0)
            .unwrap();
        assert_eq!(
            peer.node().state.groups.admission.invitation_groups(),
            vec![group]
        );
        stop(&mut peer).await;
        start(&mut peer, &[], false).await;
        assert!(
            peer.node()
                .state
                .groups
                .admission
                .invitation_groups()
                .is_empty()
        );
        assert_eq!(peer.node().status()["group_invitations"]["inbound"], 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_admission_is_read_only_when_full_and_closes_across_restart() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let (group, offer, _) = stage(&admin, &recipient, true).await;
        let incoming = recipient.node().state.invitations.get(group).unwrap();
        assert!(incoming.unsolicited);

        let path = storage::state_path(&recipient.node().state.control_socket, ".groupstate.json")
            .unwrap();
        let before = fs::read(&path).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let now = recipient.node().state.invite_now().unwrap();
        for _ in 0..MAX_INVITATIONS {
            let mut another = incoming.clone();
            another.reference.group = Identity::generate().unwrap().id();
            another.reference.offer = Uuid::new_v4();
            assert!(
                recipient
                    .node()
                    .state
                    .reserve_stage(another, now + 1)
                    .is_err()
            );
        }
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);

        owner(
            recipient.node(),
            Request::GroupInviteDecline { group, offer },
        )
        .await;
        assert!(recipient.node().state.invitations.get(group).is_none());
        assert_eq!(recipient.node().status()["group_invitations"]["inbound"], 0);
        stop(&mut recipient).await;
        start(&mut recipient, &[&admin], false).await;

        let state = &recipient.node().state;
        let floor = state.groups.admission.invitation_clock_floor();
        state.open_invitations_at(floor - 1).unwrap();
        assert!(state.invite_now().is_ok());
        assert!(state.reserve_stage(incoming, floor).is_err());
        assert!(state.is_closed(group, offer));

        advance_pacing(&admin, SPACING);
        let (second_group, second_offer, _) = stage(&admin, &recipient, true).await;
        assert!(state.invitations.get(second_group).is_some());
        owner(
            recipient.node(),
            Request::ContactBlock { contact: admin.id },
        )
        .await;
        assert!(state.invitations.get(second_group).is_none());
        assert!(state.is_closed(second_group, second_offer));
        assert!(state.groups.admission.invitation_groups().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_contact_flood_holds_one_slot_and_replay_stays_refused() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let (group, offer, _) = stage(&admin, &recipient, true).await;
        let replay = recipient
            .node()
            .state
            .invitations
            .get(group)
            .unwrap()
            .signed_offer
            .unwrap();
        let body = replay.verify(admin.key, recipient.key, None).unwrap();
        // The recipient never holds the admin's signed add, in memory or in its file.
        let held_back = admin
            .node()
            .state
            .invitations
            .get(group)
            .unwrap()
            .signed_add
            .unwrap();
        let pending = recipient.node().state.invitations.get(group).unwrap();
        assert!(!holds_signed_add(&pending, recipient.key, &held_back));
        let pending_file =
            fs::read_to_string(recipient.node().state.stage_path(group).unwrap()).unwrap();
        assert!(!pending_file.contains(&held_back));
        // The admin has not sent the offer again after it was delivered.
        let delivered = admin.node().state.invitations.get(group).unwrap();
        assert_eq!(delivered.phase, Phase::Delivered);
        let sent = |peer: &Peer| -> usize {
            peer.node()
                .state
                .invitations
                .outbound_rate
                .lock()
                .unwrap()
                .values()
                .map(|rate| rate.times.len())
                .sum()
        };
        let before_pass = sent(&admin);
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        admin.node().state.invitation_pass().await;
        assert_eq!(sent(&admin), before_pass);
        // Let the recipient finish its own Fetch of the first offer before the flood snapshot;
        // the flood itself must write nothing.
        let settled = Instant::now();
        while phase_of(&recipient, group, offer) != Some(Phase::Ready) {
            assert!(
                settled.elapsed() < Duration::from_secs(3),
                "the recipient never finished its first Fetch"
            );
            sleep(Duration::from_millis(10)).await;
        }

        // A flood of offers from one contact is refused without any store write.
        let path = storage::state_path(&recipient.node().state.control_socket, ".groupstate.json")
            .unwrap();
        // The pass that made the first offer ready still saves its own clock a moment later.
        let mut before = fs::read(&path).unwrap();
        loop {
            sleep(Duration::from_millis(200)).await;
            let now = fs::read(&path).unwrap();
            if now == before {
                break;
            }
            assert!(settled.elapsed() < Duration::from_secs(6), "never quiet");
            before = now;
        }
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        for _ in 0..3 {
            advance_pacing(&admin, SPACING);
            advance_pacing(&recipient, SPACING);
            let (extra, _, _) = stage(&admin, &recipient, true).await;
            assert!(recipient.node().state.invitations.get(extra).is_none());
        }
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        assert_eq!(recipient.node().status()["group_invitations"]["inbound"], 1);

        // Declining frees the slot. A replay stays refused after a restart and a clock change.
        owner(
            recipient.node(),
            Request::GroupInviteDecline { group, offer },
        )
        .await;
        assert_eq!(recipient.node().status()["group_invitations"]["inbound"], 0);
        let declined = recipient
            .node()
            .state
            .invitations
            .matching(group, offer)
            .unwrap();
        assert!(!holds_signed_add(&declined, recipient.key, &held_back));
        let closed_file = recipient
            .node()
            .state
            .closed_stage_path(declined.marker())
            .unwrap();
        assert!(
            !fs::read_to_string(closed_file)
                .unwrap()
                .contains(&held_back)
        );
        stop(&mut recipient).await;
        start(&mut recipient, &[&admin], false).await;
        let state = &recipient.node().state;
        let floor = state.groups.admission.invitation_clock_floor();
        state.open_invitations_at(floor - 1).unwrap();
        assert!(state.invite_now().is_ok());
        let error = state
            .process_invitation(admin.key, replay, &body, internet::Lane::Nearby)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("closed"), "{error}");
        assert!(state.invitations.get(group).is_none());
        assert!(state.is_closed(group, offer));
        assert_eq!(recipient.node().status()["group_invitations"]["inbound"], 0);

        // A new offer from the same contact now fits in the freed slot.
        advance_pacing(&admin, SPACING);
        let (second, _, _) = stage(&admin, &recipient, true).await;
        assert!(recipient.node().state.invitations.get(second).is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn closed_records_stay_until_expiry_and_prune_after_it() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let state = &recipient.node().state;
        let now = state.invite_now().unwrap();
        let high = now + 3_600_000;
        for index in 0..12_u64 {
            assert!(
                state
                    .groups
                    .admission
                    .close_invitation(
                        ClosedInvitation {
                            group: Identity::generate().unwrap().id(),
                            offer: Uuid::new_v4(),
                            expires_ms: high + index,
                            peer: None,
                            decline_unsent: false,
                        },
                        now,
                    )
                    .unwrap()
                    .is_none(),
                "a closed record was dropped before its expiry"
            );
        }
        assert_eq!(state.groups.admission.closed_invitations().len(), 12);
        stop(&mut recipient).await;
        start(&mut recipient, &[&admin], false).await;
        let state = &recipient.node().state;
        assert_eq!(state.groups.admission.closed_invitations().len(), 12);
        // Expired closed records are pruned after their short grace; live ones stay as replay
        // protection.
        let now = high + crate::groups::CLOSED_RETENTION_MS + 3;
        state.prune_closed_stages(now).unwrap();
        let left = state.groups.admission.closed_invitations();
        assert_eq!(left.len(), 8);
        assert!(left.iter().all(|row| row.expires_ms > high + 3));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn closed_invitations_do_not_refuse_a_new_open_invitation() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let state = &recipient.node().state;
        let now = state.invite_now().unwrap();
        let high = now + 2 * 60 * 60 * 1000;
        for index in 0..MAX_INVITATIONS as u64 + 2 {
            state
                .groups
                .admission
                .close_invitation(
                    ClosedInvitation {
                        group: Identity::generate().unwrap().id(),
                        offer: Uuid::new_v4(),
                        expires_ms: high + index,
                        peer: None,
                        decline_unsent: false,
                    },
                    now,
                )
                .unwrap();
        }
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        let (group, offer, _) = stage_short(&admin, &recipient, Some(60_000)).await;
        // A new offer with a shorter lifetime than the old closed entries must still be
        // admitted, collected and kept open; closed history never blocks an open invitation.
        assert!(
            state.invitations.get(group).is_some(),
            "new invitation was refused by closed history: refused {}",
            state.invitations.refused.load(Ordering::Relaxed)
        );
        let incoming = state.invitations.get(group).unwrap();
        assert_eq!(incoming.phase, Phase::Collecting);
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        state.poll_invitation(&incoming).await.unwrap();
        assert_eq!(
            state.invitations.matching(group, offer).unwrap().phase,
            Phase::Ready
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn closing_a_short_lived_invitation_keeps_its_closed_record() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let state = &recipient.node().state;
        let now = state.invite_now().unwrap();
        let high = now + 2 * 60 * 60 * 1000;
        for index in 0..MAX_INVITATIONS as u64 {
            state
                .groups
                .admission
                .close_invitation(
                    ClosedInvitation {
                        group: Identity::generate().unwrap().id(),
                        offer: Uuid::new_v4(),
                        expires_ms: high + index,
                        peer: None,
                        decline_unsent: false,
                    },
                    now,
                )
                .unwrap();
        }
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        let (group, offer, _) = stage_short(&admin, &recipient, Some(60_000)).await;
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteDecline { group, offer },
        )
        .await;
        assert!(
            state.is_closed(group, offer),
            "the newly closed invitation evicted itself from closed history"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn closed_history_still_refuses_a_replayed_offer_after_many_closes() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let (group, offer, _) = stage(&admin, &recipient, true).await;
        let state = &recipient.node().state;
        let replay = state.invitations.get(group).unwrap().signed_offer.unwrap();
        let body = replay.verify(admin.key, recipient.key, None).unwrap();
        let old_expiry = state.invitations.get(group).unwrap().reference.expires_ms;
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteDecline { group, offer },
        )
        .await;
        let now = state.invite_now().unwrap();
        for index in 0..MAX_INVITATIONS as u64 * 2 {
            state
                .groups
                .admission
                .close_invitation(
                    ClosedInvitation {
                        group: Identity::generate().unwrap().id(),
                        offer: Uuid::new_v4(),
                        expires_ms: old_expiry + 1000 + index,
                        peer: None,
                        decline_unsent: false,
                    },
                    now,
                )
                .unwrap();
        }
        assert!(state.is_closed(group, offer));
        let error = state
            .process_invitation(admin.key, replay, &body, internet::Lane::Nearby)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("closed"),
            "replayed offer was not refused as closed: {error}"
        );
        assert_eq!(state.invitations.refused.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn closed_history_still_answers_a_repeated_accept_after_many_closes() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let group = create(admin.node()).await;
        let incoming = offer_again(&admin, &recipient, group, false).await;
        let offer = incoming.offer();
        assert_eq!(incoming.phase, Phase::Ready);
        accept_offer(&admin, &recipient, group, offer).await;
        let state = &recipient.node().state;
        let closed = state.invitations.matching(group, offer).unwrap();
        let body = closed.decision_body(recipient.key).unwrap();
        let decision = state.sign_invite(&closed, Kind::Accept, &body).unwrap();
        let admin_state = &admin.node().state;
        let old_expiry = admin_state
            .invitations
            .matching(group, offer)
            .unwrap()
            .reference
            .expires_ms;
        let now = admin_state.invite_now().unwrap();
        for index in 0..MAX_INVITATIONS as u64 * 2 {
            admin_state
                .groups
                .admission
                .close_invitation(
                    ClosedInvitation {
                        group: Identity::generate().unwrap().id(),
                        offer: Uuid::new_v4(),
                        expires_ms: old_expiry + 1000 + index,
                        peer: None,
                        decline_unsent: false,
                    },
                    now,
                )
                .unwrap();
        }
        if !admin_state.is_closed(group, offer) {
            // What close_stage does when the store evicts a closed record.
            admin_state
                .invitations
                .closed
                .lock()
                .unwrap()
                .remove(&(group, offer));
        }
        assert!(admin_state.is_closed(group, offer));
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        let answer = state
            .exchange_invite(&closed, admin.addr, decision)
            .await
            .unwrap();
        assert_eq!(answer[0].packet_kind, Kind::Published);
    }

    async fn stage_short(
        admin: &Peer,
        recipient: &Peer,
        lifetime_ms: Option<u64>,
    ) -> (NodeId, Uuid, String) {
        let group = create(admin.node()).await;
        let result = owner(
            admin.node(),
            Request::GroupInvite {
                group,
                card: None,
                contact: Some(recipient.id),
                label: String::new(),
                via: None,
                lifetime_ms,
            },
        )
        .await;
        (
            group,
            serde_json::from_value(result["offer"].clone()).unwrap(),
            result["reference"].as_str().unwrap().to_owned(),
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn short_unsolicited_offers_are_admitted_after_many_closed_ones() {
        let mut admin = Peer::new("admin");
        let mut other = Peer::new("other");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut other, &[&recipient], false).await;
        start(&mut recipient, &[&admin, &other], false).await;
        let state = &recipient.node().state;
        let now = state.invite_now().unwrap();
        let high = now + 2 * 24 * 60 * 60 * 1000;
        for index in 0..=MAX_INVITATIONS as u64 {
            state
                .groups
                .admission
                .close_invitation(
                    ClosedInvitation {
                        group: Identity::generate().unwrap().id(),
                        offer: Uuid::new_v4(),
                        expires_ms: high + index,
                        peer: None,
                        decline_unsent: false,
                    },
                    now,
                )
                .unwrap();
        }
        let mut groups = Vec::new();
        for sender in [&admin, &other] {
            let group = create(sender.node()).await;
            owner(
                sender.node(),
                Request::GroupInvite {
                    group,
                    card: None,
                    contact: Some(recipient.id),
                    label: String::new(),
                    via: None,
                    lifetime_ms: Some(1_800_000),
                },
            )
            .await;
            assert!(state.invitations.get(group).is_some());
            groups.push(group);
        }
        let counts = recipient.node().status()["group_invitations"].clone();
        assert_eq!(
            counts,
            json!({"inbound":2,"outbound":0,"closed":0,"unreadable":0,
                "refused":0,"limit":MAX_INVITATIONS,"group_limit":MAX_GROUP_INVITATIONS,
                "member_limit":MAX_MEMBERS})
        );
        for sender in [&admin, &other] {
            assert!(!counts.to_string().contains(&sender.id.to_string()));
            assert!(
                !counts
                    .to_string()
                    .contains(&hex::encode(sender.key.to_bytes()))
            );
        }
        assert_eq!(
            recipient.node().status()["group_network"]["invitations"],
            counts
        );
        let rows = owner(recipient.node(), Request::GroupInvitations).await;
        assert_eq!(rows["invitations"].as_array().unwrap().len(), 2);
        assert_eq!(rows["refused"], 0);
        assert_eq!(recipient.node().status()["rejected"], 0);
        assert!(events_named(&recipient, "rejected").is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_rows_carry_the_exact_add_event_id() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let (group, offer, _) = stage(&admin, &recipient, true).await;
        let outgoing = admin.node().state.invitations.get(group).unwrap();
        let expected = hex::encode(outgoing.add(admin.key).unwrap());
        let signed_add =
            Event::decode(&hex::decode(outgoing.signed_add.as_ref().unwrap()).unwrap()).unwrap();
        assert_eq!(hex::encode(signed_add.id()), expected);
        for (peer, key) in [(&admin, admin.key), (&recipient, recipient.key)] {
            let rows = owner(peer.node(), Request::GroupInvitations).await;
            let row = rows["invitations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["offer"] == json!(offer.to_string()))
                .unwrap();
            assert_eq!(row["group"], json!(group));
            assert_eq!(row["add_event_id"], json!(expected));
            assert_eq!(rows["refused"], 0);
            let local = peer.node().state.invitations.get(group).unwrap();
            assert_eq!(hex::encode(local.add(key).unwrap()), expected);
        }
        stop(&mut admin).await;
        stop(&mut recipient).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn accept_refuses_when_the_add_event_changed_since_review() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[], false).await;
        start(&mut recipient, &[], false).await;
        let (group, offer, reference) = stage(&admin, &recipient, false).await;
        owner(
            recipient.node(),
            Request::GroupInviteImport {
                reference,
                via: None,
            },
        )
        .await;
        let reviewed = recipient.node().state.invitations.get(group).unwrap();
        assert_eq!(reviewed.phase, Phase::Ready);
        let shown = hex::encode(reviewed.add(recipient.key).unwrap());
        let rows = owner(recipient.node(), Request::GroupInvitations).await;
        let row = rows["invitations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["offer"] == json!(offer.to_string()))
            .unwrap();
        assert_eq!(row["add_event_id"], json!(shown));

        // A later valid offer reuses the same group and offer IDs with another add event.
        let later = admin
            .node()
            .state
            .group_operation_raw(
                Some(group),
                Operation::InviteStage {
                    recipient: recipient.key,
                    label: "later".into(),
                },
            )
            .await
            .unwrap();
        let add: EventId = hex::decode(later["add"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let proposal = hex::decode(later["proposal"].as_str().unwrap()).unwrap();
        let current = reviewed.signed_offer.clone().unwrap();
        let body = current.verify(admin.key, recipient.key, None).unwrap();
        let mut new_body = body[..8].to_vec();
        new_body.extend_from_slice(&add);
        new_body.extend_from_slice(&proposal);
        let replacement = Invitation::sign(
            &admin.node().state.identity,
            recipient.key,
            group,
            offer,
            Kind::Offer,
            &new_body,
            None,
        )
        .unwrap();
        let mut later_stage = reviewed.clone();
        later_stage.signed_offer = Some(replacement);
        assert_ne!(hex::encode(later_stage.add(recipient.key).unwrap()), shown);
        recipient.node().state.save_stage(later_stage).unwrap();

        // The dialog still shows the old add ID and must not sign consent for the new one.
        let refused = recipient
            .node()
            .request(Request::GroupInviteAccept {
                group,
                offer,
                add_event_id: Some(shown),
            })
            .await;
        assert!(!refused.ok);
        let error = refused.error.unwrap_or_default();
        assert!(
            error.contains("changed") && error.contains("review"),
            "{error}"
        );
        let unchanged = recipient.node().state.invitations.get(group).unwrap();
        assert_eq!(unchanged.phase, Phase::Ready);
        assert!(unchanged.decision.is_none());
        let saved: Stage = serde_json::from_str(
            &fs::read_to_string(recipient.node().state.stage_path(group).unwrap()).unwrap(),
        )
        .unwrap();
        assert!(saved.decision.is_none());
        stop(&mut admin).await;
        stop(&mut recipient).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_unreadable_stage_is_kept_and_reported() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let (group, _, _) = stage(&admin, &recipient, true).await;
        let path = recipient.node().state.stage_path(group).unwrap();
        stop(&mut recipient).await;
        fs::write(&path, b"invalid stage").unwrap();
        start(&mut recipient, &[&admin], false).await;
        assert_eq!(
            recipient.node().status()["group_invitations"]["unreadable"],
            1
        );
        assert_eq!(fs::read(path).unwrap(), b"invalid stage");
        assert!(recipient.node().state.invitations.get(group).is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_confirmation_requires_the_consented_signed_add() {
        use pathweft_core::group::EventBody;
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let (group, _, _) = stage(&admin, &recipient, true).await;

        let sender = admin.node().state.invitations.get(group).unwrap();
        let receiver = recipient.node().state.invitations.get(group).unwrap();
        assert!(receiver.signed_add.is_none());
        let owner = recipient.key;
        let staged = Event::decode(&hex::decode(sender.signed_add.unwrap()).unwrap()).unwrap();
        let different = Event::sign(
            &admin.node().state.identity,
            *group.as_bytes(),
            staged.parents(),
            EventBody::Add {
                identity: owner,
                replaces: None,
                label: "different".into(),
            },
        )
        .unwrap();
        let mut body = receiver.decision_body(owner).unwrap();
        body.extend_from_slice(different.wire());
        assert!(receiver.confirmed_add(owner, &body).is_err());
        body.truncate(64);
        body.extend_from_slice(staged.wire());
        assert_eq!(
            receiver.confirmed_add(owner, &body).unwrap().id(),
            staged.id()
        );
        *body.last_mut().unwrap() ^= 1;
        assert!(receiver.confirmed_add(owner, &body).is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn invitation_pages_verify_a_near_full_signed_history() {
        use pathweft_core::group::{EventBody, RESTRICTION_RESERVE_START};

        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[], false).await;
        start(&mut recipient, &[], false).await;
        let (group, _, reference) = stage(&admin, &recipient, false).await;
        let state = &admin.node().state;
        let mut outgoing = state.invitations.get(group).unwrap();
        let create = Event::decode(&hex::decode(&outgoing.proof[0]).unwrap()).unwrap();
        let mut events = vec![create];
        let mut author = &*state.identity;
        let admins: Vec<_> = (0..4).map(|_| Identity::generate().unwrap()).collect();
        let mut append = |author: &Identity, body| {
            let parent = events.last().unwrap().id();
            events.push(Event::sign(author, *group.as_bytes(), &[parent], body).unwrap());
        };
        let add = |identity| EventBody::Add {
            identity,
            replaces: None,
            label: String::new(),
        };
        for next in &admins {
            append(author, add(next.public_key()));
            append(author, EventBody::Promote(next.id()));
            author = next;
        }
        for i in 0..(RESTRICTION_RESERVE_START - 9) / 2 {
            let member = Identity::generate().unwrap();
            append(&admins[i % admins.len()], add(member.public_key()));
            append(&member, EventBody::Leave);
        }
        let proposed = Event::sign(
            &state.identity,
            *group.as_bytes(),
            &[events.last().unwrap().id()],
            add(recipient.key),
        )
        .unwrap();
        outgoing.proof = events
            .iter()
            .map(|event| hex::encode(event.wire()))
            .collect();
        outgoing.signed_add = Some(hex::encode(proposed.wire()));
        let mut body = outgoing.reference.expires_ms.to_be_bytes().to_vec();
        body.extend_from_slice(&proposed.id());
        body.extend_from_slice(proposed.message());
        outgoing.signed_offer = Some(state.sign_invite(&outgoing, Kind::Offer, &body).unwrap());
        state.save_stage(outgoing).unwrap();

        owner(
            recipient.node(),
            Request::GroupInviteImport {
                reference,
                via: None,
            },
        )
        .await;
        let incoming = &recipient.node().state;
        let pages = events.len().div_ceil(MAX_GROUP_EVENTS);
        assert!(pages > 300, "not a long proof: {pages} pages");
        assert_eq!(incoming.invitations.get(group).unwrap().page, 1);
        let started = Instant::now();
        while incoming
            .invitations
            .in_group(group)
            .into_iter()
            .next()
            .is_none_or(|stage| stage.phase != Phase::Ready)
            && started.elapsed() < Duration::from_secs(30)
        {
            incoming.invitation_pass().await;
            sleep(Duration::from_millis(5)).await;
        }
        let staged = incoming.invitations.get(group).unwrap();
        assert_eq!(staged.phase, Phase::Ready);
        assert!(staged.preview.is_some());
        assert_eq!(staged.proof.len(), events.len());
        assert!(!holds_signed_add(
            &staged,
            recipient.key,
            &hex::encode(proposed.wire())
        ));
        assert!(staged.proof.len() >= RESTRICTION_RESERVE_START - MAX_GROUP_EVENTS);
    }

    fn phase_of(peer: &Peer, group: NodeId, offer: Uuid) -> Option<Phase> {
        peer.node()
            .state
            .invitations
            .matching(group, offer)
            .map(|stage| stage.phase)
    }

    async fn wait_ready(peer: &Peer, group: NodeId, offer: Uuid, limit: Duration) -> Duration {
        let started = Instant::now();
        while started.elapsed() < limit {
            if phase_of(peer, group, offer) == Some(Phase::Ready) {
                return started.elapsed();
            }
            sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "{} never reached ready for {offer}: {:?}",
            peer.id,
            phase_of(peer, group, offer)
        );
    }

    /// E-143 goal: three old closed declines to a phone that does not answer must not hold
    /// back the real Fetch of a new offer from the same contact.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_closed_declines_to_a_phone_that_does_not_answer_then_a_new_offer_is_ready_in_three_seconds()
     {
        let mut admin = Peer::new("silent-admin");
        let mut recipient = Peer::new("silent-recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        for _ in 0..3 {
            let old_group = create(admin.node()).await;
            advance_pacing(&admin, SPACING);
            advance_pacing(&recipient, SPACING);
            let incoming = offer_again(&admin, &recipient, old_group, false).await;
            assert_eq!(incoming.phase, Phase::Ready);
            let old_offer = incoming.offer();
            // The old inviter no longer knows this offer, so it stays silent on the decline.
            admin
                .node()
                .state
                .invitations
                .stages
                .lock()
                .unwrap()
                .remove(&(old_group, old_offer));
            advance_pacing(&admin, SPACING);
            advance_pacing(&recipient, SPACING);
            owner(
                recipient.node(),
                Request::GroupInviteDecline {
                    group: old_group,
                    offer: old_offer,
                },
            )
            .await;
            let closed = recipient
                .node()
                .state
                .invitations
                .matching(old_group, old_offer)
                .unwrap();
            assert_eq!(closed.phase, Phase::Declined);
            assert!(closed.decision.is_some());
        }
        let group = create(admin.node()).await;
        let started = Instant::now();
        let result = owner(
            admin.node(),
            Request::GroupInvite {
                group,
                contact: Some(recipient.id),
                card: None,
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        let offer: Uuid = serde_json::from_value(result["offer"].clone()).unwrap();
        let mut ready = false;
        while started.elapsed() < Duration::from_secs(4) {
            if phase_of(&recipient, group, offer) == Some(Phase::Ready) {
                ready = true;
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        let took = started.elapsed();
        assert!(ready, "the new offer never became ready: {took:?}");
        assert!(took < Duration::from_secs(3), "new offer took {took:?}");
        stop(&mut admin).await;
        stop(&mut recipient).await;
    }

    /// E-143 goal: a new offer arriving while the worker is inside a closed decline exchange
    /// cancels it at once and is collected without waiting for the closed turn to time out.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_offer_arriving_in_the_middle_of_a_closed_decline_pass_is_ready_in_three_seconds() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut old = Peer::new("mid-old");
        let mut recipient = Peer::new("mid-recipient");
        let mut fresh = Peer::new("mid-fresh");
        start_adapter(&mut old, &[&recipient], false).await;
        start_adapter(&mut recipient, &[&old, &fresh], false).await;
        start_adapter(&mut fresh, &[&recipient], false).await;
        let old_state = old.node().state.clone();
        let b_state = recipient.node().state.clone();
        let fresh_state = fresh.node().state.clone();
        let bind = |state: &Arc<State>, slot: &str, seed: u8| {
            let (tx, rx) = mpsc::channel(64);
            let handle = OutboundHandle::new(
                state.links.next_link_id(),
                None,
                tx,
                IO_TIMEOUT,
                LinkContext::new(LinkBinding::for_test(seed)),
            );
            state
                .links
                .bind_adapter(slot.to_owned(), handle.clone())
                .unwrap();
            (handle, rx)
        };
        let slot_old = "127.0.0.1:48001";
        let slot_b_old = "127.0.0.1:48002";
        let slot_fresh = "127.0.0.1:48101";
        let slot_b_fresh = "127.0.0.1:48102";
        let (old_handle, mut old_rx) = bind(&old_state, slot_old, 101);
        let (b_old_handle, mut b_old_rx) = bind(&b_state, slot_b_old, 101);
        let (fresh_handle, mut fresh_rx) = bind(&fresh_state, slot_fresh, 102);
        let (b_fresh_handle, mut b_fresh_rx) = bind(&b_state, slot_b_fresh, 102);
        old_handle.context().confirm_contact(recipient.key).unwrap();
        b_old_handle.context().confirm_contact(old.key).unwrap();
        fresh_handle
            .context()
            .confirm_contact(recipient.key)
            .unwrap();
        b_fresh_handle.context().confirm_contact(fresh.key).unwrap();
        let drop_b_to_old = Arc::new(AtomicBool::new(false));
        let saw_b_to_old = Arc::new(AtomicBool::new(false));
        let pump_old = {
            let b_state = b_state.clone();
            let b_old_handle = b_old_handle.clone();
            tokio::spawn(async move {
                while let Some(Queued::Frame { bytes, ack }) = old_rx.recv().await {
                    let _ = ack.send(Ok(()));
                    let _ = b_state.dispatch_adapter_frame(&bytes, &b_old_handle).await;
                }
            })
        };
        let pump_b_old = {
            let old_state = old_state.clone();
            let old_handle = old_handle.clone();
            let drop_b_to_old = drop_b_to_old.clone();
            let saw_b_to_old = saw_b_to_old.clone();
            tokio::spawn(async move {
                while let Some(Queued::Frame { bytes, ack }) = b_old_rx.recv().await {
                    let _ = ack.send(Ok(()));
                    if drop_b_to_old.load(Ordering::Relaxed)
                        && bytes.starts_with(ADAPTER_PREFIX)
                        && bytes.get(ADAPTER_PREFIX.len()) == Some(&0)
                    {
                        saw_b_to_old.store(true, Ordering::Relaxed);
                        continue;
                    }
                    let _ = old_state.dispatch_adapter_frame(&bytes, &old_handle).await;
                }
            })
        };
        let pump_fresh = {
            let b_state = b_state.clone();
            let b_fresh_handle = b_fresh_handle.clone();
            tokio::spawn(async move {
                while let Some(Queued::Frame { bytes, ack }) = fresh_rx.recv().await {
                    let _ = ack.send(Ok(()));
                    let _ = b_state
                        .dispatch_adapter_frame(&bytes, &b_fresh_handle)
                        .await;
                }
            })
        };
        let pump_b_fresh = {
            let fresh_state = fresh_state.clone();
            let fresh_handle = fresh_handle.clone();
            tokio::spawn(async move {
                while let Some(Queued::Frame { bytes, ack }) = b_fresh_rx.recv().await {
                    let _ = ack.send(Ok(()));
                    let _ = fresh_state
                        .dispatch_adapter_frame(&bytes, &fresh_handle)
                        .await;
                }
            })
        };
        for _ in 0..3 {
            let (group, offer, _) = stage(&old, &recipient, true).await;
            wait_ready(&recipient, group, offer, Duration::from_secs(5)).await;
            // The old inviter forgets this offer, so any early decline attempt stays unanswered.
            old_state
                .invitations
                .stages
                .lock()
                .unwrap()
                .remove(&(group, offer));
            let now = b_state.invite_now().unwrap();
            let mut closed = b_state.invitations.matching(group, offer).unwrap();
            assert_eq!(closed.phase, Phase::Ready);
            let body = closed.decision_body(recipient.key).unwrap();
            let decision = b_state.sign_invite(&closed, Kind::Decline, &body).unwrap();
            closed.decision = Some(decision);
            closed.clear_proof(Phase::Declined);
            b_state.close_stage(closed, now).unwrap();
            sleep(Duration::from_millis(30)).await;
        }
        sleep(Duration::from_millis(100)).await;
        b_state.invitations.advance_pacing_for_test(SPACING);
        drop_b_to_old.store(true, Ordering::Relaxed);
        b_state.invitations.adapter_ready.notify_one();
        let started_wait = Instant::now();
        while !saw_b_to_old.load(Ordering::Relaxed) {
            assert!(
                started_wait.elapsed() < Duration::from_secs(2),
                "the worker never started its closed decline pass"
            );
            sleep(Duration::from_millis(10)).await;
        }
        let group = create(fresh.node()).await;
        let started = Instant::now();
        let result = owner(
            fresh.node(),
            Request::GroupInvite {
                group,
                contact: Some(recipient.id),
                card: None,
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        let offer: Uuid = serde_json::from_value(result["offer"].clone()).unwrap();
        let mut ready = false;
        while started.elapsed() < Duration::from_secs(4) {
            if phase_of(&recipient, group, offer) == Some(Phase::Ready) {
                ready = true;
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        let took = started.elapsed();
        assert!(ready, "the new offer never became ready: {took:?}");
        assert!(took < Duration::from_secs(3), "new offer took {took:?}");
        pump_old.abort();
        pump_b_old.abort();
        pump_fresh.abort();
        pump_b_fresh.abort();
        old_state.links.unbind_adapter(slot_old, old_handle.id());
        b_state.links.unbind_adapter(slot_b_old, b_old_handle.id());
        fresh_state
            .links
            .unbind_adapter(slot_fresh, fresh_handle.id());
        b_state
            .links
            .unbind_adapter(slot_b_fresh, b_fresh_handle.id());
        stop(&mut old).await;
        stop(&mut recipient).await;
        stop(&mut fresh).await;
    }

    /// E-143 goal: after the inviter forgot the group its outbound stage is Expired; a repeated
    /// Decline from the pinned contact still gets one signed Closed answer and ends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_repeated_decline_after_the_inviter_forgot_the_group_ends_after_one_answer() {
        let mut admin = Peer::new("forget-admin");
        let mut recipient = Peer::new("forget-recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let group = create(admin.node()).await;
        let incoming = offer_again(&admin, &recipient, group, false).await;
        let offer = incoming.offer();
        stop(&mut admin).await;
        advance_pacing(&recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteDecline { group, offer },
        )
        .await;
        start(&mut admin, &[&recipient], false).await;
        owner(admin.node(), Request::GroupForget { group }).await;
        assert_eq!(
            admin
                .node()
                .state
                .invitations
                .matching(group, offer)
                .unwrap()
                .phase,
            Phase::Expired
        );
        advance_pacing(&recipient, SPACING);
        recipient.node().state.invitation_pass().await;
        let closed = recipient
            .node()
            .state
            .invitations
            .matching(group, offer)
            .unwrap();
        assert_eq!(closed.phase, Phase::Declined);
        assert!(
            closed.decision.is_none(),
            "the decline was not ended by the Closed answer"
        );
        stop(&mut admin).await;
        stop(&mut recipient).await;
    }

    /// E-143 goal: a repeated Decline on a NeedsAdmin stage is answered NeedsAdmin again and
    /// does not revoke the member even after another admin has appeared.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_repeated_decline_after_needs_admin_repeats_needs_admin_without_revoking() {
        let mut admin = Peer::new("needs-admin");
        let mut recipient = Peer::new("needs-recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let group = create(admin.node()).await;
        let incoming = offer_again(&admin, &recipient, group, false).await;
        let offer = incoming.offer();
        accept_offer(&admin, &recipient, group, offer).await;
        owner(
            admin.node(),
            Request::GroupPromote {
                group,
                member: recipient.id,
            },
        )
        .await;
        owner(
            admin.node(),
            Request::GroupDemote {
                group,
                member: admin.id,
            },
        )
        .await;
        let log = owner(admin.node(), Request::GroupExport { group, start: 0 }).await;
        let events: Vec<String> = serde_json::from_value(log["events"].clone()).unwrap();
        owner(
            recipient.node(),
            Request::GroupIngest {
                group,
                contact: admin.id,
                events: events[events.len().saturating_sub(2)..].to_vec(),
            },
        )
        .await;
        let b_state = &recipient.node().state;
        let closed = b_state.invitations.matching(group, offer).unwrap();
        assert_eq!(closed.phase, Phase::Joined);
        let add = closed.add(recipient.key).unwrap();
        let leave = Event::sign(
            &recipient.node().state.identity,
            *group.as_bytes(),
            &[add],
            pathweft_core::group::EventBody::Leave,
        )
        .unwrap();
        let mut body = closed.decision_body(recipient.key).unwrap();
        body.extend_from_slice(leave.wire());
        let decision = b_state.sign_invite(&closed, Kind::Decline, &body).unwrap();
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        let first = b_state
            .exchange_invite(&closed, admin.addr, decision.clone())
            .await
            .unwrap();
        assert_eq!(first[0].packet_kind, Kind::NeedsAdmin);
        let admin_state = &admin.node().state;
        assert_eq!(
            admin_state
                .invitations
                .matching(group, offer)
                .unwrap()
                .phase,
            Phase::NeedsAdmin
        );
        owner(
            recipient.node(),
            Request::GroupPromote {
                group,
                member: admin.id,
            },
        )
        .await;
        let log = owner(recipient.node(), Request::GroupExport { group, start: 0 }).await;
        let events: Vec<String> = serde_json::from_value(log["events"].clone()).unwrap();
        owner(
            admin.node(),
            Request::GroupIngest {
                group,
                contact: recipient.id,
                events: events[events.len().saturating_sub(1)..].to_vec(),
            },
        )
        .await;
        let events_before =
            owner(admin.node(), Request::GroupExport { group, start: 0 }).await["events"]
                .as_array()
                .unwrap()
                .len();
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        let second = b_state
            .exchange_invite(&closed, admin.addr, decision)
            .await
            .unwrap();
        assert_eq!(
            second[0].packet_kind,
            Kind::NeedsAdmin,
            "a repeated NeedsAdmin decline was revoked instead of repeated"
        );
        let events_after =
            owner(admin.node(), Request::GroupExport { group, start: 0 }).await["events"]
                .as_array()
                .unwrap()
                .len();
        assert_eq!(events_after, events_before, "the member was revoked again");
        assert_eq!(
            admin_state
                .invitations
                .matching(group, offer)
                .unwrap()
                .phase,
            Phase::NeedsAdmin
        );
        stop(&mut admin).await;
        stop(&mut recipient).await;
    }

    /// E-143 goal: the invited phone stops repeating a declined decision after six tries and
    /// leaves its closed row as it is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_invited_phone_gives_up_a_decline_after_six_tries_and_keeps_the_closed_row() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut admin = Peer::new("giveup-admin");
        let mut recipient = Peer::new("giveup-recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let group = create(admin.node()).await;
        let incoming = offer_again(&admin, &recipient, group, false).await;
        let offer = incoming.offer();
        stop(&mut admin).await;
        let listener = tokio::net::TcpListener::bind(admin.addr).await.unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = attempts.clone();
        let accept = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        advance_pacing(&recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteDecline { group, offer },
        )
        .await;
        for _ in 0..10 {
            advance_pacing(&recipient, SPACING);
            recipient.node().state.invitation_pass().await;
        }
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            6,
            "the invited phone did not stop after six decline tries"
        );
        let closed = recipient
            .node()
            .state
            .invitations
            .matching(group, offer)
            .unwrap();
        assert_eq!(closed.phase, Phase::Declined);
        let rows = owner(recipient.node(), Request::GroupInvitations).await;
        assert!(
            rows["invitations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["offer"] == json!(offer.to_string())
                    && row["phase"] == json!("declined")),
            "the closed row disappeared"
        );
        accept.abort();
        stop(&mut recipient).await;
    }

    /// E-143: a refused repeated Decline (unknown old offer on the inviter) stays silent and
    /// does not spend the inviter's inbound allowance needed by a real Fetch for a new offer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn refused_declines_do_not_use_up_the_fetch_allowance_for_a_new_offer() {
        let mut admin = Peer::new("allow-admin");
        let mut recipient = Peer::new("allow-recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let old_group = create(admin.node()).await;
        let incoming = offer_again(&admin, &recipient, old_group, false).await;
        let old_offer = incoming.offer();
        stop(&mut admin).await;
        advance_pacing(&recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteDecline {
                group: old_group,
                offer: old_offer,
            },
        )
        .await;
        start(&mut admin, &[&recipient], false).await;
        // The inviter no longer knows the old offer at all, so the repeated declines are
        // refused and it stays silent.
        admin
            .node()
            .state
            .invitations
            .stages
            .lock()
            .unwrap()
            .remove(&(old_group, old_offer));
        for _ in 0..3 {
            advance_pacing(&admin, SPACING);
            advance_pacing(&recipient, SPACING);
            recipient.node().state.invitation_pass().await;
        }
        let closed = recipient
            .node()
            .state
            .invitations
            .matching(old_group, old_offer)
            .unwrap();
        assert_eq!(closed.phase, Phase::Declined);
        assert!(closed.decision.is_some());
        sleep(Duration::from_millis(1_200)).await;
        let group = create(admin.node()).await;
        let started = Instant::now();
        let result = owner(
            admin.node(),
            Request::GroupInvite {
                group,
                contact: Some(recipient.id),
                card: None,
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        let offer: Uuid = serde_json::from_value(result["offer"].clone()).unwrap();
        let mut ready = false;
        while started.elapsed() < Duration::from_secs(4) {
            if phase_of(&recipient, group, offer) == Some(Phase::Ready) {
                ready = true;
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        let took = started.elapsed();
        assert!(ready, "the new offer never became ready: {took:?}");
        assert!(
            took < Duration::from_secs(3),
            "refused declines held back the real Fetch: {took:?}"
        );
        stop(&mut admin).await;
        stop(&mut recipient).await;
    }

    /// E-143 review 1: after five earlier accepted requests from the same contact, a proof of
    /// several pages still arrives promptly in real time, without moving the pacing clock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_proof_of_several_pages_arrives_in_real_time_after_five_earlier_requests() {
        let mut admin = Peer::new("real-admin");
        let mut recipient = Peer::new("real-recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let group = create(admin.node()).await;
        for _ in 0..7 {
            let member = Identity::generate().unwrap();
            admin
                .node()
                .state
                .group_operation_raw(
                    Some(group),
                    Operation::Write(pathweft_core::group::EventBody::Add {
                        identity: member.public_key(),
                        replaces: None,
                        label: String::new(),
                    }),
                )
                .await
                .unwrap();
        }
        let state = admin.node().state.clone();
        state.invitations.inbound_rate.lock().unwrap().insert(
            recipient.id,
            PageRate {
                times: VecDeque::from([Instant::now()]),
                attempts: 5,
                ..Default::default()
            },
        );
        let started = Instant::now();
        let result = owner(
            admin.node(),
            Request::GroupInvite {
                group,
                contact: Some(recipient.id),
                card: None,
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        let offer: Uuid = serde_json::from_value(result["offer"].clone()).unwrap();
        let mut ready = false;
        while started.elapsed() < Duration::from_secs(5) {
            if phase_of(&recipient, group, offer) == Some(Phase::Ready) {
                ready = true;
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        let took = started.elapsed();
        assert!(ready, "the multi-page proof never became ready in {took:?}");
        assert!(
            took < Duration::from_secs(5),
            "five earlier requests slowed the proof to {took:?}"
        );
        stop(&mut admin).await;
        stop(&mut recipient).await;
    }

    /// E-143 review 1: the longest allowed proof (a near-full history) crosses all its pages in
    /// one hour without waiting for the hourly window to clear.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_longest_allowed_proof_arrives_without_an_hourly_wait() {
        use pathweft_core::group::{EventBody, RESTRICTION_RESERVE_START};

        let mut admin = Peer::new("long-admin");
        let mut recipient = Peer::new("long-recipient");
        start(&mut admin, &[], false).await;
        start(&mut recipient, &[], false).await;
        let (group, _, reference) = stage(&admin, &recipient, false).await;
        let state = &admin.node().state;
        let mut outgoing = state.invitations.get(group).unwrap();
        let create = Event::decode(&hex::decode(&outgoing.proof[0]).unwrap()).unwrap();
        let mut events = vec![create];
        let mut author = &*state.identity;
        let admins: Vec<_> = (0..4).map(|_| Identity::generate().unwrap()).collect();
        let mut append = |author: &Identity, body| {
            let parent = events.last().unwrap().id();
            events.push(Event::sign(author, *group.as_bytes(), &[parent], body).unwrap());
        };
        let add = |identity| EventBody::Add {
            identity,
            replaces: None,
            label: String::new(),
        };
        for next in &admins {
            append(author, add(next.public_key()));
            append(author, EventBody::Promote(next.id()));
            author = next;
        }
        for i in 0..(RESTRICTION_RESERVE_START - 9) / 2 {
            let member = Identity::generate().unwrap();
            append(&admins[i % admins.len()], add(member.public_key()));
            append(&member, EventBody::Leave);
        }
        let proposed = Event::sign(
            &state.identity,
            *group.as_bytes(),
            &[events.last().unwrap().id()],
            add(recipient.key),
        )
        .unwrap();
        outgoing.proof = events
            .iter()
            .map(|event| hex::encode(event.wire()))
            .collect();
        outgoing.signed_add = Some(hex::encode(proposed.wire()));
        let mut body = outgoing.reference.expires_ms.to_be_bytes().to_vec();
        body.extend_from_slice(&proposed.id());
        body.extend_from_slice(proposed.message());
        outgoing.signed_offer = Some(state.sign_invite(&outgoing, Kind::Offer, &body).unwrap());
        state.save_stage(outgoing).unwrap();

        owner(
            recipient.node(),
            Request::GroupInviteImport {
                reference,
                via: None,
            },
        )
        .await;
        let incoming = &recipient.node().state;
        let pages = events.len().div_ceil(MAX_GROUP_EVENTS);
        assert!(pages > 300, "not a long proof: {pages} pages");
        assert_eq!(incoming.invitations.get(group).unwrap().page, 1);
        let started = Instant::now();
        while incoming
            .invitations
            .in_group(group)
            .into_iter()
            .next()
            .is_none_or(|stage| stage.phase != Phase::Ready)
            && started.elapsed() < Duration::from_secs(45)
        {
            incoming.invitation_pass().await;
            sleep(Duration::from_millis(5)).await;
        }
        let staged = incoming
            .invitations
            .in_group(group)
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(staged.phase, Phase::Ready, "the long proof did not finish");
        assert_eq!(staged.proof.len(), events.len());
    }

    /// E-143 review 2: a failed pass waits the full SPACING instead of spinning on a zero wait.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_failing_store_does_not_make_the_invitation_worker_spin() {
        use std::os::unix::fs::PermissionsExt;
        let mut admin = Peer::new("spin-admin");
        let recipient = Peer::new("spin-recipient");
        start(&mut admin, &[&recipient], false).await;
        let group = create(admin.node()).await;
        let _result = owner(
            admin.node(),
            Request::GroupInvite {
                group,
                contact: Some(recipient.id),
                card: None,
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        sleep(Duration::from_millis(30)).await;
        let dir = admin
            .node()
            .state
            .control_socket
            .parent()
            .unwrap()
            .to_path_buf();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        let state = &admin.node().state;
        state.invitations.advance_pacing_for_test(SPACING);
        let before = events_named(&admin, "group_invitations_error").len();
        // Let the worker wake on the due retry with the store unwritable.
        state.invitations.adapter_ready.notify_one();
        sleep(Duration::from_millis(600)).await;
        let during = events_named(&admin, "group_invitations_error").len() - before;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        stop(&mut admin).await;
        assert!(
            during <= 2,
            "the worker spun on a failing store: {during} failed passes in 600 ms"
        );
    }

    /// A contact on a live link that never answers: after the 64 repeats of an hour the worker
    /// goes back to its ordinary tick instead of waking again and again without a wait.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_spent_repeat_allowance_gives_no_early_wake() {
        let invitations = Invitations::new();
        let peer = Identity::generate().unwrap().id();
        let long_ago = Instant::now().checked_sub(SPACING * 2).unwrap();
        invitations
            .outbound_rate
            .lock()
            .unwrap()
            .entry(peer)
            .or_default()
            .mark_attempt(long_ago);
        for _ in 1..SMALL_REQUEST_LIMIT {
            invitations.record_outbound_small(peer);
        }
        assert_eq!(
            invitations.exchange_wait_for(peer),
            Some(Duration::ZERO),
            "a repeat is due while the allowance lasts"
        );
        invitations.record_outbound_small(peer);
        assert_eq!(invitations.exchange_wait_for(peer), None);
    }

    /// E-143 review 3: once the invited phone has given up its decline, the link sends the one
    /// link-up contact check and stops repeating it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_given_up_decline_stops_the_repeated_contact_checks() {
        let admin = Peer::new("givenup-admin");
        let mut recipient = Peer::new("givenup-recipient");
        start_adapter(&mut recipient, &[&admin], false).await;
        let state = recipient.node().state.clone();
        let group = Identity::generate().unwrap().id();
        let offer = Uuid::new_v4();
        let now = state.invite_now().unwrap();
        let decision = Invitation::sign(
            &state.identity,
            admin.key,
            group,
            offer,
            Kind::Decline,
            &[0; 64],
            None,
        )
        .unwrap();
        let closed = Stage {
            version: storage::version::GROUP_INVITE_STAGE,
            reference: InvitationReference {
                inviter: admin.key,
                group,
                offer,
                expires_ms: now + MAX_WAIT_MS,
                route: None,
            },
            peer: admin.key,
            outbound: false,
            unsolicited: false,
            phase: Phase::Declined,
            signed_offer: None,
            signed_add: None,
            decision: Some(decision),
            page: 0,
            proof: Vec::new(),
            preview: None,
            internet_sent: false,
        };
        state.close_stage(closed, now).unwrap();
        for _ in 0..DECLINE_RETRY_LIMIT {
            state.invitations.count_decline_try(group, offer);
        }
        let slot = "127.0.0.1:48201";
        let (tx, mut rx) = mpsc::channel(16);
        let handle = OutboundHandle::new(
            state.links.next_link_id(),
            None,
            tx,
            IO_TIMEOUT,
            LinkContext::new(LinkBinding::for_test(111)),
        );
        state
            .links
            .bind_adapter(slot.into(), handle.clone())
            .unwrap();
        let probes = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let seen = probes.clone();
        let pump = tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = rx.recv().await {
                let _ = ack.send(Ok(()));
                if bytes.starts_with(b"PGC1 ") {
                    seen.lock().unwrap().push(Instant::now());
                }
            }
        });
        let greet = {
            let state = state.clone();
            let handle = handle.clone();
            tokio::spawn(async move { state.greet_group_contacts(&handle).await })
        };
        let started = Instant::now();
        while probes.lock().unwrap().is_empty() && started.elapsed() < Duration::from_secs(2) {
            sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !probes.lock().unwrap().is_empty(),
            "the link-up check was not sent"
        );
        sleep(Duration::from_millis(1_300)).await;
        let count = probes.lock().unwrap().len();
        greet.abort();
        pump.abort();
        state.links.unbind_adapter(slot, handle.id());
        stop(&mut recipient).await;
        assert_eq!(
            count, 1,
            "the given-up decline kept repeating its contact check: {count} probes"
        );
    }

    /// E-143 review 4: an adapter link that always takes 5 s still becomes ready because the
    /// reply limit grows 2, 4, 8, 10 s with the attempts of the stage.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_adapter_link_that_always_takes_five_seconds_still_becomes_ready() {
        let mut a = Peer::new("slow5-a");
        let mut b = Peer::new("slow5-b");
        start_adapter(&mut a, &[&b], false).await;
        start_adapter(&mut b, &[&a], false).await;
        let a_state = a.node().state.clone();
        let b_state = b.node().state.clone();
        let bind = |state: &Arc<State>, slot: &str, seed: u8| {
            let (tx, rx) = mpsc::channel(64);
            let handle = OutboundHandle::new(
                state.links.next_link_id(),
                None,
                tx,
                IO_TIMEOUT,
                LinkContext::new(LinkBinding::for_test(seed)),
            );
            state
                .links
                .bind_adapter(slot.to_owned(), handle.clone())
                .unwrap();
            (handle, rx)
        };
        let slot_a = "127.0.0.1:48301";
        let slot_b = "127.0.0.1:48302";
        let (a_handle, mut a_rx) = bind(&a_state, slot_a, 121);
        let (b_handle, mut b_rx) = bind(&b_state, slot_b, 121);
        a_handle.context().confirm_contact(b.key).unwrap();
        b_handle.context().confirm_contact(a.key).unwrap();
        // Every frame from A to B arrives 5 s late, so every answer to B and every answer
        // from B to A takes 5 s to arrive.
        let pump_a = {
            let b_state = b_state.clone();
            let b_handle = b_handle.clone();
            tokio::spawn(async move {
                let mut delayed = tokio::task::JoinSet::new();
                while let Some(Queued::Frame { bytes, ack }) = a_rx.recv().await {
                    let _ = ack.send(Ok(()));
                    let b_state = b_state.clone();
                    let b_handle = b_handle.clone();
                    delayed.spawn(async move {
                        sleep(Duration::from_secs(5)).await;
                        let _ = b_state.dispatch_adapter_frame(&bytes, &b_handle).await;
                    });
                    while delayed.try_join_next().is_some() {}
                }
            })
        };
        let pump_b = {
            let a_state = a_state.clone();
            let a_handle = a_handle.clone();
            tokio::spawn(async move {
                while let Some(Queued::Frame { bytes, ack }) = b_rx.recv().await {
                    let _ = ack.send(Ok(()));
                    let _ = a_state.dispatch_adapter_frame(&bytes, &a_handle).await;
                }
            })
        };
        let group = create(a.node()).await;
        let started = Instant::now();
        let _sent = owner(
            a.node(),
            Request::GroupInvite {
                group,
                contact: Some(b.id),
                card: None,
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        let offer = a_state.invitations.get(group).unwrap().offer();
        let mut ready = false;
        while started.elapsed() < Duration::from_secs(30) {
            if phase_of(&b, group, offer) == Some(Phase::Ready) {
                ready = true;
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        let took = started.elapsed();
        let final_phase = phase_of(&b, group, offer);
        let debug = format!(
            "phase={final_phase:?} a_sent={:?} b_sent={:?} a_attempts={:?} b_attempts={:?} a_stage={:?} b_stage={:?} a_out_rate={:?} b_out_rate={:?}",
            a_state.invitations.outbound_sent.lock().unwrap(),
            b_state.invitations.outbound_sent.lock().unwrap(),
            a_state.invitations.adapter_reply_attempts.lock().unwrap(),
            b_state.invitations.adapter_reply_attempts.lock().unwrap(),
            a_state.invitations.in_group(group).first().map(|s| s.phase),
            b_state.invitations.in_group(group).first().map(|s| s.phase),
            a_state
                .invitations
                .outbound_rate
                .lock()
                .unwrap()
                .get(&b.id)
                .map(|r| (r.attempts, r.times.len(), r.last_attempt)),
            b_state
                .invitations
                .outbound_rate
                .lock()
                .unwrap()
                .get(&a.id)
                .map(|r| (r.attempts, r.times.len(), r.last_attempt)),
        );
        pump_a.abort();
        pump_b.abort();
        a_state.links.unbind_adapter(slot_a, a_handle.id());
        b_state.links.unbind_adapter(slot_b, b_handle.id());
        stop(&mut a).await;
        stop(&mut b).await;
        assert!(
            ready,
            "the 5 s link never finished the invitation: {took:?}; {debug}"
        );
    }

    /// E-143 review 5: a closed offer must not become new again when the clock jumped
    /// forward to prune it and later back, also across a restart.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_closed_offer_stays_refused_after_a_forward_clock_prune_and_restart() {
        let mut admin = Peer::new("clock-admin");
        let mut recipient = Peer::new("clock-recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let (group, offer, _) = stage_short(&admin, &recipient, Some(60_000)).await;
        let state = &recipient.node().state;
        let incoming = state.invitations.get(group).unwrap();
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        state.poll_invitation(&incoming).await.unwrap();
        let ready = state.invitations.matching(group, offer).unwrap();
        assert_eq!(ready.phase, Phase::Ready);
        let replay = ready.signed_offer.clone().unwrap();
        let body = replay.verify(admin.key, recipient.key, None).unwrap();
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteDecline { group, offer },
        )
        .await;
        let closed = state.invitations.matching(group, offer).unwrap();
        assert_eq!(closed.phase, Phase::Declined);
        let forward = closed.reference.expires_ms + crate::groups::CLOSED_RETENTION_MS + 1_000;
        state.prune_closed_stages(forward).unwrap();
        assert!(state.groups.admission.closed_invitations().is_empty());
        assert!(
            state.groups.admission.invitation_clock_floor() >= forward,
            "pruning at a forward clock did not raise the clock floor"
        );
        stop(&mut recipient).await;
        start(&mut recipient, &[&admin], false).await;
        let state = &recipient.node().state;
        assert!(
            state
                .process_invitation(admin.key, replay, &body, internet::Lane::Nearby)
                .await
                .is_err(),
            "the pruned closed offer was accepted again after the clock went back"
        );
        assert!(state.invitations.get(group).is_none());
    }

    /// E-143 review 6: a repeated decline with a signed leave on a Stale or Expired stage
    /// runs the normal InviteRevoke and removes the member.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_repeated_decline_with_a_leave_removes_a_member_from_stale_or_expired_stage() {
        for phase in [Phase::Stale, Phase::Expired] {
            let label = format!("leave-{phase:?}");
            let mut admin = Peer::new(&format!("{label}-admin"));
            let mut recipient = Peer::new(&format!("{label}-recipient"));
            start(&mut admin, &[&recipient], false).await;
            start(&mut recipient, &[&admin], false).await;
            let group = create(admin.node()).await;
            let incoming = offer_again(&admin, &recipient, group, false).await;
            let offer = incoming.offer();
            assert_eq!(incoming.phase, Phase::Ready);
            accept_offer(&admin, &recipient, group, offer).await;
            let admin_state = &admin.node().state;
            let recipient_state = &recipient.node().state;
            let mut closed = admin_state.invitations.matching(group, offer).unwrap();
            assert_eq!(closed.phase, Phase::Published);
            closed.phase = phase;
            let now = admin_state.invite_now().unwrap();
            admin_state.close_stage(closed, now).unwrap();
            assert!(
                admin_state
                    .groups
                    .group_members(group)
                    .unwrap()
                    .contains(&recipient.id)
            );
            let recipient_closed = recipient_state.invitations.matching(group, offer).unwrap();
            let add = recipient_closed.add(recipient.key).unwrap();
            let leave = Event::sign(
                &recipient_state.identity,
                *group.as_bytes(),
                &[add],
                pathweft_core::group::EventBody::Leave,
            )
            .unwrap();
            let mut body = recipient_closed.decision_body(recipient.key).unwrap();
            body.extend_from_slice(leave.wire());
            let decision = recipient_state
                .sign_invite(&recipient_closed, Kind::Decline, &body)
                .unwrap();
            advance_pacing(&admin, SPACING);
            advance_pacing(&recipient, SPACING);
            let answer = recipient_state
                .exchange_invite(&recipient_closed, admin.addr, decision)
                .await
                .unwrap();
            assert_eq!(answer[0].packet_kind, Kind::Closed, "{phase:?}");
            assert!(
                !admin_state
                    .groups
                    .group_members(group)
                    .unwrap()
                    .contains(&recipient.id),
                "{phase:?}: the member stayed listed after a repeated decline with a leave"
            );
            stop(&mut admin).await;
            stop(&mut recipient).await;
        }
    }

    /// E-143 review 7: a request refused by the final pace in answer_invite counts as a failure.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_request_refused_by_the_final_pace_counts_as_inbound_failure() {
        let mut admin = Peer::new("pace-admin");
        let mut recipient = Peer::new("pace-recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let group = create(admin.node()).await;
        let incoming = offer_again(&admin, &recipient, group, false).await;
        let offer = incoming.offer();
        assert_eq!(incoming.phase, Phase::Ready);
        let state = &recipient.node().state;
        let closed = state.invitations.matching(group, offer).unwrap();
        let body = closed.decision_body(recipient.key).unwrap();
        let request = state.sign_invite(&closed, Kind::Accept, &body).unwrap();
        let admin_state = &admin.node().state;
        // The link proof passes through the small allowance, but the final non-Fetch
        // request pace refuses it.
        admin_state.invitations.inbound_rate.lock().unwrap().insert(
            recipient.id,
            PageRate {
                times: VecDeque::from([Instant::now()]),
                attempts: 1,
                ..Default::default()
            },
        );
        assert!(
            state
                .exchange_invite(&closed, admin.addr, request)
                .await
                .is_err()
        );
        let failures = admin_state
            .invitations
            .inbound_failed
            .lock()
            .unwrap()
            .get(&recipient.id)
            .map_or(0, |rate| rate.times.len());
        assert_eq!(
            failures, 1,
            "the final pace refusal was not counted as a failure"
        );
    }

    /// E-143 review 8: a closed decline cancelled by a new offer does not count as a try.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_decline_cancelled_by_a_new_offer_does_not_count_as_a_try() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut old = Peer::new("cancel-old");
        let mut recipient = Peer::new("cancel-recipient");
        let mut fresh = Peer::new("cancel-fresh");
        start(&mut old, &[&recipient], false).await;
        start(&mut recipient, &[&old, &fresh], false).await;
        start(&mut fresh, &[&recipient], false).await;
        let group = create(old.node()).await;
        let incoming = offer_again(&old, &recipient, group, false).await;
        let offer = incoming.offer();
        assert_eq!(incoming.phase, Phase::Ready);
        stop(&mut old).await;
        let listener = tokio::net::TcpListener::bind(old.addr).await.unwrap();
        let accepted = Arc::new(AtomicBool::new(false));
        let seen = accepted.clone();
        let hold = tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                seen.store(true, Ordering::SeqCst);
                sleep(Duration::from_secs(30)).await;
                drop(stream);
            }
        });
        let state = recipient.node().state.clone();
        let now = state.invite_now().unwrap();
        let mut closed = state.invitations.matching(group, offer).unwrap();
        let body = closed.decision_body(recipient.key).unwrap();
        closed.decision = Some(state.sign_invite(&closed, Kind::Decline, &body).unwrap());
        closed.clear_proof(Phase::Declined);
        state.close_stage(closed, now).unwrap();
        state.invitations.advance_pacing_for_test(SPACING);
        let pass = {
            let state = state.clone();
            tokio::spawn(async move { state.invitation_pass().await })
        };
        let started = Instant::now();
        while !accepted.load(Ordering::SeqCst) {
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "the closed decline exchange never started"
            );
            sleep(Duration::from_millis(10)).await;
        }
        let fresh_group = create(fresh.node()).await;
        owner(
            fresh.node(),
            Request::GroupInvite {
                group: fresh_group,
                contact: Some(recipient.id),
                card: None,
                label: String::new(),
                via: None,
                lifetime_ms: None,
            },
        )
        .await;
        let _ = timeout(Duration::from_secs(3), pass).await;
        assert_eq!(
            state.invitations.decline_tries(group, offer),
            0,
            "a decline cancelled by a new offer counted as a try"
        );
        hold.abort();
        stop(&mut recipient).await;
        stop(&mut fresh).await;
    }

    /// E-143 review 10: a repeated decline from the exact invited key who is not a pinned
    /// contact is still answered Closed; unknown offers and strangers stay silent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_repeated_decline_from_a_non_pinned_invitee_is_answered() {
        let mut admin = Peer::new("np-admin");
        let mut recipient = Peer::new("np-recipient");
        let mut stranger = Peer::new("np-stranger");
        start(&mut admin, &[], false).await;
        start(&mut recipient, &[], false).await;
        start(&mut stranger, &[], false).await;
        let (group, offer, reference) = stage(&admin, &recipient, false).await;
        owner(
            recipient.node(),
            Request::GroupInviteImport {
                reference,
                via: None,
            },
        )
        .await;
        let recipient_state = &recipient.node().state;
        let incoming = recipient_state.invitations.get(group).unwrap();
        assert_eq!(incoming.phase, Phase::Ready);
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        owner(
            recipient.node(),
            Request::GroupInviteDecline { group, offer },
        )
        .await;
        let recipient_closed = recipient_state.invitations.matching(group, offer).unwrap();
        assert_eq!(recipient_closed.phase, Phase::Declined);
        let admin_state = &admin.node().state;
        assert_eq!(
            admin_state
                .invitations
                .matching(group, offer)
                .unwrap()
                .phase,
            Phase::Declined
        );
        assert!(admin_state.contact(&recipient.id).is_none());
        let body = recipient_closed.decision_body(recipient.key).unwrap();
        let decision = recipient_state
            .sign_invite(&recipient_closed, Kind::Decline, &body)
            .unwrap();
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        let answer = recipient_state
            .exchange_invite(&recipient_closed, admin.addr, decision)
            .await
            .unwrap();
        assert_eq!(answer[0].packet_kind, Kind::Closed);
        // An unknown offer from the same invited key stays silent.
        let mut unknown = recipient_closed.clone();
        unknown.reference.offer = Uuid::new_v4();
        let body = unknown.decision_body(recipient.key).unwrap();
        let request = recipient_state
            .sign_invite(&unknown, Kind::Decline, &body)
            .unwrap();
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        assert!(
            recipient_state
                .exchange_invite(&unknown, admin.addr, request)
                .await
                .is_err()
        );
        // A stranger stays silent even for the real group and offer.
        let mut stranger_stage = recipient_closed.clone();
        stranger_stage.peer = admin.key;
        stranger_stage.reference.inviter = admin.key;
        let request = stranger
            .node()
            .state
            .sign_invite(&stranger_stage, Kind::Decline, &[0; 64])
            .unwrap();
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        assert!(
            stranger
                .node()
                .state
                .exchange_invite(&stranger_stage, admin.addr, request)
                .await
                .is_err()
        );
        stop(&mut admin).await;
        stop(&mut recipient).await;
        stop(&mut stranger).await;
    }

    /// E-143 review 11: adapter invitations are ignored with discovery off and on links
    /// whose handshake already proved an identity, as contact probes are.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn adapter_invitation_ignores_disabled_discovery_and_protected_links() {
        let mut admin = Peer::new("guard-admin");
        start(&mut admin, &[], false).await;
        let mut off = Peer::new("guard-off");
        start(&mut off, &[], false).await;
        let off_state = off.node().state.clone();
        let (tx, _rx) = mpsc::channel(4);
        let handle = OutboundHandle::new(
            off_state.links.next_link_id(),
            None,
            tx,
            IO_TIMEOUT,
            LinkContext::new_with_peer(LinkBinding::for_test(131), None),
        );
        assert!(
            off_state
                .adapter_invitation(&handle, b"short")
                .await
                .is_ok(),
            "an adapter invitation was handled with discovery off"
        );
        stop(&mut off).await;

        let mut on = Peer::new("guard-on");
        start_adapter(&mut on, &[], false).await;
        let on_state = on.node().state.clone();
        let (tx, _rx) = mpsc::channel(4);
        let handle = OutboundHandle::new(
            on_state.links.next_link_id(),
            Some(admin.key),
            tx,
            IO_TIMEOUT,
            LinkContext::new_with_peer(LinkBinding::for_test(132), Some(admin.key)),
        );
        assert!(
            on_state.adapter_invitation(&handle, b"short").await.is_ok(),
            "an adapter invitation was handled on a link with a handshake identity"
        );
        stop(&mut on).await;
        stop(&mut admin).await;
    }

    #[test]
    fn invitation_pacer_checks_spacing_and_hourly_allowance() {
        let mut rate = PageRate::default();
        let start = Instant::now();
        assert!(rate.take(start));
        assert!(!rate.take(start));
        for index in 1..crate::groups::BATCH_LIMIT {
            assert!(rate.take(start + SPACING * index as u32));
        }
        assert!(!rate.take(start + HOUR - SPACING));
        assert!(rate.take(start + HOUR));
    }

    #[test]
    fn invitation_burst_pacer_skips_only_the_spacing() {
        let mut rate = PageRate::default();
        let start = Instant::now();
        // A batch of requests arrives together: no spacing between them.
        assert!(rate.take_burst(start));
        assert!(rate.take_burst(start));
        for _ in 2..crate::groups::BATCH_LIMIT {
            assert!(rate.take_burst(start));
        }
        // The hour's allowance is shared and still holds.
        assert!(!rate.take_burst(start));
        assert!(rate.take_burst(start + HOUR));
        // The nearby lane in the same record still waits for the spacing.
        assert!(!rate.take(start + HOUR));
        assert!(rate.take(start + HOUR + SPACING));
    }

    #[test]
    fn invitation_clock_rejects_unset_and_rollback_until_it_catches_up() {
        let floor = sessions::CLOCK_SET_MS + MAX_WAIT_MS;
        for raw in [0, floor - 1] {
            let mut clock = Clock::new(floor, raw);
            assert!(clock.anchor.is_none());
            assert_eq!(clock.now(raw), None);
            assert_eq!(clock.now(floor), Some(floor));
            assert!(clock.now(0).unwrap() >= floor);
        }
    }

    #[test]
    fn invitation_largest_staging_file() {
        let identity = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        let group = identity.id();
        let offer = Uuid::new_v4();
        let stage = Stage {
            version: storage::version::GROUP_INVITE_STAGE,
            reference: InvitationReference {
                inviter: identity.public_key(),
                group,
                offer,
                expires_ms: u64::MAX,
                route: None,
            },
            peer: recipient.public_key(),
            phase: Phase::Accepted,
            outbound: false,
            unsolicited: false,
            signed_add: None,
            signed_offer: Some(
                Invitation::sign(
                    &identity,
                    recipient.public_key(),
                    group,
                    offer,
                    Kind::Offer,
                    &[0; 41],
                    None,
                )
                .unwrap(),
            ),
            decision: Some(
                Invitation::sign(
                    &recipient,
                    identity.public_key(),
                    group,
                    offer,
                    Kind::Accept,
                    &[0; 64],
                    None,
                )
                .unwrap(),
            ),
            page: u16::try_from(MAX_EVENTS.div_ceil(MAX_GROUP_EVENTS)).unwrap(),
            proof: vec![hex::encode([0; MAX_EVENT_WIRE]); MAX_EVENTS - 1],
            preview: Some(json!({
                "former":"removed",
                "name": "n".repeat(pathweft_core::group::MAX_EVENT_WIRE),
                "channel": "c".repeat(pathweft_core::MAX_CHANNEL_BYTES),
                "members": vec![recipient.id(); pathweft_core::group::MAX_MEMBERS]
            })),
            internet_sent: true,
        };
        let bytes = serde_json::to_vec(&stage).unwrap();
        println!("invitation staging bytes: {}", bytes.len());
        assert!(bytes.len() <= STAGE_BYTES);
    }
}
