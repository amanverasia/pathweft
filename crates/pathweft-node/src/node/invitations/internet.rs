//! Phase 5C (A8–A11): group invitations over internet bindings. A request is the stage's own
//! signed packet, sealed to the peer and placed in the one-shot internet queue (A2); the answer
//! comes back as a separate packet through the peer's endpoint and goes through the same checks
//! as a nearby answer. There is no `LinkProof` on this lane: the endpoint's transport check
//! binds every packet to the pinned pairwise keys of that exact contact (A9).
use super::*;
use crate::node::internet::InternetRequest;
use std::collections::BTreeSet;

/// A8.5: an unanswered internet request is sent again after these gaps (seconds), then every
/// six hours, until its answer arrives, the stage closes or the offer expires.
const REISSUE_S: [u64; 3] = [30 * 60, 2 * 60 * 60, 6 * 60 * 60];
/// A10: at most 8 proof pages of 3 events go over the internet.
pub(super) const INTERNET_PROOF_EVENTS: usize = 24;
/// 4.1 rule 3: groups of at most 8 people use the internet.
pub(super) const INTERNET_GROUP_MAX: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lane {
    Nearby,
    Internet,
}

/// A10: at most `INTERNET_PROOF_EVENTS / MAX_GROUP_EVENTS` (8) proof pages go over the internet.
fn internet_page_allowed(page: u16) -> bool {
    usize::from(page) < INTERNET_PROOF_EVENTS / MAX_GROUP_EVENTS
}

/// One sort key per open outbound offer: a delivered offer first (0), then one whose request
/// already went over the internet (1), then any other (2), and within a class the earlier expiry
/// and then the offer id. The offer id makes every key unique, so the order is total, and the
/// saved `internet_sent` flag keeps it across a restart.
fn offer_order(phase: Phase, expires_ms: u64, offer: Uuid, internet_sent: bool) -> (u8, u64, Uuid) {
    let class = match phase {
        Phase::Delivered => 0,
        Phase::Outbound if internet_sent => 1,
        _ => 2,
    };
    (class, expires_ms, offer)
}

/// Per stage, in memory: the lane of the last request, and the re-issue timer of the internet
/// request (its kind, its page for a `Fetch`, when it last went out and how often). The timer is
/// never used to decide whether an answer is wanted: the saved stage alone says that.
#[derive(Clone, Default)]
pub(super) struct Track {
    lane: Option<Lane>,
    waiting: Option<(Kind, u16, u64, usize, bool)>,
}

impl Invitations {
    /// Record the lane of the stage's last request. A nearby request leaves a track only when
    /// internet groups are in use for the peer (or one already exists), so with D-87 off nothing
    /// new is kept.
    pub(super) fn lane(&self, stage: &Stage, lane: Lane, internet: bool) {
        let key = (stage.group(), stage.offer());
        let mut tracks = self.internet.lock().unwrap();
        if lane == Lane::Nearby && !internet && !tracks.contains_key(&key) {
            return;
        }
        tracks.entry(key).or_default().lane = Some(lane);
    }

    /// The recorded lane of the stage's last request, if a track still has one.
    pub(super) fn tracked_lane(&self, group: NodeId, offer: Uuid) -> Option<Lane> {
        self.internet
            .lock()
            .unwrap()
            .get(&(group, offer))
            .and_then(|track| track.lane)
    }

    /// The sort keys of a group's open outbound offers, read under the stage lock only and
    /// without cloning their proofs.
    fn offer_keys(&self, group: NodeId) -> Vec<(u8, u64, Uuid)> {
        self.stages
            .lock()
            .unwrap()
            .values()
            .filter(|other| other.group() == group && other.outbound && other.open())
            .map(|other| {
                offer_order(
                    other.phase,
                    other.reference.expires_ms,
                    other.offer(),
                    other.internet_sent,
                )
            })
            .collect()
    }

    /// A8.5: an answer ends the re-issue schedule of this stage. This is only memory hygiene:
    /// correctness never depends on it, since the saved stage alone decides what is wanted.
    pub(super) fn clear_waiting(&self, group: NodeId, offer: Uuid) {
        if let Some(track) = self.internet.lock().unwrap().get_mut(&(group, offer)) {
            track.waiting = None;
        }
    }

    /// Tests: forget every track, as a restart does.
    #[cfg(test)]
    pub(crate) fn clear_tracks_for_test(&self) {
        self.internet.lock().unwrap().clear();
    }

