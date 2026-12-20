//! Targeted descriptor history is retained across revocation as a rollback floor.
use super::{
    HORIZON,
    invites::{ControlWork, Preview},
    transport_store::{State, TransportStore},
};
use anyhow::{Result, anyhow, ensure};
use pathweft_core::{
    NodeId, PublicKey,
    internet::{
        keys::Purpose,
        records::{Body, TransportDescriptor as Descriptor},
    },
};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub(super) struct Signed {
    pub bytes: Vec<u8>,
    pub created: u64,
}
impl Signed {
    pub fn historical(&self) -> Result<Descriptor> {
        Ok(Descriptor::decode(&self.bytes, self.created)?)
    }
    pub fn live(&self, now: u64) -> Result<Descriptor> {
        Ok(Descriptor::decode(&self.bytes, now)?)
    }
}
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Contact {
    pub ours: Option<Signed>,
    pub peer: Option<Signed>,
    pub authorized: bool,
    pub blocked: bool,
    pub overlap: Vec<(u64, u64, Vec<String>)>,
    pub incomplete: bool,
    /// Our latest descriptor has not been confirmed by the peer yet; retried
    /// durably and, after a rotation, sealed with the key the peer knows.
    #[serde(default)]
    pub updating: bool,
    /// A peer descriptor whose relay change awaits the owner's consent.
    #[serde(default)]
    pub proposed: Option<Signed>,
    /// After an unconfirmed rotation: the generation whose key the peer
    /// still holds for us, used to sign updates until it confirms.
    #[serde(default)]
    pub seal: Option<u64>,
    /// Last time we answered a repeated update (lost-echo recovery).
    #[serde(default)]
    pub echoed_at: u64,
    /// When `updating` was last set; only a peer echo written after it
    /// (allowing clock skew) confirms, so a replay cannot.
    #[serde(default)]
    pub updating_since: u64,
    /// Next control-loop submission and its delay in seconds. None means
    /// the initial submission is still due, including on older stores.
    #[serde(default)]
    pub update_retry: Option<(u64, u64)>,
    /// Last out-of-band export of our descriptor.
    #[serde(default)]
    pub exported_at: u64,
    /// The peer descriptor (generation, sequence) whose relay change the owner
    /// refused: its retries are dropped instead of asking again every minute.
    #[serde(default)]
    pub declined: Option<(u64, u64)>,
}
impl Contact {
    pub fn check(&self, d: &Descriptor) -> Result<bool> {
        ensure!(!self.blocked && d.mode == 1, "contact policy");
        let advance = match &self.peer {
            Some(old) => d.advances(&old.historical()?)?,
            None => true,
        };
        ensure!(advance || self.authorized, "revoked descriptor");
        Ok(advance)
    }
    pub fn accept(&mut self, d: &Descriptor, bytes: Vec<u8>) -> Result<bool> {
        let changed = self.check(d)?;
        self.peer = Some(Signed {
            created: d.created,
            bytes,
        });
        self.authorized = true;
        self.incomplete = false;
        Ok(changed)
    }
    /// Generation whose key the peer currently knows for our side.
    pub fn seal_generation(&self, ours: &Descriptor) -> u64 {
        self.seal.unwrap_or(ours.generation)
    }
    pub fn start_update(&mut self, now: u64) {
        self.updating = true;
        self.updating_since = now;
        self.update_retry = None;
    }
    /// The peer echoed its descriptor after storing ours.
    pub fn confirm_update(&mut self) {
        self.updating = false;
        self.update_retry = None;
        self.seal = None;
    }
    pub fn current(&self, now: u64) -> Result<(Descriptor, Descriptor)> {
        ensure!(self.authorized && !self.blocked, "inactive");
        Ok((
            self.ours
                .as_ref()
                .ok_or(anyhow!("no local descriptor"))?
                .live(now)?,
            self.peer
                .as_ref()
                .ok_or(anyhow!("no peer descriptor"))?
                .live(now)?,
        ))
    }
}
impl State {
    fn revoke(&mut self, pin: PublicKey, block: bool) {
        let c = self.contacts.entry(pin).or_default();
        c.blocked = block;
        c.authorized = false;
        c.incomplete = false;
        c.ours = None;
        c.overlap.clear();
        c.proposed = None;
        c.confirm_update();
        self.exchanges.retain(|e| e.pin != pin);
        for i in &mut self.invites {
            i.requests.retain(|r| r.pin != pin);
        }
        if let Some(node) = self.node.upgrade() {
            node.remove_internet_pin(pin.node_id());
        }
    }

