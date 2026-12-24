//! Offline invitation transitions. Supply Unix seconds at every boundary.
//! Subscribe using snapshot() before sharing or publishing returned work.
use super::{
    core_adapter::VerifiedControl,
    transport_store::{Key, Sensitive, State, TransportStore},
};
use anyhow::{Result, anyhow, bail, ensure};
use pathweft_core::{
    PublicKey,
    internet::{
        keys::{Purpose, Secret},
        records::{Body, InternetInvite, TransportDescriptor as Descriptor},
    },
    verification_code,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

#[derive(Serialize)]
pub struct Preview {
    pub identity: PublicKey,
    pub verification_code: String,
    pub relays: Vec<String>,
    pub expires: u64,
}
impl Preview {
    pub(super) fn new(
        owner: PublicKey,
        identity: PublicKey,
        relays: Vec<String>,
        expires: u64,
    ) -> Result<Self> {
        Ok(Self {
            identity,
            verification_code: verification_code(&owner, &identity)?,
            relays,
            expires,
        })
    }
}
#[derive(Serialize)]
pub struct Request {
    pub id: Key,
    /// The invite this request came through (design 4.8).
    pub invite: Key,
    pub preview: Preview,
}
pub struct InviteSummary {
    pub id: Key,
    pub expires: u64,
    pub requests: usize,
}
pub struct Created {
    pub id: Key,
    pub text: Zeroizing<String>,
    pub expires: u64,
    pub inbox: Key,
}
pub struct ControlWork {
    pub relays: Vec<String>,
    pub recipient: Key,
    pub signer: Secret,
    pub body: Body,
}
pub trait ControlSink {
    fn submit(&mut self, work: ControlWork) -> Result<()>;
}
impl ControlSink for Vec<ControlWork> {
    fn submit(&mut self, work: ControlWork) -> Result<()> {
        self.push(work);
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Pending {
    expires: u64,
    pub pin: PublicKey,
    id: Key,
    author: Key,
    intro: Vec<u8>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Invitation {
    pub id: Key,
    pub generation: u64,
    pub inbox: Key,
    pub expires: u64,
    pub signed: Sensitive,
    pub requests: Vec<Pending>,
    /// Declined introductions (hash) and identities, kept until the invite
    /// expires so the importer's durable retries cannot resurrect them.
    #[serde(default)]
    declined: Vec<[u8; 32]>,
    #[serde(default)]
    declined_pins: Vec<PublicKey>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Exchange {
    pub pin: PublicKey,
    pub expires: u64,
    pub phase: Phase,
    /// When `Phase::Import` was started for a contact that already had a live
    /// binding, the rotated descriptor awaiting approval. It is kept apart
    /// from the contact's live `ours`/`overlap`/`seal` (which stay untouched)
    /// until the peer's approval verifies, and dropped with the exchange on
    /// expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_ours: Option<super::descriptors::Signed>,
    /// E-90: on a `Reply` exchange for a contact that was live at approval,
    /// the peer descriptor it replaced, restored by our own expiry if the
    /// peer never confirms (it may have been offline and dropped the
    /// exchange). Never restored from anything a peer or relay sends.
    /// Ignored by older binaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_peer: Option<super::descriptors::Signed>,
    /// Our generation at that approval: the key the peer still holds for us,
    /// used to seal the repair update after a restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_ours_generation: Option<u64>,
}
#[derive(Serialize, Deserialize)]
pub(super) enum Phase {
    Import { invite: Sensitive, intro: Vec<u8> },
    Accepted { approval: Vec<u8> },
    Reply { approval: Vec<u8> },
}
impl State {
    pub fn busy(&self, pin: PublicKey) -> bool {
        self.exchanges
            .iter()
            .any(|e| e.pin == pin && !matches!(e.phase, Phase::Accepted { .. }))
    }
    pub fn expire(&mut self, now: u64) -> bool {
        let mut dirty = false;
        self.invites.retain(|i| {
            dirty |= i.expires <= now;
            i.expires > now
        });
        for invite in &mut self.invites {
            invite.requests.retain(|r| {
                dirty |= r.expires <= now;
                r.expires > now
            });
        }
        self.exchanges.retain(|e| {
            if e.expires > now {
                return true;
            }
            dirty = true;
            if !matches!(e.phase, Phase::Accepted { .. })
                && let Some(c) = self.contacts.get_mut(&e.pin)
            {
                // An unanswered import whose rotated descriptor is still
                // pending never touched the live binding: dropping the
                // exchange leaves `ours`, `overlap`, `seal`, `authorized`
                // and `incomplete` exactly as they were. Without a pending
                // descriptor the import owned the contact, so expiry tears
                // it down as before. After a reply the peer may already be
                // active, so a late confirmation must still land.
                if matches!(e.phase, Phase::Import { .. }) {
                    if e.pending_ours.is_none() {
                        c.incomplete = true;
                        c.authorized = false;
                        c.ours = None;
                        c.overlap.clear();
                        c.confirm_update();
                    }
                } else if let Some(prev) = e.prev_peer.clone()
                    && prev
                        .live(now)
                        .is_ok_and(|d| d.identity == e.pin && d.target == self.owner.node_id())
                    && c.authorized
                    && !c.blocked
                    && c.setup_stop != Some(true)
                    && c.ours.is_some()
                    && c.repair_candidates.last().is_some_and(|cand| {
                        c.peer.as_ref().is_some_and(|p| {
                            p.bytes == cand.peer.bytes && p.created == cand.peer.created
                        })
                    })
                {
                    // E-90 repair: the peer never confirmed within the invite
                    // lifetime (it may have been offline and dropped its
                    // exchange, keeping the previous key). Restore exactly
                    // the descriptor this approval replaced, keep the contact
                    // authorized and live, and send our new descriptor as a
                    // normal update sealed with the generation the peer
                    // knows, retried by the existing back-off. Our old
                    // receiving key stays in `overlap` (added at approval).
                    // The approved new peer descriptor stays as the repair
                    // candidate for a confirmation that is merely late.
                    c.peer = Some(prev);
                    c.incomplete = false;
                    c.authorized = true;
                    c.seal = e
                        .prev_ours_generation
                        .or_else(|| c.overlap.last().map(|(g, _, _)| *g));
                    c.start_update(now);
                } else {
                    c.incomplete = true;
                }
            }
            false
        });
        for c in self.contacts.values_mut() {
            c.overlap.retain(|(_, end, _)| {
                dirty |= *end <= now;
                *end > now
            });
            if c.pending_offer.as_ref().is_some_and(|p| p.expires <= now) {
                c.pending_offer = None;
                dirty = true;
            }
            let before = c.repair_candidates.len();
            c.repair_candidates
                .retain(|cand| !cand.peer.historical().is_ok_and(|d| d.expires <= now));
            dirty |= c.repair_candidates.len() != before;
        }
        dirty
    }
    pub fn work(&self, d: &Descriptor, generation: u64, body: Body) -> Result<ControlWork> {
        Ok(ControlWork {
            relays: d.relays.clone(),
            recipient: d.receiving_key,
            signer: self
                .derive(Purpose::Pairwise(d.identity.node_id()), generation)?
                .0,
            body,
        })
    }
    fn introduction(
        &self,
        i: &InternetInvite,
        generation: u64,
        intro: Vec<u8>,
    ) -> Result<ControlWork> {
        Ok(ControlWork {
            relays: i.relays.clone(),
            recipient: i.dedicated_inbox_key,
            signer: self
                .derive(Purpose::Pairwise(i.identity.node_id()), generation)?
                .0,
            body: Body::Introduction(intro),
        })
    }
    /// Record an introduction for an open invite. Returns whether anything was added.
    fn request(
        &mut self,
        s: &TransportStore,
        inbox: Key,
        author: Key,
        b: Vec<u8>,
        now: u64,
    ) -> Result<bool> {
        let idx = self
            .invites
            .iter()
            .position(|i| i.inbox == inbox)
            .ok_or(anyhow!("closed invite"))?;
        let i = &self.invites[idx];
        if i.requests
            .iter()
            .any(|r| r.intro == b && r.author == author)
            || i.declined.contains(&intro_hash(&b))
        {
            return Ok(false);
        }
        ensure!(
            i.requests.len() < 4
                && self.invites.iter().map(|i| i.requests.len()).sum::<usize>() < 16,
            "request limit"
        );
        let intro = Body::Introduction(b);
        let d = intro.verify_intro(&i.signed.0, author, now)?;
        if i.declined_pins.contains(&d.identity) {
            return Ok(false);
        }
        self.allowed(d.identity)?;
        ensure!(
            d.mode == 1 && !i.requests.iter().any(|r| r.pin == d.identity),
            "duplicate or mode"
        );
        if let Some(c) = self.contacts.get(&d.identity) {
            c.check(&d)?;
        }
        let Body::Introduction(intro) = intro else {
            unreachable!()
        };
        self.invites[idx].requests.push(Pending {
            expires: d.expires,
            pin: d.identity,
            id: *(s.random)(),
            author,
            intro,
        });
        Ok(true)
    }
}
/// Minimum seconds between unsolicited echoes to one contact. The control id
/// of an unchanged echo repeats, so the publisher may delay it up to the
/// hour-long control lifetime; recovery is slower but amplification bounded.
pub(super) const ECHO_INTERVAL: u64 = 600;
/// Clock skew allowed between a peer's echo and our update start: the
/// spec's gift-wrap skew allowance S.
const CONFIRM_SKEW: u64 = 900;
fn intro_hash(b: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(b).into()
}
fn import(text: &str, now: u64) -> Result<(InternetInvite, Sensitive)> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    ensure!(text.len() <= 4096, "invite too long");
    let i = InternetInvite::import(text, now)?;
    Ok((
        i,
        Sensitive(Zeroizing::new(
            URL_SAFE_NO_PAD.decode(text.rsplit('/').next().unwrap())?,
        )),
    ))
}
impl TransportStore {
    pub async fn invite_create(&self, relays: Vec<String>, ttl: u64, now: u64) -> Result<Created> {
        self.invite_create_with_secret(relays, ttl, true, now).await
    }
    pub async fn invite_create_with_secret(
        &self,
        relays: Vec<String>,
        ttl: u64,
        secret: bool,
        now: u64,
    ) -> Result<Created> {
        self.transaction(now, true, move |s, st| {
            ensure!((1..=86400).contains(&ttl), "invite lifetime");
            let id = *(s.random)();
            ensure!(!st.invites.iter().any(|i| i.id == id), "invite collision");
            let generation = st.next(format!("invite:{}", hex::encode(id)))?;
            let inbox = st.derive(Purpose::Invite(id), generation)?.1;
            let expires = now.saturating_add(ttl);
            let i = InternetInvite {
                identity: st.owner,
                invite_id: id,
                dedicated_inbox_key: inbox,
                relays,
                capabilities: s.capabilities(),
                created: now,
                expires,
                secret: secret.then(s.random),
            };
            st.invites.push(Invitation {
                id,
                generation,
                inbox,
                expires,
                signed: Sensitive(i.sign(&s.id, now)?),
                requests: vec![],
                declined: vec![],
                declined_pins: vec![],
            });
            Ok(Created {
                id,
                text: i.export(&s.id, now)?,
                expires,
                inbox,
            })
        })
        .await
    }
    pub async fn invite_inspect(&self, text: &str, now: u64) -> Result<Preview> {
        let (i, _) = import(text, now)?;
        self.transaction(now, false, move |_, st| {
            ensure!(i.identity != st.owner, "own invite");
            st.allowed(i.identity)?;
            // An invite from an already-saved contact may be accepted
            // again (a fresh, rotated pairing): only an exchange still
            // in flight for this pin blocks a new one (an Accepted
            // exchange is the finished first pairing, kept for duplicates).
            ensure!(!st.busy(i.identity), "existing exchange");
            Preview::new(st.owner, i.identity, i.relays, i.expires)
        })
        .await
    }
    /// Explicit acceptance of the previewed identity and its relay set.
    pub async fn invite_accept(
        &self,
        text: &str,
        pin: PublicKey,
        relays: Vec<String>,
        now: u64,
    ) -> Result<ControlWork> {
        let (i, invite) = import(text, now)?;
        self.transaction(now, true, move |s, st| {
            ensure!(
                i.identity == pin && !st.busy(pin),
                "pin conflict or existing exchange"
            );
            st.exchanges
                .retain(|e| !(e.pin == pin && matches!(e.phase, Phase::Accepted { .. })));
            st.allowed(pin)?;
            if let Some(c) = st.contacts.get_mut(&pin) {
                c.setup_stop = Some(false);
                c.offer = None;
            }
            // A live contact keeps its current descriptor, overlap and seal
            // until the peer approves: build the rotated descriptor apart
            // and park it on the exchange. Only a contact without a live
            // binding issues straight into `ours`.
            let live = st
                .contacts
                .get(&pin)
                .is_some_and(|c| c.current(now).is_ok());
            let (d, pending_ours, signed_ours) = if live {
                let generation = st.next(format!("pair:{pin}"))?;
                let receiving_key = st.derive(Purpose::Pairwise(pin.node_id()), generation)?.1;
                let d = Descriptor {
                    identity: st.owner,
                    target: pin.node_id(),
                    mode: 1,
                    generation,
                    sequence: 1,
                    receiving_key,
                    relays,
                    capabilities: s.capabilities(),
                    created: now,
                    expires: now.saturating_add(30 * 86400),
                };
                let bytes = d.sign(&s.id, now)?;
                let pending = super::descriptors::Signed {
                    bytes: bytes.clone(),
                    created: now,
                };
                (d, Some(pending), bytes)
            } else {
                let d = st.issue(s, pin, relays, true, now)?;
                let bytes = d.sign(&s.id, now)?;
                (d, None, bytes)
            };
            let Body::Introduction(intro) = Body::introduction(&invite.0, &signed_ours, now)?
            else {
                unreachable!()
            };
            st.exchanges.push(Exchange {
                pin,
                expires: i.expires,
                phase: Phase::Import {
                    invite,
                    intro: intro.clone(),
                },
                pending_ours,
                prev_peer: None,
                prev_ours_generation: None,
            });
            st.introduction(&i, d.generation, intro)
        })
        .await
    }
    pub async fn invite_revoke(&self, id: Key, now: u64) -> Result<()> {
        self.transaction(now, true, move |_, st| {
            st.invites.retain(|i| i.id != id);
            Ok(())
        })
        .await
    }
    pub async fn invites(&self, now: u64) -> Result<Vec<InviteSummary>> {
        self.transaction(now, false, |_, st| {
            Ok(st
                .invites
                .iter()
                .map(|i| InviteSummary {
                    id: i.id,
                    expires: i.expires,
                    requests: i.requests.len(),
                })
                .collect())
        })
        .await
    }
    pub async fn request_approve(&self, id: Key, now: u64) -> Result<ControlWork> {
        let relays = self
            .transaction(now, false, move |_, st| {
                let i = st
                    .invites
                    .iter()
                    .find(|i| i.requests.iter().any(|r| r.id == id))
                    .ok_or(anyhow!("unknown request"))?;
                Ok(InternetInvite::decode(&i.signed.0, now)?.relays)
            })
            .await?;
        self.request_decide(id, Some(relays), now)
            .await?
            .ok_or(anyhow!("unknown request"))
    }
    pub async fn requests(&self, now: u64) -> Result<Vec<Request>> {
        self.transaction(now, false, move |_, st| {
            let mut out = vec![];
            for i in &st.invites {
                for r in &i.requests {
                    let d = Body::Introduction(r.intro.clone()).verify_intro(
                        &i.signed.0,
                        r.author,
                        now,
                    )?;
                    out.push(Request {
                        id: r.id,
                        invite: i.id,
                        preview: Preview::new(st.owner, r.pin, d.relays, i.expires.min(d.expires))?,
                    })
                }
            }
            Ok(out)
        })
        .await
    }
    /// None declines silently. Some approves the request's relays and supplies ours.
    pub async fn request_decide(
        &self,
        id: Key,
        approve: Option<Vec<String>>,
        now: u64,
    ) -> Result<Option<ControlWork>> {
        self.transaction(now, true, move |s, st| {
            let idx = st
                .invites
                .iter()
                .position(|i| i.requests.iter().any(|r| r.id == id))
                .ok_or(anyhow!("unknown request"))?;
            let i = &mut st.invites[idx];
            let r = i
                .requests
                .remove(i.requests.iter().position(|r| r.id == id).unwrap());
            let Some(relays) = approve else {
                // Decline reveals nothing and stays declined until expiry.
                if i.declined.len() >= 16 {
                    i.declined.remove(0);
                    i.declined_pins.remove(0);
                }
                i.declined.push(intro_hash(&r.intro));
                i.declined_pins.push(r.pin);
                return Ok(None);
            };
            // The importer only accepts the relays it was invited with.
            ensure!(
                relays == InternetInvite::decode(&i.signed.0, now)?.relays,
                "approval relays must match the invite"
            );
            let i = st.invites.remove(idx);
            let intro = Body::Introduction(r.intro);
            let d = intro.verify_intro(&i.signed.0, r.author, now)?;
            ensure!(!st.busy(r.pin), "existing exchange");
            // E-90: a contact live before this approval keeps its previous
            // peer descriptor for a possible restore at expiry, and its
            // generation for sealing the repair update.
            let was_live = st
                .contacts
                .get(&r.pin)
                .is_some_and(|c| c.current(now).is_ok());
            let prev_peer = if was_live {
                st.contacts[&r.pin].peer.clone()
            } else {
                None
            };
            // HIGH2: record the generation whose key the peer actually knows
            // for us -- `seal_generation`, not bare `ours.generation`, when an
            // earlier update of ours is still unconfirmed.
            let prev_ours_generation = if was_live {
                let c = &st.contacts[&r.pin];
                c.ours
                    .as_ref()
                    .and_then(|o| o.historical().ok())
                    .map(|o| c.seal_generation(&o))
            } else {
                None
            };
            let ours = st.issue(s, r.pin, relays, true, now)?;
            let ours_bytes = ours.sign(&s.id, now)?;
            let Body::Approval(approval) = intro.approval(&ours_bytes, now)? else {
                unreachable!()
            };
            let Body::Introduction(b) = intro else {
                unreachable!()
            };
            // Verified transcript header: version, invite ID, hash and descriptor length.
            {
                let c = st.contacts.get_mut(&r.pin).unwrap();
                let peer_bytes = b[67..b.len() - 32].to_vec();
                c.accept(&d, peer_bytes.clone())?;
                if was_live {
                    c.push_repair_candidate(super::descriptors::RepairCandidate {
                        peer: super::descriptors::Signed {
                            created: d.created,
                            bytes: peer_bytes,
                        },
                        ours: super::descriptors::Signed {
                            created: ours.created,
                            bytes: ours_bytes.clone(),
                        },
                    });
                }
                c.proposed = None;
                // The peer holds our just-issued descriptor from the approval
                // itself; sealing the next update with the pre-rotation key
                // would name a signer the peer no longer accepts.
                c.confirm_update();
            }
            st.exchanges
                .retain(|e| !(e.pin == r.pin && matches!(e.phase, Phase::Accepted { .. })));
            st.exchanges.push(Exchange {
                pin: r.pin,
                expires: i.expires,
                phase: Phase::Reply {
                    approval: approval.clone(),
                },
                pending_ours: None,
                prev_peer,
                prev_ours_generation,
            });
            Ok(Some(st.work(
                &d,
                ours.generation,
                Body::Approval(approval),
            )?))
        })
        .await
    }
    pub async fn retries(&self, now: u64) -> Result<Vec<ControlWork>> {
        Ok(self
            .retries_by_contact(now)
            .await?
            .into_iter()
            .map(|(_, w)| w)
            .collect())
    }
    /// As [`Self::retries`], each descriptor update with the contact it is for,
    /// so a dropped one can be made due again on its own.
    pub async fn retries_by_contact(
        &self,
        now: u64,
    ) -> Result<Vec<(Option<PublicKey>, ControlWork)>> {
        self.transaction(now, false, move |store, st| {
            let mut out = vec![];
            // One damaged exchange must not stop the others' retries.
            for e in &st.exchanges {
                let Some(c) = st.contacts.get(&e.pin) else {
                    continue;
                };
                let work = match &e.phase {
                    Phase::Reply { approval } => c.current(now).and_then(|(ours, d)| {
                        st.work(&d, ours.generation, Body::Approval(approval.clone()))
                    }),
                    Phase::Import { invite, intro } => (|| {
                        let d = e
                            .pending_ours
                            .as_ref()
                            .or(c.ours.as_ref())
                            .ok_or(anyhow!("no descriptor"))?
                            .live(now)?;
                        st.introduction(
                            &InternetInvite::decode(&invite.0, now)?,
                            d.generation,
                            intro.clone(),
                        )
                    })(),
                    _ => continue,
                };
                if let Ok(w) = work {
                    out.push((None, w));
                }
            }
            // Outstanding descriptor updates until the peer confirms. After an
            // unconfirmed rotation also sign with the new key: if only our
            // echo was lost, the peer already holds it and drops the old one.
            let mut submitted = vec![];
            for (pin, c) in &st.contacts {
                if st.busy(*pin) {
                    continue;
                }
                let (due, delay) = c.update_retry.unwrap_or((c.updating_since, 0));
                // A due time further ahead than its delay was set by a clock
                // that has since been put back: retry now.
                if !c.updating || (now < due && due <= now.saturating_add(delay)) {
                    continue;
                }
                let Ok((ours, peer)) = c.current(now) else {
                    continue;
                };
                let bytes = &c.ours.as_ref().unwrap().bytes;
                // HIGH2: seal with every own generation still in `overlap`
                // that the peer may hold, newest first after the current
                // seal, bounded and without duplicates.
                let mut generations = vec![c.seal_generation(&ours)];
                let mut extra: Vec<u64> = vec![ours.generation];
                // Round 3 C: the extra overlap generations go out only while
                // a repair candidate exists. A restore can only happen with
                // a candidate present (the expiry guard requires it), and
                // the candidates are retained through the restore; paths
                // that drop them all either complete the pairing or accept
                // a descriptor whose own ack drives confirmation with the
                // ordinary [seal, ours] sealing. Ordinary renewals therefore
                // go out exactly as before E-90.
                if !c.repair_candidates.is_empty() {
                    extra.extend(
                        c.overlap
                            .iter()
                            .rev()
                            .filter(|(_, end, _)| *end > now)
                            .map(|(g, _, _)| *g),
                    );
                    // Round 4 N1: also the candidates' own generations -- a
                    // peer still on the restored descriptor may have stored
                    // the descriptor an earlier approval sent it (gA2) even
                    // after that generation left our overlap. Signing keys
                    // are derived from the master secret by generation, so
                    // they remain derivable; only listening is bounded.
                    extra.extend(
                        c.repair_candidates
                            .iter()
                            .filter_map(|e| e.ours.historical().map(|d| d.generation).ok()),
                    );
                }
                // Bound: seal + current + up to 4 extras (newest overlap,
                // then candidate generations), 6 signing generations total.
                for g in extra {
                    if !generations.contains(&g) && generations.len() < 6 {
                        generations.push(g);
                    }
                }
                let before = out.len();
                for g in generations {
                    if let Ok(w) = st.work(&peer, g, Body::Update(bytes.clone())) {
                        out.push((Some(*pin), w));
                    }
                }
                // HIGH3b + round 3 A + round 4 N1: while a repair candidate
                // exists, also send the update to the candidate's receiving
                // key at its (approved) relays, same back-off -- signed with
                // our current key AND with the entry's own generation. The
                // entry generation is NOT gated on overlap for signing: keys
                // are derived from the master secret by generation and are
                // never erased, and signing does not need listening (the
                // receiving route in bindings.rs keeps its overlap gate).
                for entry in &c.repair_candidates {
                    if let Ok(cd) = entry.peer.live(now)
                        && cd.receiving_key != peer.receiving_key
                    {
                        let entry_gen = entry.ours.historical().map(|d| d.generation).ok();
                        let mut gens = vec![ours.generation];
                        if let Some(g) = entry_gen
                            && g != ours.generation
                        {
                            gens.push(g);
                        }
                        for g in gens {
                            if let Ok(w) = st.work(&cd, g, Body::Update(bytes.clone())) {
                                out.push((Some(*pin), w));
                            }
                        }
                    }
                }
                if out.len() > before {
                    let next = delay.saturating_mul(2).clamp(60, 6 * 3600);
                    submitted.push((*pin, (now.saturating_add(next), next)));
                }
            }
            if !submitted.is_empty() {
                for (pin, retry) in submitted {
                    st.contacts.get_mut(&pin).unwrap().update_retry = Some(retry);
                }
                // Failing to save only means an earlier retry; it must not
                // stop the exchange retries above.
                let _ = store.save(st);
            }
            Ok(out)
        })
        .await
    }
    /// Make outstanding descriptor updates due at once: all of them, or `only`
    /// these contacts. The control loop calls this when it starts and for
    /// submissions it dropped, so the back-off counts only queued ones.
    pub async fn retry_updates_now(&self, now: u64, only: Option<Vec<PublicKey>>) -> Result<()> {
        self.transaction(now, false, move |store, st| {
            let mut changed = false;
            for (pin, c) in st.contacts.iter_mut() {
                if only.as_ref().is_none_or(|o| o.contains(pin)) {
                    changed |= c.update_retry.take().is_some();
                }
            }
            if changed {
                store.save(st)?;
            }
            Ok(())
        })
        .await
    }
    pub async fn receive(
        &self,
        event: VerifiedControl,
        approve_relays: bool,
        now: u64,
    ) -> Result<Option<ControlWork>> {
        self.transaction(now, false, move |s, st| {
            let VerifiedControl {
                recipient,
                author,
                body,
                created_at,
            } = event;
            if let Body::Introduction(b) = body {
                if st.request(s, recipient, author, b, now)? {
                    s.save(st)?;
                }
                return Ok(None);
            }
            let pin = st.find_pair(recipient, now)?;
            // On a live contact's pending import the approval arrives at the
            // rotated descriptor's receiving key, kept apart until now (even
            // if the older live `c.ours` expired in the meantime).
            let pending_live = st
                .exchanges
                .iter()
                .find(|e| e.pin == pin && matches!(e.phase, Phase::Import { .. }))
                .and_then(|e| e.pending_ours.as_ref())
                .map(|pending| pending.live(now));
            let c = st.contacts.get_mut(&pin).unwrap();
            let mut ours = match pending_live {
                Some(res) => res?,
                None => c.ours.as_ref().unwrap().live(now)?,
            };
            let mut dirty = false;
            let changed = match body {
                Body::Approval(b) => {
                    let e = st
                        .exchanges
                        .iter_mut()
                        .find(|e| e.pin == pin)
                        .ok_or(anyhow!("no pending exchange"))?;
                    ensure!(recipient == ours.receiving_key, "wrong receiving key");
                    match &e.phase {
                        Phase::Accepted { approval } => {
                            let (_, peer) = c.current(now)?;
                            ensure!(
                                *approval == b && peer.receiving_key == author,
                                "changed approval"
                            );
                        }
                        Phase::Import { invite, intro } => {
                            let body = Body::Approval(b);
                            let d = body.verify_approval(
                                &invite.0,
                                &Body::Introduction(intro.clone()),
                                st.owner.node_id(),
                                author,
                                now,
                            )?;
                            let i = InternetInvite::decode(&invite.0, now)?;
                            ensure!(
                                d.identity == pin && (approve_relays || d.relays == i.relays),
                                "relay consent"
                            );
                            let Body::Approval(approval) = body else {
                                unreachable!()
                            };
                            // Approval verified: promote the parked rotated
                            // descriptor, keeping the previous live one in
                            // the overlap for a day so in-flight messages
                            // still arrive, then confirm so our confirmation
                            // update is sealed with the new key.
                            if let Some(pending) = e.pending_ours.take() {
                                if let Some(prev) = c.ours.clone()
                                    && let Ok(prev_d) = prev.historical()
                                    && prev_d.expires > now
                                {
                                    c.overlap.push((
                                        prev_d.generation,
                                        prev_d.expires.min(now.saturating_add(86400)),
                                        prev_d.relays,
                                    ));
                                }
                                c.ours = Some(pending);
                            }
                            c.accept(&d, approval[67..].to_vec())?;
                            c.drop_repair_through(&d);
                            c.proposed = None;
                            c.confirm_update();
                            ours = c.ours.as_ref().unwrap().live(now)?;
                            // Keep only the authenticated reply for duplicate confirmation.
                            e.phase = Phase::Accepted { approval };
                            dirty = true;
                        }
                        Phase::Reply { .. } => bail!("unexpected approval"),
                    }
                    true
                }
                Body::Update(b) => {
                    if st
                        .exchanges
                        .iter()
                        .any(|e| e.pin == pin && matches!(e.phase, Phase::Import { .. }))
                    {
                        return Ok(None);
                    }
                    let (_, old) = c.current(now)?;
                    // E-90: after a restore, a late confirmation (or lost-echo
                    // reply) arrives under an approved candidate key while
                    // `peer` is the previous descriptor again.
                    let candidate = c
                        .repair_candidates
                        .iter()
                        .find(|e| e.peer.live(now).is_ok_and(|cd| author == cd.receiving_key))
                        .filter(|_| old.receiving_key != author)
                        .cloned();
                    ensure!(
                        old.receiving_key == author || candidate.is_some(),
                        "wrong update signer"
                    );
                    let body = Body::Update(b);
                    let d = body.update(pin, st.owner.node_id(), now)?;
                    let Body::Update(b) = body else {
                        unreachable!()
                    };
                    // HIGH1: a candidate update that ADVANCES the candidate
                    // with other relays does not skip consent. Promote only
                    // the stored candidate bytes exactly, then let `d` flow
                    // through the normal consent branch below (declined
                    // check included) with the promoted candidate as `old`.
                    let mut old = old;
                    let mut candidate_same_relays = false;
                    if let Some(entry) = &candidate {
                        let cd = entry.peer.live(now)?;
                        ensure!(
                            d.receiving_key == cd.receiving_key && (d == cd || d.advances(&cd)?),
                            "wrong candidate update"
                        );
                        if d.relays != cd.relays {
                            c.accept(&cd, entry.peer.bytes.clone())?;
                            c.drop_repair_through(&cd);
                            c.drop_proposed_through(&cd);
                            c.confirm_if_ours_unchanged(entry);
                            dirty = true;
                            old = cd;
                        } else {
                            candidate_same_relays = true;
                        }
                    }
                    if candidate_same_relays {
                        let entry = candidate.as_ref().unwrap();
                        // Same relays the invite approved: accept as before.
                        c.accept(&d, b)?;
                        c.drop_repair_through(&d);
                        c.drop_proposed_through(&d);
                        c.confirm_if_ours_unchanged(entry);
                        dirty = true;
                        true
                    } else if !approve_relays && d.relays != old.relays {
                        // A relay change needs the owner's consent: hold it for
                        // relay_update_decide instead of failing the session.
                        c.check(&d)?;
                        // Refused before: not asked again, unless our copy of the
                        // peer is about to expire. Then the owner must decide
                        // again while the contact can still be kept.
                        if c.declined == Some((d.generation, d.sequence))
                            && !super::descriptors::renewal_due(old.expires, now)
                        {
                            if dirty {
                                s.save(st)?; // a HIGH1 promotion precedes this
                            }
                            return Ok(None);
                        }
                        let proposed = super::descriptors::Signed {
                            created: d.created,
                            bytes: b,
                        };
                        // A replay of the same held descriptor saves nothing,
                        // unless a HIGH1 promotion precedes it.
                        if dirty
                            || c.proposed.as_ref().is_none_or(|p| {
                                p.created != proposed.created || p.bytes != proposed.bytes
                            })
                        {
                            c.proposed = Some(proposed);
                            s.save(st)?;
                        }
                        return Ok(None);
                    } else {
                        let incomplete = c.incomplete;
                        let changed = c.accept(&d, b)?;
                        // The first update after our approval confirms the pairing.
                        let pairing = st
                            .exchanges
                            .iter()
                            .any(|e| e.pin == pin && matches!(e.phase, Phase::Reply { .. }));
                        st.exchanges
                            .retain(|e| e.pin != pin || !matches!(e.phase, Phase::Reply { .. }));
                        if pairing {
                            c.repair_candidates.clear();
                        }
                        if changed {
                            c.drop_repair_through(&d);
                        }
                        dirty |= changed || pairing || incomplete;
                        if changed {
                            // A held relay change at or before this one is
                            // superseded; a newer one is kept (LOW7).
                            c.drop_proposed_through(&d);
                            true
                        } else if c.updating {
                            // The peer answers a changed update with its own current
                            // descriptor; that unchanged echo confirms ours was stored,
                            // unless it predates our update (a replay or a stale echo).
                            // MED4: while our update is sealed with an older key, an
                            // echo addressed to that older key proves nothing about
                            // the peer holding our new descriptor -- confirm only
                            // when it arrived at our current receiving key. Echoes
                            // of a just-stored descriptor are addressed there (the
                            // sender builds its reply from the descriptor it stored),
                            // including from 0.3.16, so normal renewals still confirm.
                            if created_at.saturating_add(CONFIRM_SKEW) >= c.updating_since
                                && (c.seal.is_none() || recipient == ours.receiving_key)
                            {
                                c.confirm_update();
                                c.repair_candidates.clear();
                                dirty = true;
                            }
                            false
                        } else if !pairing && now >= c.echoed_at.saturating_add(ECHO_INTERVAL) {
                            // A repeat of an update we already hold means our echo
                            // was lost: answer again, at most once per interval.
                            c.echoed_at = now;
                            dirty = true;
                            true
                        } else {
                            false
                        }
                    }
                }
                _ => bail!("wrong control"),
            };
            if dirty {
                s.save(st)?;
            }
            if !changed {
                return Ok(None);
            }
            let c = st.contacts.get(&pin).unwrap();
            let (_, d) = c.current(now)?;
            let body = Body::Update(c.ours.as_ref().unwrap().bytes.clone());
            let generation = c.seal_generation(&ours);
            Ok(Some(st.work(&d, generation, body)?))
        })
        .await
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[tokio::test]
async fn approve_uses_invite_relays_and_unblock_allows_import() -> Result<()> {
    use pathweft_core::{Identity, internet::keys};
    let root = std::env::temp_dir().join(format!("pw-invites-{}", uuid::Uuid::new_v4()));
    let a = TransportStore::new(&root, Identity::generate()?.into());
    let b = TransportStore::new(&root, Identity::generate()?.into());
    a.enroll().await?;
    b.enroll().await?;
    let now = 1_797_600_000;
    let relays = vec!["wss://a.example.org/".to_string()];
    let i = a.invite_create(relays.clone(), 3600, now).await?;
    let pin = a.id.public_key();
    b.revoke_contact(pin, true).await?;
    assert!(b.invite_inspect(&i.text, now).await.is_err());
    b.unblock(pin).await?;
    let w = b
        .invite_accept(&i.text, pin, vec!["wss://b.example.org/".into()], now)
        .await?;
    assert_eq!(b.snapshot(now).await?.importing, vec![pin]);
    a.receive(
        VerifiedControl {
            author: keys::public_key(&w.signer)?,
            recipient: w.recipient,
            body: w.body,
            created_at: now,
        },
        false,
        now,
    )
    .await?;
    let summaries = a.invites(now).await?;
    assert_eq!(summaries[0].id, i.id);
    assert_eq!(summaries[0].requests, 1);
    let request = a.requests(now).await?.remove(0);
    a.request_approve(request.id, now).await?;
    assert_eq!(a.snapshot(now).await?.bindings[0].local.relays, relays);
    assert!(a.invites(now).await?.is_empty());
    std::fs::remove_dir_all(root)?;
    Ok(())
}