    /// Forget tracks of stages that are gone. The caller holds no stage lock.
    pub(super) fn trim_tracks(&self) {
        let live: BTreeSet<(NodeId, Uuid)> = self
            .stages
            .lock()
            .unwrap()
            .keys()
            .chain(self.closed.lock().unwrap().keys())
            .copied()
            .collect();
        self.internet
            .lock()
            .unwrap()
            .retain(|key, _| live.contains(key));
    }
}

impl State {
    /// A11: the lane of the stage's last request, for the owner's invitation list. The tracked
    /// lane wins; otherwise a stage that used the internet says so even after a restart; and
    /// otherwise a stage still waiting on a request that may use the internet, with no pinned
    /// nearby route, is shown as internet. Anything else is nearby.
    pub(super) fn lane_of(&self, stage: &StageView) -> &'static str {
        if let Some(lane) = self.invitations.tracked_lane(stage.group, stage.offer) {
            return match lane {
                Lane::Internet => "internet",
                Lane::Nearby => "nearby",
            };
        }
        if stage.internet_sent {
            return "internet";
        }
        if stage.request.is_some()
            && self.internet_invite_allowed(stage).is_ok()
            && self.pinned_invite_route(stage.peer).is_none()
        {
            "internet"
        } else {
            "nearby"
        }
    }

    /// May this stage use the internet lane (A8.1, A10)? A pinned, unblocked contact reachable
    /// under 4.1 rules 1–3, a stage that holds the signed offer (an imported reference uses
    /// nearby), and for this node's own offers a group of at most 8 counting this offer and the
    /// open ones ahead of it, with the invitee and a proof of at most 24 events.
    fn internet_invite_allowed(&self, stage: &StageView) -> Result<()> {
        let peer = stage.peer.node_id();
        ensure!(
            self.contact(&peer) == Some(stage.peer) && !self.is_blocked(&peer),
            "no direct invitation route"
        );
        ensure!(self.internet_membership(peer), "no direct invitation route");
        ensure!(stage.has_signed_offer, "no direct invitation route");
        if !stage.outbound && stage.phase == Phase::Collecting {
            // A10: past the internet's page limit there is nothing more to fetch; wait for a
            // nearby meeting instead of asking for page 8 on the schedule for ever.
            ensure!(
                stage
                    .request
                    .is_some_and(|(_, page)| internet_page_allowed(page)),
                "invitation proof is too long for the internet"
            );
        }
        if stage.outbound {
            // Members, this offer and the open offers ahead of it must fit. ALL open offers
            // count, nearby ones too, because any of them may take a place. Each offer has one
            // key (class, expiry, offer): a delivered offer first, then one whose request
            // already went over the internet, then any other. "Ahead" means a smaller key,
            // computed the same way for every offer, so the order is total at any one moment
            // and exactly one offer is first. The saved flag keeps it across a restart, so a
            // sent offer still goes before an unsent one, and a nearby attempt does not
            // downgrade it.
            //
            // Because it is total, two offers never each see the other as ahead: no deadlock,
            // and at most one passes the cap when one place is left. An offer whose send is
            // still queued is re-checked before it goes, so the one that lost the order
            // withdraws instead of both filling the group.
            let mine = offer_order(
                stage.phase,
                stage.expires_ms,
                stage.offer,
                stage.internet_sent,
            );
            let ahead = self
                .invitations
                .offer_keys(stage.group)
                .into_iter()
                .filter(|key| *key < mine)
                .count();
            ensure!(
                self.group_member_count(stage.group) + 1 + ahead <= INTERNET_GROUP_MAX,
                "no direct invitation route"
            );
            ensure!(
                stage.proof_len <= INTERNET_PROOF_EVENTS,
                "invitation proof is too long for the internet"
            );
        }
        Ok(())
    }

    /// A8.1, A8.5: send the stage's current request over the internet, or wait for its
    /// re-issue time. Never waits for the answer.
    pub(super) async fn internet_invite_request(
        &self,
        stage: &Stage,
        request: Invitation,
    ) -> Result<()> {
        let kind = request.packet_kind;
        // Read the stage again: a decision may have changed since the caller looked at it.
        let stage = self
            .invitations
            .matching(stage.group(), stage.offer())
            .context("invitation is closed")?;
        let page = if kind == Kind::Fetch { stage.page } else { 0 };
        ensure!(
            stage.current_request() == Some((kind, page)),
            "invitation request changed"
        );
        self.internet_invite_allowed(&StageView::of(&stage))?;
        let peer = stage.peer.node_id();
        let decision = !stage.outbound
            && stage.decision.is_some()
            && matches!(stage.phase, Phase::Declined | Phase::NeedsAdmin);
        let now = self
            .internet_clock()
            .context("no direct invitation route")?;
        let key = (stage.group(), stage.offer());
        let attempts = {
            let tracks = self.invitations.internet.lock().unwrap();
            match tracks.get(&key).and_then(|track| track.waiting) {
                Some((k, p, sent, attempts, _)) if k == kind && p == page => {
                    let gap = REISSUE_S[(attempts - 1).min(REISSUE_S.len() - 1)];
                    // A send time later than now means the clock stepped back: count it due.
                    if sent <= now && now < sent.saturating_add(gap) {
                        return Ok(());
                    }
                    attempts
                }
                _ => 0,
            }
        };
        ensure!(
            self.internet_send_room(peer),
            "the internet queue is full for this contact"
        );
        let repeated = if decision {
            pace(&self.invitations.decision_rate, peer)?;
            false
        } else {
            self.invitations.begin_outbound_request(&stage, &request)?
        };
        // Remember on disk that this request went out, so a restart keeps the offer order and
        // the lane. The stage is read again under the lock that guards its file: a decision may
        // have changed since the caller looked. If this save fails nothing is queued.
        {
            let _operation = self.invitations.operations.lock().await;
            let mut saved = self
                .invitations
                .matching(stage.group(), stage.offer())
                .context("invitation is closed")?;
            ensure!(
                saved.current_request() == Some((kind, page)),
                "invitation request changed"
            );
            if !saved.internet_sent {
                saved.internet_sent = true;
                if saved.open() {
                    self.save_stage(saved)?;
                } else {
                    // A pending Decline is kept in the closed history.
                    self.save_closed_stage(saved)?;
                }
            }
        }
        let mut packet = self
            .identity
            .seal(stage.peer, Payload::GroupInvitation(request))?;
        packet.remaining_hops = 0;
        ensure!(
            self.queue_internet_invitation(
                packet,
                stage.group(),
                InternetRequest {
                    offer: stage.offer(),
                    kind,
                    page,
                },
            ),
            "the internet queue is full for this contact"
        );
        if decision {
            self.invitations
                .count_decline_try(stage.group(), stage.offer());
        }
        let mut tracks = self.invitations.internet.lock().unwrap();
        let track = tracks.entry(key).or_default();
        track.lane = Some(Lane::Internet);
        track.waiting = Some((kind, page, now, attempts + 1, repeated));
        Ok(())
    }

    /// A2 guard for a queued invitation request: the stage still waits on exactly this request,
    /// its offer has not expired, and it may still use the internet. Read again just before
    /// every write.
    pub(crate) fn internet_invitation_due(&self, group: NodeId, request: &InternetRequest) -> bool {
        let Some(stage) = self.invitations.matching(group, request.offer) else {
            return false;
        };
        if stage.current_request() != Some((request.kind, request.page)) {
            return false;
        }
        let Ok(now) = self.invite_now() else {
            return false;
        };
        stage.reference.expires_ms > now
            && self.internet_invite_allowed(&StageView::of(&stage)).is_ok()
    }

    /// A8.2, A8.3, A9: a plain `GroupInvitation` from a pinned internet contact with bit 1.
    /// A request gets at most one answer, through the endpoint, only to its sender; a paced or
    /// refused request gets none. An answer is matched to the request this node is waiting on.
    pub(crate) async fn internet_invitation(
        &self,
        key: PublicKey,
        packet: &Envelope,
        invite: Invitation,
    ) -> Result<()> {
        let peer = key.node_id();
        if self.public_relay
            || self.invite_guard().is_err()
            || self.is_blocked(&peer)
            || self.contact(&peer) != Some(key)
            || !self.router.lock().unwrap().confirm_delivery(packet.id)
        {
            return Ok(());
        }
        match invite.packet_kind {
            Kind::Offer | Kind::Fetch | Kind::Accept | Kind::Decline => {
                // Requests can arrive in a batch over the internet, so only the shared hourly
                // allowance applies here; nearby inbound and all outbound pacing still space.
                if !self
                    .invitations
                    .inbound_allows_internet(peer, Instant::now())
                {
                    return Ok(());
                }
                let Ok(body) = invite.verify(key, self.identity.public_key(), None) else {
                    self.invitations.record_inbound_failure(peer);
                    return Ok(());
                };
                let kind = invite.packet_kind;
                let group = invite.group;
                let offer = invite.offer;
                let page = (kind == Kind::Fetch && body.len() == 2)
                    .then(|| u16::from_be_bytes([body[0], body[1]]));
                let repeated =
                    page.is_some_and(|page| self.invitations.page_repeated(group, offer, page));
                let now = Instant::now();
                let allowed = if repeated {
                    self.invitations.inbound_small_allows(peer, now)
                } else {
                    self.invitations.inbound_honest_allows(peer, now, true)
                };
                if !allowed {
                    return Ok(());
                }
                let answers = match self
                    .process_invitation(key, invite, &body, Lane::Internet)
                    .await
                {
                    Ok(answers) => answers,
                    Err(_) => {
                        self.invitations.record_inbound_failure(peer);
                        return Ok(());
                    }
                };
                // Only accepted requests use the honest inbound allowance; repeated pages use
                // the small bound (E-143 review).
                let now = Instant::now();
                let charged = if repeated {
                    self.invitations.charge_inbound_small(peer, now)
                } else {
                    self.invitations.charge_inbound_honest(peer, now, true)
                };
                if !charged {
                    self.invitations.record_inbound_failure(peer);
                    return Ok(());
                }
                if kind == Kind::Fetch
                    && let Some(page) = page
                {
                    self.invitations.mark_page_served(group, offer, page);
                }
                for answer in answers {
                    if self.is_blocked(&peer) {
                        break;
                    }
                    let mut reply = self.identity.seal(key, Payload::GroupInvitation(answer))?;
                    reply.remaining_hops = 0;
                    self.endpoint_reply(reply, None).await?;
                }
                Ok(())
            }
            Kind::Page | Kind::Published | Kind::Stale | Kind::Closed | Kind::NeedsAdmin => {
                let _ = self.internet_invitation_answer(key, invite).await;
                Ok(())
            }
            // A9: a link proof means nothing on this lane.
            Kind::LinkProof => Ok(()),
        }
    }

    /// A8.3: an answer is taken only for the request the stage is waiting on, and then goes
    /// through the nearby answer's checks and state changes. A page is checked against the
    /// signed offer the stage already holds (A10).
    async fn internet_invitation_answer(&self, key: PublicKey, answer: Invitation) -> Result<()> {
        let stage = self
            .invitations
            .matching(answer.group, answer.offer)
            .context("no invitation for this answer")?;
        ensure!(
            !stage.outbound && stage.peer == key,
            "answer for another invitation"
        );
        // The saved stage alone decides which answer is wanted: its current request, the page
        // index, the page digest and the decision body allow exactly one. The in-memory track is
        // only the re-issue timer (A8.5), so a restart or a stale timer never drops a valid one.
        let Some((waiting, _)) = stage.current_request() else {
            bail!("no request waits for this answer");
        };
        let decision = !stage.outbound
            && stage.decision.is_some()
            && matches!(stage.phase, Phase::Declined | Phase::NeedsAdmin);
        let repeated = self
            .invitations
            .internet
            .lock()
            .unwrap()
            .get(&(stage.group(), stage.offer()))
            .and_then(|track| track.waiting)
            .is_some_and(|(kind, _, _, _, repeated)| kind == waiting && repeated);
        ensure!(
            matches!(
                (waiting, answer.packet_kind),
                (Kind::Fetch, Kind::Page)
                    | (Kind::Accept, Kind::Published | Kind::Stale)
                    | (Kind::Decline, Kind::Closed | Kind::NeedsAdmin)
            ),
            "answer does not match the request"
        );
        if answer.packet_kind == Kind::Page {
            // A10: at most 8 pages of 3 events go over the internet. An inviter could sign
            // further valid-looking pages, each costing a file save, so refuse them here.
            ensure!(
                internet_page_allowed(stage.page),
                "invitation proof is too long for the internet"
            );
        }
        let responses = if waiting == Kind::Fetch {
            vec![
                stage
                    .signed_offer
                    .clone()
                    .context("waiting for the signed invitation")?,
                answer,
            ]
        } else {
            vec![answer]
        };
        let applied = self.apply_invite_answer(&stage, waiting, &responses).await;
        if applied.is_ok() {
            if !decision {
                self.invitations
                    .record_outbound_progress(stage.peer.node_id(), repeated);
            }
            // The next request (the next page, or the decision) may go out at once.
            self.invitations.clear_waiting(stage.group(), stage.offer());
            self.invitations.adapter_ready.notify_one();
        } else if !decision {
            self.invitations.record_outbound_small(stage.peer.node_id());
        }
        applied
    }
}