    fn known_pins(&self) -> impl Iterator<Item = PublicKey> + '_ {
        self.contacts.keys().copied().chain(
            self.invites
                .iter()
                .flat_map(|i| i.requests.iter().map(|r| r.pin)),
        )
    }

    // A saved Node block wins even after a crash before the second file write.
    pub(super) fn reconcile_blocks(&mut self) -> bool {
        let Some(node) = self.node.upgrade() else {
            return false;
        };
        let active = self
            .contacts
            .iter()
            .filter_map(|(&p, c)| (c.authorized || c.ours.is_some() || c.incomplete).then_some(p));
        let requests = self
            .invites
            .iter()
            .flat_map(|i| i.requests.iter().map(|r| r.pin));
        let blocked: Vec<_> = active
            .chain(requests)
            .filter(|p| node.internet_blocked(p.node_id()))
            .collect();
        for &pin in &blocked {
            self.revoke(pin, true);
        }
        !blocked.is_empty()
    }

    pub fn allowed(&self, pin: PublicKey) -> Result<()> {
        ensure!(
            pin.enc_bytes() != self.owner.enc_bytes()
                && pin.sign_bytes() != self.owner.sign_bytes()
                && self
                    .node
                    .upgrade()
                    .is_none_or(|n| !n.internet_blocked(pin.node_id()) && n.permits_internet(pin))
                && !self.contacts.iter().any(|(p, c)| (*p == pin && c.blocked)
                    || (*p != pin
                        && (p.enc_bytes() == pin.enc_bytes()
                            || p.sign_bytes() == pin.sign_bytes()))),
            "pin conflict or blocked"
        );
        Ok(())
    }
    pub fn issue(
        &mut self,
        s: &TransportStore,
        pin: PublicKey,
        relays: Vec<String>,
        rotate: bool,
        now: u64,
    ) -> Result<Descriptor> {
        self.allowed(pin)?;
        let old = self
            .contacts
            .entry(pin)
            .or_default()
            .ours
            .as_ref()
            .map(Signed::historical)
            .transpose()?;
        let (generation, sequence) = if let Some(d) = &old
            && !rotate
        {
            (
                d.generation,
                d.sequence
                    .checked_add(1)
                    .ok_or(anyhow!("sequence exhausted"))?,
            )
        } else {
            (self.next(format!("pair:{pin}"))?, 1)
        };
        let receiving_key = self.derive(Purpose::Pairwise(pin.node_id()), generation)?.1;
        let d = Descriptor {
            identity: self.owner,
            target: pin.node_id(),
            mode: 1,
            generation,
            sequence,
            receiving_key,
            relays,
            capabilities: 1,
            created: now,
            expires: now.saturating_add(30 * 86400),
        };
        let c = self.contacts.get_mut(&pin).unwrap();
        if let Some(prev) = old
            && rotate
            && prev.expires > now
            && c.authorized
        {
            c.overlap.push((
                prev.generation,
                prev.expires.min(now.saturating_add(HORIZON)),
                prev.relays,
            ));
            c.seal.get_or_insert(prev.generation);
        }
        c.ours = Some(Signed {
            bytes: d.sign(&s.id, now)?,
            created: now,
        });
        Ok(d)
    }
}

