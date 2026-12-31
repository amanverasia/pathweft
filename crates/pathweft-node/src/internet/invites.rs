//! Offline invitation transitions. Supply Unix seconds at every boundary.
//! Subscribe using snapshot() before sharing or publishing returned work.
use super::{
    core_adapter::VerifiedControl,
    transport_store::{Key, Sensitive, State, TransportStore},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use pathweft_core::{
    PublicKey,
    internet::{
        keys::{Purpose, Secret},
        records::{Body, InternetInvite, TransportDescriptor as Descriptor},
    },
    verification_code,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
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
    /// E-121: true for on-screen codes from `pair_qr_create`/refresh; false for share links
    /// and 0.3.26 links (from the shared ledger).
    pub on_screen: bool,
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
/// D-142: approval stored ready to notify (pin, invite id, claimed name, automatic finish).
type PendingReadyNotice = (PublicKey, Key, String, bool);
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
    #[serde(default)]
    received_at_ms: u64,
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
    /// D5: the 15-minute post-close relay window closed this invite's inbox. Existing requests
    /// stay approvable; no new Introduction is accepted.
    #[serde(default)]
    pub closed: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct FinishingInternet {
    pub invite_id: Key,
    pub public_key: PublicKey,
    pub name: String,
    pub since: u64,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CancelledInvite {
    pub invite_id: Key,
    pub expires: u64,
}
/// E-121 far-apart `PendingInternetOut` row (Ravi waiting for Maya's approval).
#[derive(Clone)]
pub struct PendingOutRow {
    pub invite_id: Key,
    pub public_key: PublicKey,
    pub name: String,
    pub code: String,
    pub relays: Vec<String>,
    pub expires: u64,
}
/// E-121 far-apart `ReadyToFinishInternet` row (verified Approval stored up to 7 days).
#[derive(Clone)]
pub struct ReadyOutRow {
    pub invite_id: Key,
    pub public_key: PublicKey,
    pub name: String,
    pub code: String,
    pub expires: u64,
    pub already_contact: bool,
}
#[derive(Clone)]
pub struct PendingOutgoing {
    pub pending: Vec<PendingOutRow>,
    pub ready: Vec<ReadyOutRow>,
    pub finishing: Vec<FinishingInternet>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Exchange {
    pub pin: PublicKey,
    pub expires: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_id: Option<Key>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub claimed_name: String,
    /// Set when a verified Approval was stored while the 24 h invite was valid; the ready
    /// row then lives until this 7-day deadline even after the invite expires (N4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_expires: Option<u64>,
    /// E-121: verified Approval bytes held until internet_pending_finish (rule A).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_approval: Option<Vec<u8>>,
    /// The Approval sender key (Maya's descriptor receiving key) for re-verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_author: Option<Key>,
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
    /// D-142: the person sent this request with "Send connection request" as their yes. A
    /// matching Approval finishes automatically; requests stored by older builds lack this
    /// mark (default false) and keep the explicit Finish connecting step.
    #[serde(default)]
    pub send_consent: bool,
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
        self.cancelled_invites.retain(|t| t.expires > now);
        self.exchanges.retain(|e| {
            let ready_live = e.ready_expires.is_some_and(|until| until > now);
            if e.expires > now || ready_live {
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
        ensure!(!i.closed, "closed invite");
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
            received_at_ms: now.saturating_mul(1000),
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
    let (body, _) = pathweft_core::pair::extract_invite_link_parts(text)
        .ok_or_else(|| anyhow!("invalid invite"))?;
    let bytes = Zeroizing::new(URL_SAFE_NO_PAD.decode(body)?);
    let i = InternetInvite::decode(&bytes, now)?;
    Ok((i, Sensitive(bytes)))
}
fn claimed_name(text: &str) -> String {
    pathweft_core::pair::extract_invite_link_parts(text)
        .and_then(|(_, name)| name)
        .unwrap_or_default()
}
impl TransportStore {
    pub async fn invite_create(&self, relays: Vec<String>, ttl: u64, now: u64) -> Result<Created> {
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
                secret: Some((s.random)()),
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
                closed: false,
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
            ensure!(
                !st.cancelled_invites
                    .iter()
                    .any(|t| t.invite_id == i.invite_id),
                "cancelled invite"
            );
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
    /// Explicit acceptance of the previewed identity and its relay set (old stored request: no
    /// send consent, keeps the separate Finish connecting step).
    pub async fn invite_accept(
        &self,
        text: &str,
        pin: PublicKey,
        relays: Vec<String>,
        now: u64,
    ) -> Result<ControlWork> {
        self.invite_accept_inner(text, pin, relays, now, false)
            .await
    }

    /// D-142: as invite_accept, marking the request with the person's send consent so a matching
    /// Approval finishes automatically.
    pub async fn invite_accept_with_consent(
        &self,
        text: &str,
        pin: PublicKey,
        relays: Vec<String>,
        now: u64,
    ) -> Result<ControlWork> {
        self.invite_accept_inner(text, pin, relays, now, true).await
    }

    async fn invite_accept_inner(
        &self,
        text: &str,
        pin: PublicKey,
        relays: Vec<String>,
        now: u64,
        send_consent: bool,
    ) -> Result<ControlWork> {
        let (i, invite) = import(text, now)?;
        let name = claimed_name(text);
        self.transaction(now, true, move |s, st| {
            ensure!(
                i.identity == pin && !st.busy(pin),
                "pin conflict or existing exchange"
            );
            ensure!(
                !st.cancelled_invites
                    .iter()
                    .any(|t| t.invite_id == i.invite_id),
                "cancelled invite"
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
                    mode: s.descriptor_mode(),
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
                invite_id: Some(i.invite_id),
                claimed_name: name,
                ready_expires: None,
                deferred_approval: None,
                deferred_author: None,
                phase: Phase::Import {
                    invite,
                    intro: intro.clone(),
                },
                pending_ours,
                prev_peer: None,
                prev_ours_generation: None,
                send_consent,
            });
            st.introduction(&i, d.generation, intro)
        })
        .await
    }

    /// E-121 far-apart rows for `internet_pending_outgoing`.
    pub async fn pending_outgoing(&self, now: u64) -> Result<PendingOutgoing> {
        let result = self
            .transaction(now, false, move |_, st| {
                let mut pending = Vec::new();
                let mut ready = Vec::new();
                let pinned = |pin: PublicKey| {
                    st.node
                        .upgrade()
                        .is_some_and(|n| n.internet_saved_contact(pin))
                };
                for e in &st.exchanges {
                    match &e.phase {
                        Phase::Import { invite, .. } => {
                            if let Some(until) = e.ready_expires {
                                if until <= now {
                                    continue;
                                }
                                let Some(invite_id) = e.invite_id.or_else(|| {
                                    InternetInvite::decode(&invite.0, now)
                                        .ok()
                                        .map(|i| i.invite_id)
                                }) else {
                                    continue;
                                };
                                ready.push(ReadyOutRow {
                                    invite_id,
                                    public_key: e.pin,
                                    name: e.claimed_name.clone(),
                                    code: verification_code(&st.owner, &e.pin)?,
                                    expires: until,
                                    already_contact: pinned(e.pin),
                                });
                                continue;
                            }
                            let Some(invite_id) = e.invite_id.or_else(|| {
                                InternetInvite::decode(&invite.0, now)
                                    .ok()
                                    .map(|i| i.invite_id)
                            }) else {
                                continue;
                            };
                            let relays = InternetInvite::decode(&invite.0, now)
                                .map(|i| i.relays)
                                .unwrap_or_default();
                            pending.push(PendingOutRow {
                                invite_id,
                                public_key: e.pin,
                                name: e.claimed_name.clone(),
                                code: verification_code(&st.owner, &e.pin)?,
                                relays,
                                expires: e.expires,
                            });
                        }
                        Phase::Accepted { .. } => {
                            let Some(until) = e.ready_expires else {
                                continue;
                            };
                            if until <= now {
                                continue;
                            }
                            let Some(invite_id) = e.invite_id else {
                                continue;
                            };
                            ready.push(ReadyOutRow {
                                invite_id,
                                public_key: e.pin,
                                name: e.claimed_name.clone(),
                                code: verification_code(&st.owner, &e.pin)?,
                                expires: until,
                                already_contact: pinned(e.pin),
                            });
                        }
                        Phase::Reply { .. } => {}
                    }
                }
                Ok(PendingOutgoing {
                    pending,
                    ready,
                    finishing: st.finishing_internet.clone(),
                })
            })
            .await;
        match result {
            Err(error) if TransportStore::is_not_enrolled(&error) => Ok(PendingOutgoing {
                pending: Vec::new(),
                ready: Vec::new(),
                finishing: Vec::new(),
            }),
            other => other,
        }
    }

    /// Maya's FinishingInternet rows (for `pair_status.finishing_internet`).
    pub async fn finishing_internet_rows(&self, now: u64) -> Result<Vec<FinishingInternet>> {
        let result = self
            .transaction(now, false, move |_, st| Ok(st.finishing_internet.clone()))
            .await;
        match result {
            Err(error) if TransportStore::is_not_enrolled(&error) => Ok(Vec::new()),
            other => other,
        }
    }

    /// Clear Maya's FinishingInternet row(s) on the first real authenticated contact traffic.
    pub async fn finishing_internet_complete(
        &self,
        pin: PublicKey,
        now: u64,
    ) -> Result<Option<FinishingInternet>> {
        let result = self
            .transaction(now, false, move |s, st| {
                let Some(pos) = st
                    .finishing_internet
                    .iter()
                    .position(|row| row.public_key == pin)
                else {
                    return Ok(None);
                };
                let removed = st.finishing_internet.remove(pos);
                s.save(st)?;
                Ok(Some(removed))
            })
            .await;
        match result {
            Err(error) if TransportStore::is_not_enrolled(&error) => Ok(None),
            other => other,
        }
    }

    /// Shared `finishing_internet` clearing for contact delete/block.
    pub(crate) async fn forget_pair_contact(
        &self,
        id: pathweft_core::NodeId,
        now: u64,
    ) -> Result<()> {
        let result = self
            .transaction(now, true, move |_, st| {
                let mut removed = Vec::new();
                st.exchanges.retain(|e| {
                    if e.pin.node_id() == id {
                        if let Some(invite_id) = e.invite_id {
                            removed.push(CancelledInvite {
                                invite_id,
                                expires: e.expires.max(e.ready_expires.unwrap_or(0)),
                            });
                        }
                        false
                    } else {
                        true
                    }
                });
                for t in removed {
                    if !st
                        .cancelled_invites
                        .iter()
                        .any(|c| c.invite_id == t.invite_id)
                    {
                        st.cancelled_invites.push(t);
                    }
                }
                if st.cancelled_invites.len() > 64 {
                    let drop = st.cancelled_invites.len() - 64;
                    st.cancelled_invites.drain(..drop);
                }
                st.finishing_internet
                    .retain(|row| row.public_key.node_id() != id);
                for i in &mut st.invites {
                    i.requests.retain(|r| r.pin.node_id() != id);
                }
                Ok(())
            })
            .await;
        match result {
            Err(error) if TransportStore::is_not_enrolled(&error) => Ok(()),
            other => other,
        }
    }

    /// E-121: return the `(pin, invite_id)` pairs from `rows` whose approval/finish actually
    /// committed in this store, so a crash before store save never surfaces an unapproved row.
    pub async fn far_completed_confirmed(
        &self,
        rows: Vec<(PublicKey, Key)>,
        now: u64,
    ) -> Result<Vec<(PublicKey, Key)>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        self.transaction(now, false, move |_, st| {
            let confirmed = rows
                .into_iter()
                .filter(|(pin, invite_id)| {
                    let Some(c) = st.contacts.get(pin) else {
                        return false;
                    };
                    if c.blocked || !c.authorized || c.ours.is_none() || c.peer.is_none() {
                        return false;
                    }
                    if st.invites.iter().any(|i| i.id == *invite_id) {
                        return false;
                    }
                    if st.exchanges.iter().any(|e| {
                        e.pin == *pin
                            && (e.invite_id == Some(*invite_id) || e.invite_id.is_none())
                            && (matches!(e.phase, Phase::Import { .. })
                                || e.ready_expires.is_some())
                    }) {
                        return false;
                    }
                    true
                })
                .collect();
            Ok(confirmed)
        })
        .await
    }

    #[cfg(test)]
    pub(crate) async fn mark_ready_send_consent_for_test(
        &self,
        pin: PublicKey,
        now: u64,
    ) -> Result<()> {
        self.transaction(now, false, move |s, st| {
            if let Some(e) = st
                .exchanges
                .iter_mut()
                .find(|e| e.pin == pin && matches!(e.phase, Phase::Import { .. }))
            {
                e.send_consent = true;
                s.save(st)?;
            }
            Ok(())
        })
        .await
    }

    /// D-142: approved requests sent with the person's consent that still need the automatic finish
    /// (for example after a restart between storing the Approval and applying it).
    pub async fn auto_ready_pins(&self, now: u64) -> Result<Vec<PublicKey>> {
        let result = self
            .transaction(now, false, move |_, st| {
                Ok(st
                    .exchanges
                    .iter()
                    .filter(|e| {
                        e.send_consent
                            && matches!(e.phase, Phase::Import { .. })
                            && e.deferred_approval.is_some()
                            && e.ready_expires.is_some_and(|until| until > now)
                    })
                    .map(|e| e.pin)
                    .collect())
            })
            .await;
        match result {
            Err(error) if TransportStore::is_not_enrolled(&error) => Ok(Vec::new()),
            other => other,
        }
    }

    /// D-142 crash repair: exchanges whose finish already committed in the store (phase Accepted)
    /// and whose durable completed event may not have been emitted before a crash.
    pub async fn auto_accepted_pins(&self, now: u64) -> Result<Vec<(PublicKey, Key)>> {
        let result = self
            .transaction(now, false, move |_, st| {
                Ok(st
                    .exchanges
                    .iter()
                    .filter_map(|e| match e.phase {
                        Phase::Accepted { .. } => e.invite_id.map(|id| (e.pin, id)),
                        _ => None,
                    })
                    .collect())
            })
            .await;
        match result {
            Err(error) if TransportStore::is_not_enrolled(&error) => Ok(Vec::new()),
            other => other,
        }
    }

    /// Read the ready row needed to record the durable completed row before finish_pending.
    pub async fn ready_info(&self, pin: PublicKey, now: u64) -> Result<(Key, String, u64)> {
        self.transaction(now, false, move |_, st| {
            if st.finishing_internet.iter().any(|r| r.public_key == pin) {
                bail!("not_ready");
            }
            let Some(pos) = st.exchanges.iter().position(|e| e.pin == pin) else {
                bail!("unknown_pending");
            };
            let e = &st.exchanges[pos];
            let Some(until) = e.ready_expires else {
                bail!("not_ready");
            };
            if until <= now {
                bail!("expired");
            }
            match &e.phase {
                Phase::Import { invite, .. } => {
                    if e.deferred_approval.is_none() || e.deferred_author.is_none() {
                        bail!("not_ready");
                    }
                    let invite_id = e
                        .invite_id
                        .or_else(|| {
                            InternetInvite::decode(&invite.0, now)
                                .ok()
                                .map(|i| i.invite_id)
                        })
                        .context("unknown pending invite")?;
                    Ok((invite_id, e.claimed_name.clone(), until))
                }
                Phase::Accepted { .. } => {
                    let invite_id = e.invite_id.context("unknown pending invite")?;
                    Ok((invite_id, e.claimed_name.clone(), until))
                }
                Phase::Reply { .. } => bail!("unknown_pending"),
            }
        })
        .await
    }

    /// Ravi confirms the 30-digit compare and finishes `ReadyToFinishInternet`.
    /// Returns `(invite_id, claimed_name, ready_expires)` and removes the ready row.
    pub async fn finish_pending(&self, pin: PublicKey, now: u64) -> Result<(Key, String, u64)> {
        self.transaction(now, true, move |_, st| {
            if st.finishing_internet.iter().any(|r| r.public_key == pin) {
                bail!("not_ready");
            }
            if let Some(node) = st.node.upgrade()
                && (node.internet_blocked(pin.node_id()) || !node.permits_internet(pin))
            {
                bail!("blocked_or_conflict");
            }
            let Some(pos) = st.exchanges.iter().position(|e| e.pin == pin) else {
                bail!("unknown_pending");
            };
            let (invite_id, name, until, invite_expires, deferred) = {
                let e = &st.exchanges[pos];
                match &e.phase {
                    Phase::Import { invite, intro } => {
                        let Some(until) = e.ready_expires else {
                            bail!("not_ready");
                        };
                        if until <= now {
                            bail!("expired");
                        }
                        let Some(approval) = e.deferred_approval.clone() else {
                            bail!("not_ready");
                        };
                        let Some(author) = e.deferred_author else {
                            bail!("not_ready");
                        };
                        let invite_id = e
                            .invite_id
                            .or_else(|| {
                                InternetInvite::decode(&invite.0, now)
                                    .ok()
                                    .map(|i| i.invite_id)
                            })
                            .context("unknown pending invite")?;
                        // Re-verify the stored bytes at arrival time (full signature, invite,
                        // descriptor and relay checks); current checks follow below.
                        let arrival = until.saturating_sub(7 * 86400);
                        let d = Body::Approval(approval.clone()).verify_approval(
                            &invite.0,
                            &Body::Introduction(intro.clone()),
                            st.owner.node_id(),
                            author,
                            arrival,
                        )?;
                        ensure!(d.identity == pin, "blocked_or_conflict");
                        (
                            invite_id,
                            e.claimed_name.clone(),
                            until,
                            e.expires,
                            Some((d, approval, e.pending_ours.clone())),
                        )
                    }
                    Phase::Reply { .. } => bail!("unknown_pending"),
                    Phase::Accepted { .. } => {
                        let Some(until) = e.ready_expires else {
                            bail!("not_ready");
                        };
                        if until <= now {
                            bail!("expired");
                        }
                        let Some(invite_id) = e.invite_id else {
                            bail!("not_ready");
                        };
                        (invite_id, e.claimed_name.clone(), until, e.expires, None)
                    }
                }
            };
            if let Some((d, approval, pending_ours)) = deferred {
                let c = st
                    .contacts
                    .get_mut(&pin)
                    .ok_or_else(|| anyhow!("blocked_or_conflict"))?;
                ensure!(!c.blocked, "blocked_or_conflict");
                if let Some(pending) = pending_ours {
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
                // The stored descriptor was verified at arrival; accept it even if it
                // expired while Ready (rule 3), then schedule the confirmation update.
                c.accept(&d, approval[67..].to_vec())?;
                c.drop_repair_through(&d);
                c.proposed = None;
                c.confirm_update();
                c.confirm_once = Some(now);
                let e = &mut st.exchanges[pos];
                e.phase = Phase::Accepted { approval };
                e.ready_expires = None;
                e.deferred_approval = None;
                e.deferred_author = None;
            } else {
                // Legacy Ready marker from an already-applied state: just clear the row.
                let e = &mut st.exchanges[pos];
                e.ready_expires = None;
            }
            // A finished link is single-use: no second PendingInternetOut from it.
            if !st
                .cancelled_invites
                .iter()
                .any(|t| t.invite_id == invite_id)
            {
                st.cancelled_invites.push(CancelledInvite {
                    invite_id,
                    expires: invite_expires.max(until),
                });
            }
            if st.cancelled_invites.len() > 64 {
                let drop = st.cancelled_invites.len() - 64;
                st.cancelled_invites.drain(..drop);
            }
            // Any other pending request from this person is superseded by the connection.
            for invite in &mut st.invites {
                invite.requests.retain(|q| q.pin != pin);
            }
            Ok((invite_id, name, until))
        })
        .await
    }

    /// Cancel `PendingInternetOut` or `ReadyToFinishInternet`; records a tombstone.
    pub async fn cancel_pending(&self, pin: PublicKey, now: u64) -> Result<Key> {
        self.transaction(now, true, move |_, st| {
            if st.finishing_internet.iter().any(|r| r.public_key == pin) {
                bail!("not_cancellable");
            }
            let Some(pos) = st.exchanges.iter().position(|e| e.pin == pin) else {
                bail!("unknown_pending");
            };
            let e = &st.exchanges[pos];
            let invite_id = match &e.phase {
                Phase::Import { invite, .. } => e
                    .invite_id
                    .or_else(|| {
                        InternetInvite::decode(&invite.0, now)
                            .ok()
                            .map(|i| i.invite_id)
                    })
                    .context("unknown pending invite")?,
                Phase::Accepted { .. } => {
                    let Some(until) = e.ready_expires else {
                        bail!("unknown_pending");
                    };
                    if until <= now {
                        bail!("unknown_pending");
                    }
                    e.invite_id.context("unknown pending invite")?
                }
                // A Reply without a live FinishingInternet row is not an outgoing pending row.
                Phase::Reply { .. } => bail!("unknown_pending"),
            };
            let expires = e.expires.max(e.ready_expires.unwrap_or(0));
            st.exchanges.remove(pos);
            if !st
                .cancelled_invites
                .iter()
                .any(|t| t.invite_id == invite_id)
            {
                st.cancelled_invites
                    .push(CancelledInvite { invite_id, expires });
            }
            if st.cancelled_invites.len() > 64 {
                let drop = st.cancelled_invites.len() - 64;
                st.cancelled_invites.drain(..drop);
            }
            Ok(invite_id)
        })
        .await
    }

    /// D5: close the relay inboxes of these invites (15 min after screen close) while keeping
    /// already-received requests approvable. Returns how many were newly closed.
    pub async fn close_invite_inboxes(&self, ids: &[Key], now: u64) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let ids = ids.to_vec();
        let result = self
            .transaction(now, false, move |s, st| {
                let mut changed = 0;
                for i in &mut st.invites {
                    if ids.contains(&i.id) && !i.closed {
                        i.closed = true;
                        changed += 1;
                    }
                }
                if changed > 0 {
                    s.save(st)?;
                }
                Ok(changed)
            })
            .await;
        match result {
            Err(error) if TransportStore::is_not_enrolled(&error) => Ok(0),
            other => other,
        }
    }

    pub async fn invite_revoke(&self, id: Key, now: u64) -> Result<()> {
        self.transaction(now, true, move |_, st| {
            st.invites.retain(|i| i.id != id);
            Ok(())
        })
        .await
    }
    pub async fn invites(&self, now: u64) -> Result<Vec<InviteSummary>> {
        let ledger = self.pair_ledger.clone();
        self.transaction(now, false, move |_, st| {
            let jump_mark = st.node.upgrade().map(|n| n.pair_jump_mark()).unwrap_or(0);
            Ok(st
                .invites
                .iter()
                .map(|i| InviteSummary {
                    id: i.id,
                    expires: i.expires,
                    requests: i.requests.len(),
                    on_screen: crate::node::pair::ledger_invite_on_screen(
                        &ledger,
                        st.owner,
                        i.id,
                        now.saturating_mul(1000),
                        jump_mark,
                    ),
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
        let written_completed: Arc<std::sync::Mutex<Option<(PublicKey, Key)>>> =
            Arc::new(std::sync::Mutex::new(None));
        let written_slot = written_completed.clone();
        let tx_result = self
            .transaction(now, true, move |s, st| {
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
                    return Ok((None, None));
                };
                // The importer only accepts the relays it was invited with.
                ensure!(
                    relays == InternetInvite::decode(&i.signed.0, now)?.relays,
                    "approval relays must match the invite"
                );
                let i = st.invites.remove(idx);
                let request_id_hex = hex::encode(r.id);
                let received_at_ms = r.received_at_ms;
                let intro = Body::Introduction(r.intro);
                let d = intro.verify_intro(&i.signed.0, r.author, now)?;
                // D-142: both people sent each other links. The link with the smaller invite id
                // wins: its owner may approve (dropping their own pending request), and the
                // other side's matching request is approved by the same Approval. The other
                // side's approval tap is refused until then, so the two stores converge.
                if let Some(pos) = st
                    .exchanges
                    .iter()
                    .position(|e| e.pin == r.pin && !matches!(e.phase, Phase::Accepted { .. }))
                {
                    ensure!(
                        matches!(st.exchanges[pos].phase, Phase::Import { .. }),
                        "existing exchange"
                    );
                    let pending_invite = st.exchanges[pos]
                        .invite_id
                        .ok_or_else(|| anyhow!("existing exchange"))?;
                    ensure!(i.id < pending_invite, "existing exchange");
                    let removed = st.exchanges.remove(pos);
                    if let Some(id) = removed.invite_id {
                        let expires = removed.expires.max(removed.ready_expires.unwrap_or(0));
                        if !st.cancelled_invites.iter().any(|t| t.invite_id == id) {
                            st.cancelled_invites.push(CancelledInvite {
                                invite_id: id,
                                expires,
                            });
                        }
                        if st.cancelled_invites.len() > 64 {
                            let drop = st.cancelled_invites.len() - 64;
                            st.cancelled_invites.drain(..drop);
                        }
                    }
                }
                if let Some(node) = st.node.upgrade() {
                    ensure!(
                        !node.pair_forgotten_set().contains(&r.pin.node_id()),
                        "blocked or conflict"
                    );
                    node.internet_pin_check(r.pin)?;
                }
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
                // E-121 unified consumption: this `invite_id` can never be consumed again over
                // PWP1 or pwi1. Same shared lock + `<state>/pair-invites.json` ledger.
                let jump_mark = st.node.upgrade().map(|n| n.pair_jump_mark()).unwrap_or(0);
                crate::node::pair::ledger_consume_for_internet(
                    &s.pair_ledger,
                    s.id.public_key(),
                    i.id,
                    &request_id_hex,
                    received_at_ms,
                    now.saturating_mul(1000),
                    jump_mark,
                )?;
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
                    invite_id: Some(i.id),
                    claimed_name: String::new(),
                    ready_expires: None,
                    deferred_approval: None,
                    deferred_author: None,
                    phase: Phase::Reply {
                        approval: approval.clone(),
                    },
                    pending_ours: None,
                    prev_peer,
                    prev_ours_generation,
                    send_consent: false,
                });
                // Maya enters FinishingInternet at Approve and stays pinned until Ravi's first
                // real authenticated contact traffic (never auto-rolled back).
                st.finishing_internet.retain(|f| f.public_key != r.pin);
                st.finishing_internet.push(FinishingInternet {
                    invite_id: i.id,
                    public_key: r.pin,
                    name: String::new(),
                    since: now,
                });
                // A request from this person on another link is superseded now.
                for invite in &mut st.invites {
                    invite.requests.retain(|q| q.pin != r.pin);
                }
                let work = st.work(&d, ours.generation, Body::Approval(approval))?;
                // M7: record the durable far-apart completed row before the store save returns;
                // a crash may leave an extra row, never a missing one. If the store save fails,
                // the error path below removes the row we just wrote.
                if let Some(node) = st.node.upgrade()
                    && node
                        .pair_internet_completed_started(r.pin, i.id, "", now)
                        .map_err(|_| anyhow!("store_failed"))?
                {
                    *written_slot.lock().unwrap() = Some((r.pin, i.id));
                }
                Ok((Some(work), Some((r.pin, i.id, String::new()))))
            })
            .await;
        let (work, approved) = match tx_result {
            Ok(outcome) => outcome,
            Err(error) => {
                if let Some((pin, invite_id)) = written_completed.lock().unwrap().take()
                    && let Some(node) = self.node_state()
                {
                    let _ = node.pair_internet_completed_remove(pin, invite_id);
                }
                return Err(error);
            }
        };
        if let Some((pin, _invite_id, _name)) = approved
            && let Some(node) = self.node_state()
        {
            node.internet_pair_finishing(pin)?;
        }
        Ok(work)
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
                if e.ready_expires.is_some() && matches!(e.phase, Phase::Import { .. }) {
                    continue;
                }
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
            let mut one_shot_done = vec![];
            for (pin, c) in &st.contacts {
                if st.busy(*pin) {
                    continue;
                }
                let one_shot = c.confirm_once.is_some_and(|due| due <= now);
                if !c.updating && !one_shot {
                    continue;
                }
                let (due, delay) = if one_shot && !c.updating {
                    (c.confirm_once.unwrap_or(now), 0)
                } else {
                    c.update_retry.unwrap_or((c.updating_since, 0))
                };
                // A due time further ahead than its delay was set by a clock
                // that has since been put back: retry now.
                if c.updating && now < due && due <= now.saturating_add(delay) {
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
                    if one_shot && !c.updating {
                        one_shot_done.push(*pin);
                    } else {
                        let next = delay.saturating_mul(2).clamp(60, 6 * 3600);
                        submitted.push((*pin, (now.saturating_add(next), next)));
                    }
                }
            }
            if !submitted.is_empty() || !one_shot_done.is_empty() {
                for (pin, retry) in submitted {
                    st.contacts.get_mut(&pin).unwrap().update_retry = Some(retry);
                }
                for pin in one_shot_done {
                    st.contacts.get_mut(&pin).unwrap().confirm_once = None;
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
    #[cfg(test)]
    pub(crate) async fn receive_test_control(
        &self,
        recipient: Key,
        body: Body,
        now: u64,
    ) -> Result<Option<ControlWork>> {
        self.receive(
            VerifiedControl {
                recipient,
                author: [0u8; 32],
                body,
                created_at: now,
            },
            false,
            now,
        )
        .await
    }

    pub async fn receive(
        &self,
        event: VerifiedControl,
        approve_relays: bool,
        now: u64,
    ) -> Result<Option<ControlWork>> {
        let ready_event: Arc<std::sync::Mutex<Option<PendingReadyNotice>>> = Arc::default();
        let ready_slot = ready_event.clone();
        let result = self
            .transaction(now, false, move |s, st| {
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
                        let idx = st
                            .exchanges
                            .iter()
                            .position(|e| e.pin == pin)
                            .ok_or(anyhow!("no pending exchange"))?;
                        ensure!(recipient == ours.receiving_key, "wrong receiving key");
                        let prepared = {
                            let e = &st.exchanges[idx];
                            match &e.phase {
                                Phase::Accepted { approval } => {
                                    if e.ready_expires.is_some() {
                                        ensure!(
                                            approval.as_slice() == b.as_slice(),
                                            "changed approval"
                                        );
                                        return Ok(None);
                                    }
                                    // A replay of the Approval after the 24 h invite expired is
                                    // stale; the stored ReadyToFinishInternet row lives on
                                    // separately (N4).
                                    ensure!(now < e.expires, "approval expired");
                                    let (_, peer) = c.current(now)?;
                                    ensure!(
                                        *approval == b && peer.receiving_key == author,
                                        "changed approval"
                                    );
                                    None
                                }
                                Phase::Import { invite, intro } => {
                                    if e.ready_expires.is_some() {
                                        ensure!(
                                            e.deferred_approval.as_deref() == Some(b.as_slice()),
                                            "changed approval"
                                        );
                                        return Ok(None);
                                    }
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
                                        d.identity == pin
                                            && (approve_relays || d.relays == i.relays),
                                        "relay consent"
                                    );
                                    let Body::Approval(approval) = body else {
                                        unreachable!()
                                    };
                                    Some((d, i, approval))
                                }
                                Phase::Reply { .. } => bail!("unexpected approval"),
                            }
                        };
                        match prepared {
                            // Duplicate of an already-applied Approval (0.3.26 flow).
                            None => true,
                            Some((d, i, approval)) => {
                                let saved_contact = match st.node.upgrade() {
                                    Some(node) => node.internet_saved_contact(pin),
                                    // Store-only tests/legacy state without a live node: an
                                    // already-live authorized contact counts as saved (D-93).
                                    None => {
                                        c.authorized
                                            && !c.blocked
                                            && c.peer.is_some()
                                            && c.ours.is_some()
                                    }
                                };
                                if saved_contact {
                                    // D-93 exception: exactly this saved contact, not blocked:
                                    // apply at once without a prompt (also covers 0.3.26
                                    // requests).
                                    let e = &mut st.exchanges[idx];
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
                                    e.phase = Phase::Accepted { approval };
                                    e.ready_expires = None;
                                    e.deferred_approval = None;
                                    e.deferred_author = None;
                                    e.invite_id = Some(i.invite_id);
                                    dirty = true;
                                    true
                                } else {
                                    // Rule A (D-142): store the fully verified Approval only; a
                                    // send-consent request then finishes through
                                    // internet_pending_finish below, and an old request waits for it.
                                    // The same contact policy check as finish_pending runs before
                                    // storing: a mode-2 or non-advancing descriptor is refused
                                    // here instead of retrying as a temporary store failure.
                                    c.check(&d)?;
                                    let e = &mut st.exchanges[idx];
                                    let invite_key = e.invite_id.unwrap_or(i.invite_id);
                                    e.invite_id = Some(invite_key);
                                    e.ready_expires = Some(now.saturating_add(7 * 86400));
                                    e.deferred_approval = Some(approval);
                                    e.deferred_author = Some(author);
                                    *ready_slot.lock().unwrap() = Some((
                                        pin,
                                        invite_key,
                                        e.claimed_name.clone(),
                                        e.send_consent,
                                    ));
                                    dirty = true;
                                    false
                                }
                            }
                        }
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
                                d.receiving_key == cd.receiving_key
                                    && (d == cd || d.advances(&cd)?),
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
                            st.exchanges.retain(|e| {
                                e.pin != pin || !matches!(e.phase, Phase::Reply { .. })
                            });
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
            .await?;
        let ready = ready_event.lock().unwrap().take();
        if let Some((pin, invite_id, name, auto)) = ready
            && let Some(node) = self.node_state()
        {
            if auto {
                if node.internet_pending_finish(pin).await.is_err() {
                    // A refusal a person must decide (for example contact list full):
                    // keep the verified Approval ready and fall back to the old card. A
                    // transient failure retries on the node's pairing worker.
                    let id = pin.node_id();
                    if !node.internet_blocked(id)
                        && !node.pair_forgotten_set().contains(&id)
                        && self.ready_info(pin, now).await.is_ok()
                    {
                        node.emit_internet_pending_ready(pin, invite_id, &name);
                        node.wake_pair_auto_finish();
                    }
                }
            } else {
                node.emit_internet_pending_ready(pin, invite_id, &name);
            }
        }
        Ok(result)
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
