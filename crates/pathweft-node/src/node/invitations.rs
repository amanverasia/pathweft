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
use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

pub(super) const PREFIX: &[u8] = b"PGI1 ";
pub(super) const ADAPTER_PREFIX: &[u8] = b"PGIA1 ";

/// A D-38 cutoff refusal. It keeps the same wire outcome as any refused exchange, but the
/// caller does not record it as a rejected packet or emit a rejection event.
#[derive(Debug)]
pub(super) struct SilentInvitationRefusal;

impl std::fmt::Display for SilentInvitationRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "unsolicited invitation expires before the closed-invitation cutoff; \
             the owner must import it",
        )
    }
}

impl std::error::Error for SilentInvitationRefusal {}

pub(super) fn is_silent_refusal(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<SilentInvitationRefusal>().is_some())
}
const SPACING: Duration = Duration::from_millis(groupnet::EXCHANGE_INTERVAL_MS);
const HOUR: Duration = Duration::from_secs(60 * 60);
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
        }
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

#[derive(Default)]
struct PageRate(VecDeque<Instant>);

impl PageRate {
    /// Requests taken within the last hour.
    fn within_hour(&self, now: Instant) -> usize {
        self.0
            .iter()
            .filter(|old| now.duration_since(**old) < HOUR)
            .count()
    }

    fn allows(&self, now: Instant) -> bool {
        self.within_hour(now) < crate::groups::BATCH_LIMIT
            && self
                .0
                .back()
                .is_none_or(|last| now.duration_since(*last) >= SPACING)
    }

    /// The hourly allowance only, for requests that arrive over the internet: a relay may
    /// deliver a batch at once, so the spacing between two exchanges does not apply.
    fn allows_burst(&self, now: Instant) -> bool {
        self.within_hour(now) < crate::groups::BATCH_LIMIT
    }

    /// Nearby exchanges: the hourly allowance and the spacing.
    fn take(&mut self, now: Instant) -> bool {
        self.record(now, true)
    }

    /// Internet requests: the hourly allowance only, in the same record as nearby ones.
    fn take_burst(&mut self, now: Instant) -> bool {
        self.record(now, false)
    }

    fn record(&mut self, now: Instant, spacing: bool) -> bool {
        self.0.retain(|old| now.duration_since(*old) < HOUR);
        let allowed = if spacing {
            self.allows(now)
        } else {
            self.allows_burst(now)
        };
        if allowed {
            self.0.push_back(now);
        }
        allowed
    }
}