/// Counts only. Contact details and error messages stay out of host logs.
#[derive(Default)]
pub struct ReconcileFailures {
    pub invalid_record: usize,
    pub other: usize,
}

impl TransportStore {
    /// Only call for an existing full contact pin.
    pub async fn pin(&self, pin: PublicKey) -> Result<()> {
        self.transaction(0, true, move |_, st| {
            st.allowed(pin)?;
            st.contacts.entry(pin).or_default();
            Ok(())
        })
        .await
    }
    pub async fn unblock(&self, pin: PublicKey) -> Result<()> {
        self.transaction(0, true, move |_, st| {
            if let Some(c) = st.contacts.get_mut(&pin) {
                c.blocked = false;
            }
            Ok(())
        })
        .await
    }
    pub async fn revoke_contact(&self, pin: PublicKey, block: bool) -> Result<()> {
        self.transaction(0, true, move |_, st| {
            st.revoke(pin, block);
            Ok(())
        })
        .await
    }
    /// Some(true) blocks, Some(false) forgets, None unblocks without restoring keys.
    /// Returns whether the store knew this contact.
    pub async fn contact_change(&self, id: NodeId, block: Option<bool>) -> Result<bool> {
        if !self
            .disk(|s| Ok(s.dir.join("authorization").try_exists()?))
            .await?
        {
            return Ok(false);
        }
        self.transaction(0, false, move |s, st| {
            let pin = st.known_pins().find(|p| p.node_id() == id);
            if let Some(pin) = pin {
                if let Some(block) = block {
                    let blocked = block || st.contacts.get(&pin).is_some_and(|c| c.blocked);
                    st.revoke(pin, blocked);
                } else if let Some(c) = st.contacts.get_mut(&pin) {
                    c.blocked = false;
                }
                s.save(st)?;
            }
            Ok(pin.is_some())
        })
        .await
    }

