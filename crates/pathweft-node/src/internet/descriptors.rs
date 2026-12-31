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

#[derive(Clone, Serialize, Deserialize)]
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
#[derive(Clone, Default, Serialize, Deserialize)]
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
    /// E-121: send one confirmation Update after internet_pending_finish without
    /// leaving `updating` set (the peer's approval already named our descriptor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_once: Option<u64>,
    /// Last out-of-band export of our descriptor.
    #[serde(default)]
    pub exported_at: u64,
    /// The peer descriptor (generation, sequence) whose relay change the owner
    /// refused: its retries are dropped instead of asking again every minute.
    #[serde(default)]
    pub declined: Option<(u64, u64)>,
    /// Relays named by descriptors the owner refused, accumulated sorted
    /// without duplicates. Bounded at 32 entries: a refusal that would
    /// exceed the bound stores an empty list instead. Empty while
    /// `declined` is set means some refused relays are unknown: always
    /// ask, permanently for as long as this contact record exists. A
    /// later refusal then only updates the pair, and a later approval
    /// leaves both fields untouched, so the state never ends (a record
    /// stored before this field existed, or bound overflow, both land
    /// here). A renewal re-signs refused relays with a new sequence, so
    /// the pair alone cannot hold the refusal against the silent pass.
    /// An older binary ignores the field, a newer defaults it.
    #[serde(default)]
    pub declined_relays: Vec<String>,
    /// The user's per-contact stop for automatic setup (D-95). `None` on
    /// older stores: there a stopped contact is told apart by shape (see
    /// `State::setup_stopped`). Ignored by older binaries.
    #[serde(default)]
    pub setup_stop: Option<bool>,
    /// Automatic-setup attempts so far and when the next is due.
    #[serde(default)]
    pub offer: Option<super::offers::OfferState>,
    /// One offer received while internet chat was off here, kept bounded.
    #[serde(default)]
    pub pending_offer: Option<super::offers::PendingOffer>,
    /// E-90 (round 2): the peer descriptors the peer may already hold from
    /// invite approvals of a contact that was already live -- at most two,
    /// newest last (`RepairCandidate`). After a Reply expiry `peer` is
    /// restored to the previous descriptor, so a late confirmation, echo or
    /// data under either candidate key can still complete the pairing.
    /// Dropped at each candidate's own expiry, on revoke/block/stop, and
    /// when the peer definitively moves past them. Ignored by older binaries.
    #[serde(default)]
    pub repair_candidates: Vec<RepairCandidate>,
}
/// One approved peer descriptor the peer may hold, with our descriptor as it
/// was at that approval (so completion only ends `updating` when ours has
/// not changed since -- LOW5).
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct RepairCandidate {
    pub peer: Signed,
    pub ours: Signed,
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
        // An accepted descriptor ends any earlier user stop for setup: the
        // paths that reach here are an explicit import, an approved invite
        // or relay change, or an offer that passed the stop check.
        self.setup_stop = Some(false);
        self.offer = None;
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
    /// Remember an approved peer descriptor the peer may hold (at most two;
    /// the oldest is dropped when a third arrives).
    pub fn push_repair_candidate(&mut self, entry: RepairCandidate) {
        self.repair_candidates.push(entry);
        while self.repair_candidates.len() > 2 {
            self.repair_candidates.remove(0);
        }
    }
    /// Drop every repair candidate at or before `d` (the peer has
    /// definitively moved past them). Newer candidates are kept.
    pub fn drop_repair_through(&mut self, d: &Descriptor) {
        self.repair_candidates.retain(|e| {
            e.peer
                .historical()
                .is_ok_and(|cd| (cd.generation, cd.sequence) > (d.generation, d.sequence))
        });
    }
    /// Drop a held relay change at or before `d`; a newer one is kept (LOW7).
    pub fn drop_proposed_through(&mut self, d: &Descriptor) {
        if let Some(p) = &self.proposed
            && let Ok(pd) = p.historical()
            && (pd.generation, pd.sequence) <= (d.generation, d.sequence)
        {
            self.proposed = None;
        }
    }
    /// LOW5: completing through a candidate ends `updating` only when our
    /// descriptor is still exactly the one that candidate's approval sent.
    /// Changed case (round 3 B): seal with the entry's generation (the key
    /// the peer holds for us from that approval), unless it is the current
    /// generation, and clear the retry timer so the next update goes now.
    pub fn confirm_if_ours_unchanged(&mut self, entry: &RepairCandidate) {
        if self
            .ours
            .as_ref()
            .is_some_and(|o| o.bytes == entry.ours.bytes)
        {
            self.confirm_update();
            return;
        }
        let entry_gen = entry.ours.historical().map(|d| d.generation).ok();
        let current_gen = self
            .ours
            .as_ref()
            .and_then(|o| o.historical().ok())
            .map(|d| d.generation);
        self.seal = entry_gen.filter(|g| Some(*g) != current_gen);
        self.update_retry = None;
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
        self.confirm_once = None;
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
        // A stop or a block ends automatic setup for this contact; only an
        // explicit "set up" clears it again (D-95).
        c.setup_stop = Some(true);
        c.offer = None;
        c.pending_offer = None;
        c.repair_candidates.clear();
        c.confirm_update();
        self.exchanges.retain(|e| e.pin != pin);
        self.finishing_internet.retain(|f| f.public_key != pin);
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
            mode: s.descriptor_mode(),
            generation,
            sequence,
            receiving_key,
            relays,
            capabilities: s.capabilities(),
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

    /// The full pinned key this store knows for a contact id, if any.
    pub async fn known_pin(&self, id: NodeId) -> Result<Option<PublicKey>> {
        if !self
            .disk(|s| Ok(s.dir.join("authorization").try_exists()?))
            .await?
        {
            return Ok(None);
        }
        self.transaction(0, false, move |_, st| {
            Ok(st.known_pins().find(|p| p.node_id() == id))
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
                && d.capabilities == s.capabilities()
            {
                return Ok(d.export(&s.id, now)?);
            }
            // An authorized contact already has a peer that knows an older
            // descriptor: deliver the new one like any update. A first export
            // has no peer to update yet. (Read before `busy`, which reborrows.)
            let in_flight = c.authorized && c.ours.is_some();
            ensure!(!st.busy(pin), "exchange pending");
            let d = st.issue(s, pin, relays, false, now)?;
            if in_flight {
                st.contacts.get_mut(&pin).unwrap().start_update(now);
            }
            Ok(d.export(&s.id, now)?)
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
                c.drop_repair_through(&d);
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
    /// Renew every binding within seven days of expiry, or whose own current
    /// descriptor advertises capabilities other than this store's (for example
    /// after internet groups is turned on or off), keeping its key and relays.
    /// The update is retried by `retries` until the peer confirms.
    pub async fn renew_due(&self, now: u64) -> Result<Vec<ControlWork>> {
        fn due(s: &TransportStore, st: &State, now: u64) -> Vec<PublicKey> {
            st.contacts
                .iter()
                .filter(|(pin, c)| {
                    // A renewal stuck unconfirmed for a week (for example a
                    // badly skewed peer clock) must not stop the next one.
                    (!c.updating || now >= c.updating_since.saturating_add(7 * 86400))
                        && !st.busy(**pin)
                        && c.current(now).is_ok_and(|(o, _)| {
                            renewal_due(o.expires, now) || o.capabilities != s.capabilities()
                        })
                })
                .map(|(pin, _)| *pin)
                .collect()
        }
        // Read first: the 60 s tick must not fsync or bump the revision
        // when nothing is due.
        if self
            .transaction(now, false, move |s, st| Ok(due(s, st, now)))
            .await?
            .is_empty()
        {
            return Ok(vec![]);
        }
        self.transaction(now, false, move |s, st| {
            let due = due(s, st, now);
            let mut out = vec![];
            for pin in due {
                // One contact that cannot renew must not stop the others, and
                // must leave no half-applied renewal behind.
                let saved = st.contacts[&pin].clone();
                let renewed = (|| {
                    let (old, peer) = st.contacts[&pin].current(now)?;
                    let generation = st.contacts[&pin].seal_generation(&old);
                    let d = st.issue(s, pin, old.relays.clone(), false, now)?;
                    st.contacts.get_mut(&pin).unwrap().start_update(now);
                    st.work(&peer, generation, Body::Update(d.sign(&s.id, now)?))
                })();
                match renewed {
                    Ok(w) => out.push(w),
                    Err(_) => *st.contacts.get_mut(&pin).unwrap() = saved,
                }
            }
            // Only a successful renewal writes: if every contact fails, the
            // minute tick must not fsync or bump the revision.
            if !out.is_empty() {
                s.save(st)?;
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
    /// Approve (and confirm) or discard a held relay change. Refusing
    /// adds the change's relays to the remembered list (bounded at 32;
    /// past that the list is stored empty). Approving removes only the
    /// approved change's relays and clears the remembered pair only when
    /// that empties a non-empty list. A refusal already stored with an
    /// empty list is permanent for this contact record: refusing again
    /// only updates the pair, and approving leaves it untouched.
    pub async fn relay_update_decide(
        &self,
        pin: PublicKey,
        approve: bool,
        now: u64,
    ) -> Result<Option<ControlWork>> {
        self.transaction(now, true, move |s, st| {
            let c = st.contacts.get_mut(&pin).ok_or(anyhow!("unknown pin"))?;
            let p = c.proposed.take().ok_or(anyhow!("no relay change"))?;
            if !approve {
                // The peer retries an unconfirmed update; the same one must not
                // come back as a new question. A later change asks again. The
                // refusal adds its relays to the remembered list (bounded:
                // past 32 entries the list is stored empty, which means
                // always ask). Against a refusal already stored with an
                // empty list, only the pair is updated: the list stays
                // empty, so always-ask never ends for this contact.
                let always_ask = c.declined.is_some() && c.declined_relays.is_empty();
                if let Ok(d) = p.historical() {
                    c.declined = Some((d.generation, d.sequence));
                    if !always_ask {
                        let mut relays = c.declined_relays.clone();
                        relays.extend(d.relays.iter().cloned());
                        relays.sort_unstable();
                        relays.dedup();
                        if relays.len() > 32 {
                            c.declined_relays.clear();
                        } else {
                            c.declined_relays = relays;
                        }
                    }
                }
                return Ok(None);
            }
            let approved = p.historical().map(|d| d.relays).unwrap_or_default();
            match approve_held(s, st, pin, p, now) {
                Ok(Some(work)) => {
                    // The owner approved by hand: only this change's relays
                    // leave the remembered refusal, and the pair is cleared
                    // only when that empties a non-empty list. Against a
                    // refusal stored with an empty list, both fields stay
                    // untouched: always-ask never ends for this contact.
                    let c = st.contacts.get_mut(&pin).unwrap();
                    if !c.declined_relays.is_empty() {
                        c.declined_relays.retain(|r| !approved.contains(r));
                        if c.declined_relays.is_empty() {
                            c.declined = None;
                        }
                    }
                    Ok(Some(work))
                }
                other => other,
            }
        })
        .await
    }
    /// Accept held relay changes whose newly named relays are all in
    /// `allowed`, without asking the owner (D-90). The caller passes the
    /// built-in default relays this phone's policy currently allows; the
    /// default list itself stays in the caller. An empty list disables the
    /// silent pass entirely (internet chat off, custom-only, or no default
    /// has passed its check yet). A change
    /// that only drops relays names nothing new, so it qualifies whenever
    /// the pass is enabled. At most `limit` contacts are accepted; the
    /// rest stay proposed for the next pass. Returns the confirmation
    /// work per accepted contact and whether any qualifying change was
    /// left behind by the limit. A silent acceptance never touches a
    /// stored refusal. A stored refusal with an empty list means always
    /// ask and never ends for this contact record: no manual decision
    /// clears it (see `relay_update_decide`).
    pub async fn accept_default_relay_changes(
        &self,
        allowed: Vec<String>,
        limit: usize,
        now: u64,
    ) -> Result<(Vec<(PublicKey, ControlWork)>, bool)> {
        if allowed.is_empty() {
            return Ok((vec![], false));
        }
        fn candidates(st: &State, allowed: &[String], now: u64) -> Vec<PublicKey> {
            st.contacts
                .iter()
                .filter(|(pin, c)| qualifies(st, **pin, c, now, allowed))
                .map(|(pin, _)| *pin)
                .collect()
        }
        // Read first: the host asks every minute; nothing qualifying must
        // not fsync or bump the revision. This only gates the write below;
        // the write re-derives qualification from the proposal it accepts,
        // so a newer proposal cannot slip in between the two transactions.
        let read = allowed.clone();
        if self
            .transaction(now, false, move |_, st| Ok(candidates(st, &read, now)))
            .await?
            .is_empty()
        {
            return Ok((vec![], false));
        }
        self.transaction(now, false, move |s, st| {
            let mut out = vec![];
            let mut more = false;
            for pin in candidates(st, &allowed, now) {
                if out.len() >= limit {
                    more = true;
                    break;
                }
                let saved = st.contacts[&pin].clone();
                let Some(p) = st.contacts.get_mut(&pin).unwrap().proposed.take() else {
                    continue;
                };
                // One contact that cannot be accepted must not stop the others.
                match approve_held(s, st, pin, p, now) {
                    Ok(Some(work)) => out.push((pin, work)),
                    Ok(None) => {}
                    Err(_) => *st.contacts.get_mut(&pin).unwrap() = saved,
                }
            }
            // Only an acceptance writes: if every candidate was superseded
            // in between, the minute tick must not fsync or bump the revision.
            if !out.is_empty() {
                s.save(st)?;
            }
            Ok((out, more))
        })
        .await
    }
}

/// Does a held relay change name only relays the caller already allows?
/// Relays the accepted descriptor already names need no new consent. A
/// stored refusal blocks silent acceptance when its relay list is empty
/// (an old record, or more refusals than the bound holds: always ask,
/// permanently for as long as this contact record exists — a later
/// refusal only updates the pair and a later approval leaves it
/// untouched), or when any newly named relay was refused before, or when
/// every relay of
/// the change was refused before (a refused removal, renewed). Relays
/// already accepted never block by themselves. The prompt path is
/// separate: asking again keeps the (generation, sequence) rule.
fn qualifies(st: &State, pin: PublicKey, c: &Contact, now: u64, allowed: &[String]) -> bool {
    let Some(p) = &c.proposed else {
        return false;
    };
    // A pairing still in flight (awaiting the peer's first update) or any
    // other pending exchange is completed by its own path, never silently.
    if st.busy(pin) {
        return false;
    }
    let Ok(d) = p.live(now) else {
        return false;
    };
    if d.identity != pin || d.target != st.owner.node_id() {
        return false;
    }
    if c.declined == Some((d.generation, d.sequence)) {
        return false;
    }
    // Blocked, revoked or expired contacts have no current pair to advance.
    let Ok((_, old)) = c.current(now) else {
        return false;
    };
    if c.declined.is_some()
        && (c.declined_relays.is_empty()
            || d.relays
                .iter()
                .any(|r| !old.relays.contains(r) && c.declined_relays.contains(r))
            || d.relays.iter().all(|r| c.declined_relays.contains(r)))
    {
        return false;
    }
    d.relays
        .iter()
        .filter(|r| !old.relays.contains(*r))
        .all(|r| allowed.contains(r))
}

/// Accept one held descriptor and build its confirmation, exactly as a
/// manual approval does. The caller has already taken the proposal.
fn approve_held(
    s: &TransportStore,
    st: &mut State,
    pin: PublicKey,
    p: Signed,
    now: u64,
) -> Result<Option<ControlWork>> {
    // An exchange still in flight owns this contact (a pending invite
    // import may not have touched the live binding yet); put the proposal
    // back for its own path instead of accepting over it.
    if st.busy(pin) {
        if let Some(c) = st.contacts.get_mut(&pin) {
            c.proposed = Some(p);
        }
        return Ok(None);
    }
    // An expired or superseded change is discarded, not kept listed.
    let Ok(d) = p.live(now) else {
        return Ok(None);
    };
    let (old_peer_generation, old_ours_relays) = {
        let c = st.contacts.get(&pin);
        (
            c.and_then(|c| c.peer.as_ref())
                .and_then(|peer| peer.historical().ok())
                .map(|old| old.generation),
            c.and_then(|c| c.ours.as_ref())
                .and_then(|ours| ours.historical().ok())
                .map(|old| old.relays),
        )
    };
    let advances_generation = old_peer_generation.is_some_and(|g| d.generation > g);
    {
        let c = st.contacts.get_mut(&pin).ok_or(anyhow!("unknown pin"))?;
        if d.identity != pin || d.target != st.owner.node_id() || c.accept(&d, p.bytes).is_err() {
            return Ok(None);
        }
        c.drop_repair_through(&d);
    }
    // The peer set up again with new keys (Stop -> Set up): accepting a
    // strictly newer generation leaves the peer's rollback floor above our
    // current sequence, so bump our own sequence (same generation and
    // receiving key) before confirming. The confirmation below already
    // carries the bumped descriptor, and later nearby answers reuse it.
    if advances_generation && let Some(relays) = old_ours_relays {
        st.issue(s, pin, relays, false, now)?;
    }
    let (ours, peer) = st.contacts[&pin].current(now)?;
    let body = Body::Update(st.contacts[&pin].ours.as_ref().unwrap().bytes.clone());
    let generation = st.contacts[&pin].seal_generation(&ours);
    Ok(Some(st.work(&peer, generation, body)?))
}
pub fn renewal_due(expires: u64, now: u64) -> bool {
    expires <= now.saturating_add(7 * 86400)
}

impl TransportStore {
    /// E-121: our signed descriptor bytes for `pin` when it fits the 512-byte PWP1 slot.
    /// Omitted (None) when internet setup is not ready or the encoded descriptor is too large.
    pub async fn pair_descriptor_bytes(&self, pin: PublicKey, now: u64) -> Result<Option<Vec<u8>>> {
        let policy = self.offer_policy();
        if !policy.ready || policy.advertised.is_empty() {
            return Ok(None);
        }
        let result = self
            .transaction(now, true, move |s, st| {
                let up_to_date = st
                    .contacts
                    .get(&pin)
                    .and_then(|c| c.ours.as_ref())
                    .and_then(|local| local.live(now).ok())
                    .is_some_and(|d| {
                        d.relays == policy.advertised && d.capabilities == s.capabilities()
                    });
                if !up_to_date {
                    let in_flight = st
                        .contacts
                        .get(&pin)
                        .is_some_and(|c| c.authorized && c.ours.is_some());
                    let _ = st.issue(s, pin, policy.advertised.clone(), false, now)?;
                    if in_flight {
                        st.contacts.get_mut(&pin).unwrap().start_update(now);
                    }
                }
                st.contacts.get_mut(&pin).unwrap().exported_at = now;
                let d = st.contacts[&pin].ours.as_ref().unwrap().live(now)?;
                Ok(d.sign(&s.id, now)?)
            })
            .await;
        match result {
            Ok(bytes) if bytes.len() <= 512 => Ok(Some(bytes)),
            _ => Ok(None),
        }
    }

    /// E-121: import a peer descriptor received inside PairRequest/PairConfirm under the
    /// existing D-90 relay policy. Consent decisions stay held in the store.
    pub async fn pair_import_descriptor_bytes(
        &self,
        pin: PublicKey,
        bytes: Vec<u8>,
        approve_relays: bool,
        now: u64,
    ) -> Result<bool> {
        use super::offers::OfferDecision;
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let text = format!(
            "pathweft:internet-descriptor/1/{}",
            URL_SAFE_NO_PAD.encode(&bytes)
        );
        if approve_relays {
            let record = text.clone();
            return self
                .transaction(now, true, move |s, st| {
                    let d = Descriptor::import(&record, now)?;
                    ensure!(
                        d.identity == pin && d.target == s.id.id() && !st.busy(pin),
                        "wrong endpoints or pending"
                    );
                    let c = st.contacts.get_mut(&pin).ok_or(anyhow!("unknown pin"))?;
                    c.check(&d)?;
                    c.accept(&d, bytes.clone())?;
                    c.drop_repair_through(&d);
                    c.proposed = None;
                    if c.exported_at >= c.updating_since {
                        c.confirm_update();
                    }
                    Ok(true)
                })
                .await;
        }
        let decision = self.offer_receive(pin, text, false, now).await?;
        Ok(!matches!(decision, OfferDecision::Ignored))
    }

    /// E-121 M4: the user's explicit new "Also reach over the internet" ON decision clears
    /// setup_stop and any queued offer for exactly this key before the descriptor import.
    pub async fn pair_consent_on(&self, pin: PublicKey) -> Result<()> {
        self.transaction(0, true, move |_, st| {
            st.allowed(pin)?;
            let c = st.contacts.entry(pin).or_default();
            c.setup_stop = Some(false);
            c.offer = None;
            c.pending_offer = None;
            Ok(())
        })
        .await?;
        self.offer_policy
            .lock()
            .unwrap()
            .stopped
            .retain(|key| *key != pin);
        Ok(())
    }

    /// E-121 (F4): record the per-contact D-95 revoke so automatic internet setup never turns
    /// on for a contact paired with "Also reach over the internet" off.
    pub async fn pair_decline_internet(&self, pin: PublicKey) -> Result<()> {
        self.transaction(0, true, move |_, st| {
            st.revoke(pin, false);
            Ok(())
        })
        .await
    }
}