fn pace_with(rates: &Mutex<BTreeMap<NodeId, PageRate>>, peer: NodeId, spacing: bool) -> Result<()> {
    let now = Instant::now();
    let mut rates = rates.lock().unwrap();
    rates.retain(|_, rate| {
        rate.0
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

/// The internet lane: a relay may deliver several requests together after a phone was
/// offline, so only the hourly allowance applies. It is the same per-peer record as `pace`,
/// so both lanes together stay within `BATCH_LIMIT` an hour.
fn pace_internet(rates: &Mutex<BTreeMap<NodeId, PageRate>>, peer: NodeId) -> Result<()> {
    pace_with(rates, peer, false)
}

pub(super) struct Invitations {
    /// Open invitations by group and offer (E-74): one inbound per group, or up to
    /// `MAX_GROUP_INVITATIONS` outbound ones, each to another person.
    stages: Mutex<BTreeMap<(NodeId, Uuid), Stage>>,
    closed: Mutex<BTreeMap<(NodeId, Uuid), Stage>>,
    unreadable: AtomicUsize,
    /// Unsolicited offers refused by the D-38 cutoff since this node started. A count only:
    /// nothing about the sender is kept, and no file is written.
    refused: AtomicUsize,
    clock: Mutex<Clock>,
    pub(super) operations: tokio::sync::Mutex<()>,
    inbound_rate: Mutex<BTreeMap<NodeId, PageRate>>,
    outbound_rate: Mutex<BTreeMap<NodeId, PageRate>>,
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
        for map in [&self.inbound_rate, &self.outbound_rate] {
            for rate in map.lock().unwrap().values_mut() {
                for time in &mut rate.0 {
                    *time -= elapsed;
                }
            }
        }
    }

    pub(super) fn new() -> Self {
        Self {
            stages: Mutex::default(),
            closed: Mutex::default(),
            unreadable: AtomicUsize::new(0),
            refused: AtomicUsize::new(0),
            clock: Mutex::new(Clock::new(0, 0)),
            operations: tokio::sync::Mutex::new(()),
            inbound_rate: Mutex::default(),
            outbound_rate: Mutex::default(),
            polls: tokio::sync::Mutex::new(()),
            pending_reply: Mutex::default(),
            adapter_ready: Notify::new(),
            internet: Mutex::default(),
        }
    }

    pub(super) fn needs_contact(&self, peer: NodeId) -> bool {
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

enum InvitationLink<'a> {
    Protected(&'a mut ProtectedStream<TcpStream>),
    Direct(&'a mut TcpStream),
}

impl InvitationLink<'_> {
    async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        match self {
            Self::Protected(link) => link.send_data(bytes).await,
            Self::Direct(stream) => wire::write_bytes(*stream, bytes).await,
        }
    }

    async fn receive(&mut self) -> Result<Vec<u8>> {
        match self {
            Self::Protected(link) => link
                .recv_data()
                .await?
                .context("invitation connection closed"),
            Self::Direct(stream) => wire::read_bytes(*stream).await,
        }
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
        let old = self
            .invitations
            .stages
            .lock()
            .unwrap()
            .insert((group, offer), stage);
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
        let evicted = if was_closed {
            None
        } else {
            self.groups.admission.close_invitation(marker, now)?
        };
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
        if stage.unsolicited && stage.reference.expires_ms <= self.groups.admission.closed_cutoff()
        {
            self.invitations.refused.fetch_add(1, Ordering::Relaxed);
            return Err(anyhow::Error::new(SilentInvitationRefusal));
        }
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
        for marker in self.groups.admission.closed_invitations() {
            let path = self.closed_stage_path(marker)?;
            match self.read_stage(&path, marker.group) {
                Ok(Some(stage)) if stage.marker() == marker && !stage.open() => {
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
                stage.version == 2 && stage.group() == group && stage.proof.len() < MAX_EVENTS,
                "invalid invitation staging file"
            );
            ensure!(
                stage.outbound || stage.signed_add.is_none(),
                "inbound stage holds a signed add"
            );
        }
        Ok(stage)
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
        Ok(())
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
        if self.protected_links
            && self.discovery.is_some()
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
            !stranger || self.protected_links,
            "a stranger invitation requires Protected Links"
        );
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
            version: 2,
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
        ensure!(
            self.protected_links
                || self.contact(&reference.inviter.node_id()) == Some(reference.inviter),
            "a stranger invitation requires Protected Links"
        );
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
            version: 2,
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
        match self.identity.open_authenticated(key, &packet)? {
            Payload::GroupInvitation(invite) => Ok(invite),
            _ => bail!("expected an invitation packet"),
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
            InvitationLink::Protected(link),
            initial,
            InvitationBinding::Protected(context.binding()),
        )
        .await
    }

    pub(super) async fn serve_direct_contact_invitation(
        &self,
        stream: &mut TcpStream,
        initial: &[u8],
    ) -> Result<()> {
        self.invite_guard()?;
        let client: [u8; 32] = initial.try_into().context("invalid invitation challenge")?;
        let server = *pathweft_core::random_secret();
        wire::write_bytes(stream, &server).await?;
        let mut challenges = [0; 64];
        challenges[..32].copy_from_slice(&client);
        challenges[32..].copy_from_slice(&server);
        let initial = wire::read_bytes(stream).await?;
        self.serve_invite_exchange(
            InvitationLink::Direct(stream),
            &initial,
            InvitationBinding::DirectContact(&challenges),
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
        ensure!(
            !matches!(binding, InvitationBinding::DirectContact(_)) || pinned.is_some(),
            "direct contact invitation requires a pinned contact"
        );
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
            self.invitations
                .inbound_rate
                .lock()
                .unwrap()
                .get(&peer)
                .is_none_or(|rate| rate.allows(Instant::now())),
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
        pace(&self.invitations.inbound_rate, peer)?;
        Ok((key, proof))
    }

    async fn answer_invite(
        &self,
        key: PublicKey,
        proof: &Invitation,
        bytes: &[u8],
        binding: InvitationBinding<'_>,
    ) -> Result<Vec<Vec<u8>>> {
        let request = self.open_invite_packet(bytes, key)?;
        let body = self.verify_invite(&request, proof, key)?;
        let responses = self
            .process_invitation(key, request, &body, internet::Lane::Nearby)
            .await?;
        self.refuse_blocked(&key.node_id())?;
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
        self.invite_guard()?;
        let key = handle
            .context()
            .direct_contact()
            .context("unconfirmed invitation adapter")?;
        ensure!(self.group_contact(key.node_id())? == key, "contact changed");
        let (id, reply, packets) = read_adapter_batch(bytes)?;
        if reply {
            let mut pending = self.invitations.pending_reply.lock().unwrap();
            if let Some(waiter) = pending.take_if(|p| p.id == id && p.link == handle.id()) {
                let _ = waiter.answer.send(packets);
            }
            return Ok(());
        }
        let binding = InvitationBinding::Protected(handle.context().binding());
        let (source, proof) = self.check_invite_proof(&packets[0], binding)?;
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
        let result = timeout(BLE_HANDSHAKE_TIMEOUT, async {
            handle.send_frame(frame).await?;
            let packets = receive.await?;
            ensure!(
                packets.len() == count + 1,
                "unexpected invitation response count"
            );
            self.check_invite_answer(stage, binding, &packets)
        })
        .await;
        self.invitations.pending_reply.lock().unwrap().take();
        result?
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
            if self.protected_links {
                let _permit = self.links.try_acquire_established(LinkClass::OutboundTcp)?;
                let handshake = self.links.try_acquire_handshake(LinkClass::OutboundTcp)?;
                let stream = TcpStream::connect(route).await?;
                let mut link =
                    ProtectedStream::connect_initiator(stream, self.links.auth_config(None))
                        .await?;
                drop(handshake);
                let context = link.context();
                self.run_invite_exchange(
                    InvitationLink::Protected(&mut link),
                    stage,
                    request,
                    InvitationBinding::Protected(context.binding()),
                )
                .await
            } else {
                ensure!(
                    self.contact(&stage.peer.node_id()) == Some(stage.peer),
                    "direct contact invitation requires a pinned contact"
                );
                let mut stream = TcpStream::connect(route).await?;
                let client = *pathweft_core::random_secret();
                let mut first = PREFIX.to_vec();
                first.extend_from_slice(&client);
                wire::write_bytes(&mut stream, &first).await?;
                let server: [u8; 32] = wire::read_bytes(&mut stream)
                    .await?
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("invalid invitation challenge"))?;
                let mut challenges = [0; 64];
                challenges[..32].copy_from_slice(&client);
                challenges[32..].copy_from_slice(&server);
                self.run_invite_exchange(
                    InvitationLink::Direct(&mut stream),
                    stage,
                    request,
                    InvitationBinding::DirectContact(&challenges),
                )
                .await
            }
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
        let mut first = if matches!(binding, InvitationBinding::Protected(_)) {
            PREFIX.to_vec()
        } else {
            Vec::new()
        };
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
                    version: 2,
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
                        || matches!(s.phase, Phase::Declined | Phase::NeedsAdmin)
                            && request.packet_kind == Kind::Decline
                        || s.phase == Phase::Stale && request.packet_kind == Kind::Accept)
            })
            .context("no matching outgoing invitation")?;
        self.require_live(stage.reference.expires_ms, now)?;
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
                ensure!(
                    &body[..64] == stage.decision_body(owner)?.as_slice(),
                    "decline refers to another invitation or add"
                );
                if stage.phase == Phase::Declined {
                    return Ok(vec![self.sign_invite(&stage, Kind::Closed, &body[..64])?]);
                }
                self.groups.admission.save_invitation_clock_floor(now)?;
                let leave = body
                    .get(64..)
                    .filter(|wire| !wire.is_empty())
                    .map(hex::encode);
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
                let response = vec![self.sign_invite(&stage, kind, &body[..64])?];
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
        let pinned = self.contact(&stage.peer.node_id()) == Some(stage.peer);
        if !self.protected_links && !pinned {
            return Ok(());
        }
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
        let responses = if let Some(route) = route {
            pace(&self.invitations.outbound_rate, peer)?;
            self.exchange_invite(&stage, route, request).await?
        } else {
            if pinned && self.protected_links {
                self.seek_group_adapter(peer).await;
            }
            match self
                .links
                .group_adapter(peer)
                .filter(|_| pinned && self.protected_links)
            {
                Some((_, handle)) => {
                    pace(&self.invitations.outbound_rate, peer)?;
                    self.exchange_adapter_invite(handle, &stage, request)
                        .await?
                }
                // 5C (A8.1): no route and no adapter: the request goes over the internet, and
                // its answer comes back as a separate packet.
                None => return self.internet_invite_request(&stage, request).await,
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
        if stage.open() {
            self.save_stage(stage)
        } else {
            self.close_stage(stage, now)
        }
    }

    pub(super) async fn invitation_worker(self: Arc<Self>) {
        if self.public_relay {
            return std::future::pending().await;
        }
        let mut ticks = interval(SPACING);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        ticks.tick().await;
        loop {
            tokio::select! {
                _ = ticks.tick() => {},
                // The next scheduled pass should fall after the spacing of this exchange.
                // Otherwise a quick Accept just after a Fetch can miss the next tick.
                _ = self.invitations.adapter_ready.notified() => {
                    ticks.reset();
                },
            }
            self.invitation_pass().await;
        }
    }

    pub(super) async fn invitation_pass(&self) {
        if self.public_relay {
            return;
        }
        let stages = {
            let _operation = self.invitations.operations.lock().await;
            let Ok(now) = self.invite_now() else { return };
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
                return;
            }
            self.invitations
                .stages
                .lock()
                .unwrap()
                .values()
                .cloned()
                .collect::<Vec<_>>()
        };
        let closed = self
            .invitations
            .closed
            .lock()
            .unwrap()
            .values()
            .filter(|stage| !stage.outbound && stage.decision.is_some())
            .cloned()
            .collect::<Vec<_>>();
        for stage in stages.into_iter().chain(closed) {
            let _ = self.poll_invitation(&stage).await;
        }
        // Tracks of stages that closed are no longer useful; do this with no lock held.
        self.invitations.trim_tracks();
    }
}

mod internet;
#[cfg(test)]
mod several_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::tests::invitation_test_support::*;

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

    fn group_bytes(peer: &Peer, group: NodeId) -> Vec<u8> {
        fs::read(
            storage::state_path(&peer.node().state.control_socket, ".groups")
                .unwrap()
                .join(format!("{group}.json")),
        )
        .unwrap()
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
            if let Some(check) = groups.unchecked_rejoin(group, recipient.id) {
                groups
                    .complete_number_check(group, recipient.id, check, 0)
                    .await
                    .unwrap();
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
        let before = group_bytes(&r, g);
        let incoming = offer_again(&a, &r, g, false).await;
        assert_eq!(before, group_bytes(&r, g));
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
        recipient.node().state.invitation_pass().await;
        assert_eq!(
            recipient.node().state.invitations.get(group).unwrap().phase,
            Phase::Collecting
        );
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        recipient.node().state.invitation_pass().await;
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
        assert!(
            recipient
                .node()
                .state
                .poll_invitation(&incoming)
                .await
                .is_err()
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
                .map(|rate| rate.0.len())
                .sum()
        };
        let before_pass = sent(&admin);
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        admin.node().state.invitation_pass().await;
        assert_eq!(sent(&admin), before_pass);

        // A flood of offers from one contact is refused without any store write.
        let path = storage::state_path(&recipient.node().state.control_socket, ".groupstate.json")
            .unwrap();
        let before = fs::read(&path).unwrap();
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
    async fn invitation_closed_list_overflow_saves_a_cutoff_for_unsolicited_offers() {
        let mut admin = Peer::new("admin");
        let mut recipient = Peer::new("recipient");
        start(&mut admin, &[&recipient], false).await;
        start(&mut recipient, &[&admin], false).await;
        let state = &recipient.node().state;
        let now = state.invite_now().unwrap();
        let high = now + 3_600_000;
        let close = |expires_ms| {
            state
                .groups
                .admission
                .close_invitation(
                    ClosedInvitation {
                        group: Identity::generate().unwrap().id(),
                        offer: Uuid::new_v4(),
                        expires_ms,
                    },
                    now,
                )
                .unwrap()
        };
        for index in 0..MAX_INVITATIONS as u64 {
            assert!(close(high + index).is_none());
        }
        assert_eq!(state.groups.admission.closed_cutoff(), 0);
        // The ninth entry pushes out the lowest expiry, which becomes the cutoff.
        assert_eq!(close(high + 100).unwrap().expires_ms, high);
        assert_eq!(state.groups.admission.closed_cutoff(), high);
        // A later eviction raises it; a lower one never lowers it.
        assert_eq!(close(high + 200).unwrap().expires_ms, high + 1);
        assert_eq!(state.groups.admission.closed_cutoff(), high + 1);
        assert_eq!(
            state.groups.admission.closed_invitations().len(),
            MAX_INVITATIONS
        );
        stop(&mut recipient).await;
        start(&mut recipient, &[&admin], false).await;
        let state = &recipient.node().state;
        assert_eq!(state.groups.admission.closed_cutoff(), high + 1);

        // An unsolicited offer that expires below the cutoff is refused with no store write.
        let path = storage::state_path(&state.control_socket, ".groupstate.json").unwrap();
        let before = fs::read(&path).unwrap();
        let group = create(admin.node()).await;
        let low = owner(
            admin.node(),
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
        assert!(state.invitations.get(group).is_none());
        assert_eq!(fs::read(&path).unwrap(), before);
        let counts = recipient.node().status()["group_invitations"].clone();
        assert_eq!(counts["refused"], 1, "{counts}");
        assert!(!counts.to_string().contains(&admin.id.to_string()));
        assert!(
            !counts
                .to_string()
                .contains(&hex::encode(admin.key.to_bytes()))
        );

        // The owner can still import it explicitly.
        owner(
            recipient.node(),
            Request::GroupInviteImport {
                reference: low["reference"].as_str().unwrap().to_owned(),
                via: None,
            },
        )
        .await;
        let imported = state.invitations.get(group).unwrap();
        assert!(!imported.unsolicited);

        // The boundary: an expiry equal to the cutoff is refused, one above it is admitted.
        let cutoff = state.groups.admission.closed_cutoff();
        let template = imported.clone();
        let candidate = |expires_ms| {
            let mut other = template.clone();
            other.reference.group = Identity::generate().unwrap().id();
            other.reference.offer = Uuid::new_v4();
            other.reference.expires_ms = expires_ms;
            other.unsolicited = true;
            other
        };
        let before = fs::read(&path).unwrap();
        let error = state.reserve_stage(candidate(cutoff), now).unwrap_err();
        assert!(error.to_string().contains("cutoff"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(recipient.node().status()["group_invitations"]["refused"], 2);
        let edge = candidate(cutoff + 1);
        let edge_group = edge.group();
        let edge_offer = edge.offer();
        state.reserve_stage(edge, now).unwrap();
        state
            .invitations
            .stages
            .lock()
            .unwrap()
            .remove(&(edge_group, edge_offer));
        state
            .groups
            .admission
            .release_invitation(edge_group, edge_offer)
            .unwrap();
        storage::remove_private_state(
            &state.stage_path(edge_group).unwrap(),
            state.identity.id(),
            STAGE_BYTES,
        )
        .unwrap();

        // A genuine new offer with a later expiry passes.
        advance_pacing(&admin, SPACING);
        advance_pacing(&recipient, SPACING);
        let (later, _, _) = stage(&admin, &recipient, true).await;
        assert!(state.invitations.get(later).unwrap().unsolicited);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn refused_unsolicited_offers_are_one_anonymous_number() {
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
                    },
                    now,
                )
                .unwrap();
        }
        assert!(state.groups.admission.closed_cutoff() > now + 1_800_000);
        let path = storage::state_path(&state.control_socket, ".groupstate.json").unwrap();
        let before = fs::read(&path).unwrap();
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
            assert!(state.invitations.get(group).is_none());
        }
        // The refusals wrote nothing: the count is kept in memory only.
        assert_eq!(fs::read(&path).unwrap(), before);
        let counts = recipient.node().status()["group_invitations"].clone();
        assert_eq!(
            counts,
            json!({"inbound":0,"outbound":0,"closed":0,"unreadable":0,
                "refused":2,"limit":MAX_INVITATIONS,"group_limit":MAX_GROUP_INVITATIONS,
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
        assert_eq!(rows["invitations"], json!([]));
        assert_eq!(rows["refused"], 2);
        // A D-38 cutoff refusal is silent: no rejected counter, event or diagnostic.
        assert_eq!(recipient.node().status()["rejected"], 0);
        assert!(events_named(&recipient, "rejected").is_empty());
        // The in-memory count starts again at zero when the node restarts.
        stop(&mut recipient).await;
        start(&mut recipient, &[&admin, &other], false).await;
        assert_eq!(recipient.node().status()["group_invitations"]["refused"], 0);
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
        assert_eq!(incoming.invitations.get(group).unwrap().page, 1);
        for page in 1..pages {
            // At a full hourly window there is no progress until the oldest request ages out.
            let elapsed = if page % crate::groups::BATCH_LIMIT == 0 {
                HOUR
            } else {
                SPACING
            };
            advance_pacing(&admin, elapsed);
            advance_pacing(&recipient, elapsed);
            incoming.invitation_pass().await;
            let stage = incoming.invitations.get(group).unwrap();
            assert_eq!(usize::from(stage.page), page + 1);
            assert_eq!(stage.preview.is_some(), page + 1 == pages);
            assert!(stage.signed_add.is_none());
        }
        let staged = incoming.invitations.get(group).unwrap();
        assert_eq!(staged.phase, Phase::Ready);
        assert_eq!(staged.proof.len(), events.len());
        assert!(!holds_signed_add(
            &staged,
            recipient.key,
            &hex::encode(proposed.wire())
        ));
        assert!(staged.proof.len() >= RESTRICTION_RESERVE_START - MAX_GROUP_EVENTS);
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
            version: 2,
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