    pub async fn revoke_overlap(&self, pin: PublicKey) -> Result<()> {
        self.transaction(0, true, move |_, st| {
            st.contacts
                .get_mut(&pin)
                .ok_or(anyhow!("unknown pin"))?
                .overlap
                .clear();
            Ok(())
        })
        .await
    }
    pub async fn descriptor_export(
        &self,
        pin: PublicKey,
        relays: Vec<String>,
        now: u64,
    ) -> Result<String> {
        self.transaction(now, true, move |s, st| {
            let c = st.contacts.get_mut(&pin).ok_or(anyhow!("unknown pin"))?;
            c.exported_at = now;
            if let Some(local) = &c.ours
                && let Ok(d) = local.live(now)
                && d.relays == relays
            {
                return Ok(d.export(&s.id, now)?);
            }
            ensure!(!st.busy(pin), "exchange pending");
            Ok(st.issue(s, pin, relays, false, now)?.export(&s.id, now)?)
        })
        .await
    }
    pub async fn descriptor_import(
        &self,
        pin: PublicKey,
        text: String,
        approve_relays: bool,
        now: u64,
    ) -> Result<Preview> {
        self.transaction(now, approve_relays, move |s, st| {
            let d = Descriptor::import(&text, now)?;
            ensure!(
                d.identity == pin && d.target == s.id.id() && !st.busy(pin),
                "wrong endpoints or pending"
            );
            let c = st.contacts.get_mut(&pin).ok_or(anyhow!("unknown pin"))?;
            c.check(&d)?;
            if approve_relays {
                use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
                c.accept(
                    &d,
                    URL_SAFE_NO_PAD.decode(text.rsplit('/').next().unwrap())?,
                )?;
                // An out-of-band exchange is the recovery path for a stuck
                // update, but only if ours went the other way after it began.
                c.proposed = None;
                if c.exported_at >= c.updating_since {
                    c.confirm_update();
                }
            }
            Preview::new(st.owner, pin, d.relays, d.expires)
        })
        .await
    }
    pub async fn renew(
        &self,
        pin: PublicKey,
        relays: Vec<String>,
        rotate: bool,
        now: u64,
    ) -> Result<ControlWork> {
        self.transaction(now, true, move |s, st| {
            ensure!(!st.busy(pin), "exchange pending");
            let (old, peer) = st
                .contacts
                .get(&pin)
                .ok_or(anyhow!("unknown pin"))?
                .current(now)?;
            let d = st.issue(s, pin, relays, rotate, now)?;
            let c = st.contacts.get_mut(&pin).unwrap();
            c.start_update(now);
            let generation = c.seal.unwrap_or(old.generation);
            st.work(&peer, generation, Body::Update(d.sign(&s.id, now)?))
        })
        .await
    }
    /// Renew every binding within seven days of expiry, keeping its key and
    /// relays. The update is retried by `retries` until the peer confirms.
    pub async fn renew_due(&self, now: u64) -> Result<Vec<ControlWork>> {
        fn due(st: &State, now: u64) -> Vec<PublicKey> {
            st.contacts
                .iter()
                .filter(|(pin, c)| {
                    // A renewal stuck unconfirmed for a week (for example a
                    // badly skewed peer clock) must not stop the next one.
                    (!c.updating || now >= c.updating_since.saturating_add(7 * 86400))
                        && !st.busy(**pin)
                        && c.current(now)
                            .is_ok_and(|(o, _)| renewal_due(o.expires, now))
                })
                .map(|(pin, _)| *pin)
                .collect()
        }
        // Read first: the 60 s tick must not fsync or bump the revision
        // when nothing is due.
        if self
            .transaction(now, false, move |_, st| Ok(due(st, now)))
            .await?
            .is_empty()
        {
            return Ok(vec![]);
        }
        self.transaction(now, true, move |s, st| {
            let due = due(st, now);
            let mut out = vec![];
            for pin in due {
                let (old, peer) = st.contacts[&pin].current(now)?;
                let d = st.issue(s, pin, old.relays.clone(), false, now)?;
                st.contacts.get_mut(&pin).unwrap().start_update(now);
                out.push(st.work(&peer, old.generation, Body::Update(d.sign(&s.id, now)?))?);
            }
            Ok(out)
        })
        .await
    }
    /// Phase 4.1 (risk R3): move every binding whose descriptor advertises a
    /// relay that is no longer eligible. It keeps the advertised relays that
    /// still are, fills up to `count` from `eligible` (in its order of
    /// preference) and sends a signed update with the same key, which the
    /// peer's owner approves like any relay change. Only a lost relay, or a
    /// single named relay while more are eligible, moves a binding, so a new
    /// preferred relay causes no prompts. A binding with an update in flight
    /// waits for it (or for a week, as in `renew_due`).
    pub async fn reconcile_relays(
        &self,
        eligible: Vec<String>,
        count: usize,
        now: u64,
    ) -> Result<Vec<ControlWork>> {
        Ok(self.reconcile_relays_report(eligible, count, now).await?.0)
    }

    /// Also report failed descriptor updates without exposing contact data.
    pub async fn reconcile_relays_report(
        &self,
        eligible: Vec<String>,
        count: usize,
        now: u64,
    ) -> Result<(Vec<ControlWork>, ReconcileFailures)> {
        fn moves(
            st: &State,
            eligible: &[String],
            count: usize,
            now: u64,
        ) -> Vec<(PublicKey, Vec<String>)> {
            st.contacts
                .iter()
                .filter(|(pin, c)| {
                    (!c.updating || now >= c.updating_since.saturating_add(7 * 86400))
                        && !st.busy(**pin)
                })
                .filter_map(|(pin, c)| {
                    let (ours, _) = c.current(now).ok()?;
                    // A lost relay, or a single one while more are eligible (after
                    // "Only my relays" was on with one relay, say): the peer
                    // publishes to two, so one relay has no spare. Two named
                    // relays and a third eligible one is no reason to ask.
                    let lost = ours.relays.iter().any(|r| !eligible.contains(r));
                    let short = ours.relays.len() < 2.min(count)
                        && eligible.iter().any(|r| !ours.relays.contains(r));
                    if !lost && !short {
                        return None;
                    }
                    let mut relays: Vec<String> = ours
                        .relays
                        .iter()
                        .filter(|r| eligible.contains(r))
                        .cloned()
                        .collect();
                    for r in eligible {
                        if relays.len() >= count {
                            break;
                        }
                        if !relays.contains(r) {
                            relays.push(r.clone());
                        }
                    }
                    relays.truncate(count);
                    relays.sort_unstable();
                    (!relays.is_empty() && relays != ours.relays).then_some((*pin, relays))
                })
                .collect()
        }
        // Read first: the host checks this every minute; nothing to move must
        // not fsync or bump the revision.
        let (e, n) = (eligible.clone(), count);
        if self
            .transaction(now, false, move |_, st| Ok(moves(st, &e, n, now)))
            .await?
            .is_empty()
        {
            return Ok((vec![], ReconcileFailures::default()));
        }
        self.transaction(now, true, move |s, st| {
            let mut out = vec![];
            let mut skipped = ReconcileFailures::default();
            // One contact that cannot move must not stop the others.
            for (pin, relays) in moves(st, &eligible, count, now) {
                let moved = (|| {
                    let (old, peer) = st.contacts[&pin].current(now)?;
                    let d = st.issue(s, pin, relays, false, now)?;
                    let c = st.contacts.get_mut(&pin).unwrap();
                    c.start_update(now);
                    let generation = c.seal.unwrap_or(old.generation);
                    st.work(&peer, generation, Body::Update(d.sign(&s.id, now)?))
                })();
                match moved {
                    Ok(work) => out.push(work),
                    Err(e) if e.is::<pathweft_core::internet::Invalid>() => {
                        skipped.invalid_record += 1
                    }
                    Err(_) => skipped.other += 1,
                }
            }
            Ok((out, skipped))
        })
        .await
    }
    /// Peer relay changes waiting for the owner's consent.
    pub async fn relay_updates(&self, now: u64) -> Result<Vec<Preview>> {
        self.transaction(now, false, move |_, st| {
            let mut out = vec![];
            for (pin, c) in &st.contacts {
                if let Some(p) = &c.proposed
                    && let Ok(d) = p.live(now)
                {
                    out.push(Preview::new(st.owner, *pin, d.relays, d.expires)?);
                }
            }
            Ok(out)
        })
        .await
    }
    /// Approve (and confirm) or discard a held relay change.
    pub async fn relay_update_decide(
        &self,
        pin: PublicKey,
        approve: bool,
        now: u64,
    ) -> Result<Option<ControlWork>> {
        self.transaction(now, true, move |_, st| {
            let c = st.contacts.get_mut(&pin).ok_or(anyhow!("unknown pin"))?;
            let p = c.proposed.take().ok_or(anyhow!("no relay change"))?;
            if !approve {
                // The peer retries an unconfirmed update; the same one must not
                // come back as a new question. A later change asks again.
                if let Ok(d) = p.historical() {
                    c.declined = Some((d.generation, d.sequence));
                }
                return Ok(None);
            }
            // An expired or superseded change is discarded, not kept listed.
            let Ok(d) = p.live(now) else {
                return Ok(None);
            };
            if d.identity != pin || d.target != st.owner.node_id() || c.accept(&d, p.bytes).is_err()
            {
                return Ok(None);
            }
            let (ours, peer) = c.current(now)?;
            let body = Body::Update(c.ours.as_ref().unwrap().bytes.clone());
            let generation = st.contacts[&pin].seal_generation(&ours);
            Ok(Some(st.work(&peer, generation, body)?))
        })
        .await
    }
}
pub fn renewal_due(expires: u64, now: u64) -> bool {
    expires <= now.saturating_add(7 * 86400)
}
