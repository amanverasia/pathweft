//! Automatic internet setup between existing contacts (D-95): exchanging one
//! signed descriptor over the established secure session, with bounded
//! retries, a per-contact stop the user set, and at most one pending offer
//! per contact (32 in total) while internet chat is off here.
//!
//! The policy snapshot (whether internet chat is on and ready here, which
//! relays we advertise, which default relays may be accepted silently, and
//! contacts stopped before a Forget) belongs to the holder that runs the
//! internet service; it is handed in through [`TransportStore::set_offer_policy`]
//! and kept in memory only, so the persisted store format does not change.
use super::{
    descriptors::Signed,
    invites::ECHO_INTERVAL,
    transport_store::{State, TransportStore},
};
use anyhow::Result;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use pathweft_core::{PublicKey, internet::records::TransportDescriptor as Descriptor};
use serde::{Deserialize, Serialize};

/// How long an offer received while internet chat is off here is kept.
pub const PENDING_OFFER_LIFE_S: u64 = 7 * 86400;
/// In total, pending offers kept while internet chat is off.
pub const PENDING_OFFER_TOTAL: usize = 32;

/// Pauses between offer attempts: an hour, then four hours, then twelve
/// hours (and twelve-hourly after that) — at most a few attempts a day.
pub fn offer_delay(attempts: u32) -> u64 {
    match attempts {
        0 | 1 => 3600,
        2 => 4 * 3600,
        _ => 12 * 3600,
    }
}

/// What the service holder currently allows. Replaced on every host pass.
#[derive(Clone, Default)]
pub struct OfferPolicy {
    pub ready: bool,
    pub advertised: Vec<String>,
    pub default_allowed: Vec<String>,
    /// Contacts the user stopped, remembered outside the authorization
    /// store so a Forget does not forget them (see the Android bridge).
    pub stopped: Vec<PublicKey>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct OfferState {
    pub attempts: u32,
    /// Earliest time of the next attempt (0 while never attempted).
    pub next_at: u64,
    /// First attempt time.
    pub asked_at: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PendingOffer {
    pub record: String,
    pub expires: u64,
    pub generation: u64,
    pub sequence: u64,
    /// The stored offer was itself an answer; importing it needs no answer.
    pub answer: bool,
}

/// What receiving one offer came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OfferDecision {
    /// Imported; `answer` says whether our own descriptor goes back once.
    Imported { answer: bool },
    /// Internet chat is off here: kept (bounded) for when it turns on.
    Pending,
    /// Held for the existing relay-change consent; its relays are not used.
    Consent,
    /// Dropped quietly: stopped, blocked, busy, inferior, or already active
    /// (an answer never triggers another answer).
    Ignored,
}

impl State {
    /// A stop the user set, including one stored by a version up to 0.3.14:
    /// there a stopped contact kept its peer descriptor as the rollback
    /// floor but lost authorization and our own descriptor, and was not
    /// marked incomplete (that mark is for an expired invite exchange).
    pub(super) fn setup_stopped(&self, pin: PublicKey, policy: &OfferPolicy) -> bool {
        if policy.stopped.contains(&pin) {
            return true;
        }
        let Some(c) = self.contacts.get(&pin) else {
            return false;
        };
        match c.setup_stop {
            Some(stopped) => stopped,
            None => c.peer.is_some() && c.ours.is_none() && !c.authorized && !c.incomplete,
        }
    }

    fn live_active(&self, pin: PublicKey, now: u64) -> bool {
        self.contacts
            .get(&pin)
            .is_some_and(|c| c.current(now).is_ok())
    }

    /// Our descriptor text for `pin`, reusing the live one when it already
    /// names `advertised` (as `descriptor_export` does), else issuing a
    /// fresh sequence. The caller holds the entry and has checked policy.
    fn offer_export(
        &mut self,
        s: &TransportStore,
        pin: PublicKey,
        advertised: &[String],
        now: u64,
    ) -> Result<String> {
        let c = self.contacts.entry(pin).or_default();
        c.exported_at = now;
        if let Some(local) = &c.ours
            && let Ok(d) = local.live(now)
            && d.relays == advertised
            && d.capabilities == s.capabilities()
        {
            return Ok(d.export(&s.id, now)?);
        }
        let in_flight = c.authorized && c.ours.is_some();
        let d = self.issue(s, pin, advertised.to_vec(), false, now)?;
        if in_flight {
            self.contacts.get_mut(&pin).unwrap().start_update(now);
        }
        Ok(d.export(&s.id, now)?)
    }

    /// One received (or remembered) offer, under the store lock. Returns
    /// the decision and whether the store changed.
    fn receive_offer(
        &mut self,
        s: &TransportStore,
        pin: PublicKey,
        record: &str,
        was_answer: bool,
        now: u64,
        policy: &OfferPolicy,
    ) -> (OfferDecision, bool) {
        if self.contacts.get(&pin).is_some_and(|c| c.blocked)
            || self.setup_stopped(pin, policy)
            || self.allowed(pin).is_err()
        {
            return (OfferDecision::Ignored, false);
        }
        self.receive_offer_inner(s, pin, record, was_answer, now, policy)
    }

    fn receive_offer_inner(
        &mut self,
        s: &TransportStore,
        pin: PublicKey,
        record: &str,
        was_answer: bool,
        now: u64,
        policy: &OfferPolicy,
    ) -> (OfferDecision, bool) {
        let Ok(d) = Descriptor::import(record, now) else {
            return (OfferDecision::Ignored, false);
        };
        // The descriptor's identity must be exactly this contact's pinned key.
        if d.identity != pin || d.target != s.id.id() || d.mode != 1 {
            return (OfferDecision::Ignored, false);
        }
        if self.busy(pin) {
            // An invite exchange with this contact is still completing;
            // the invite wins and the offer can be retried later.
            return (OfferDecision::Ignored, false);
        }
        // A rolled-back descriptor is dropped outright, never held as a
        // pending offer and never answered.
        if self
            .contacts
            .get(&pin)
            .is_some_and(|c| c.check(&d).is_err())
        {
            return (OfferDecision::Ignored, false);
        }
        // A contact that stopped or forgot internet chat and set it up again
        // has new keys: its strictly newer descriptor goes through the normal
        // acceptance below (default relays silently, others with consent).
        let was_live = self.live_active(pin, now);
        let newer = self
            .contacts
            .get(&pin)
            .is_some_and(|c| matches!(c.check(&d), Ok(true)));
        let ready = policy.ready && !policy.advertised.is_empty();
        if was_live && !newer {
            // Never replace or downgrade an existing binding (for example
            // one from an invite) with an older or equal offer. With
            // internet chat off here a live contact never answers at all.
            // Otherwise an offer still gets our descriptor back once, so a
            // one-sided binding converges; an answer never triggers another
            // answer (no ping-pong), and repeated answers are throttled.
            if !ready || was_answer {
                return (OfferDecision::Ignored, false);
            }
            let c = self.contacts.get_mut(&pin).unwrap();
            if now < c.echoed_at.saturating_add(ECHO_INTERVAL) {
                return (OfferDecision::Ignored, false);
            }
            c.echoed_at = now;
            return (OfferDecision::Imported { answer: true }, true);
        }
        if !ready {
            // Internet chat is off here (or nothing is advertised yet):
            // keep at most one offer per contact, 32 in total, for at most
            // seven days or until the descriptor expires. Nothing is
            // imported and no relay is contacted.
            let held = self
                .contacts
                .get(&pin)
                .and_then(|c| c.pending_offer.as_ref())
                .map(|p| (p.generation, p.sequence));
            match held {
                Some(pair) if pair >= (d.generation, d.sequence) => {
                    return (OfferDecision::Pending, false);
                }
                Some(_) => {}
                None => {
                    let total = self
                        .contacts
                        .values()
                        .filter(|c| c.pending_offer.is_some())
                        .count();
                    if total >= PENDING_OFFER_TOTAL {
                        return (OfferDecision::Ignored, false);
                    }
                }
            }
            let c = self.contacts.entry(pin).or_default();
            c.pending_offer = Some(PendingOffer {
                record: record.to_owned(),
                expires: d.expires.min(now.saturating_add(PENDING_OFFER_LIFE_S)),
                generation: d.generation,
                sequence: d.sequence,
                answer: was_answer,
            });
            return (OfferDecision::Pending, true);
        }
        if was_live
            && self
                .contacts
                .get(&pin)
                .is_some_and(|c| c.declined == Some((d.generation, d.sequence)))
        {
            return (OfferDecision::Ignored, false);
        }
        // Only a live binding's relays exempt a re-offer from consent: a
        // stopped or revoked contact's stored peer is just a rollback
        // floor, and its relays (custom or default, under custom-only too)
        // must be asked about afresh.
        let old_relays = if was_live {
            self.contacts
                .get(&pin)
                .and_then(|c| c.peer.as_ref())
                .and_then(|p| p.historical().ok())
                .map(|old| old.relays)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let new_relays: Vec<&String> = d
            .relays
            .iter()
            .filter(|r| !old_relays.contains(r))
            .collect();
        let (always_ask, refused_relay, refused_all) = self
            .contacts
            .get(&pin)
            .map(|c| {
                (
                    c.declined.is_some() && c.declined_relays.is_empty(),
                    new_relays.iter().any(|r| c.declined_relays.contains(*r)),
                    c.declined.is_some() && d.relays.iter().all(|r| c.declined_relays.contains(r)),
                )
            })
            .unwrap_or((false, false, false));
        let bytes = match URL_SAFE_NO_PAD.decode(record.rsplit('/').next().unwrap_or_default()) {
            Ok(b) => b,
            Err(_) => return (OfferDecision::Ignored, false),
        };
        if always_ask
            || refused_relay
            || refused_all
            || (!new_relays.is_empty()
                && !new_relays
                    .iter()
                    .all(|r| policy.default_allowed.contains(*r)))
        {
            // Custom relays, previously refused relays, a refused removal
            // renewed, an always-ask refusal, or "use only relays you
            // added": hold the descriptor for the existing relay-change
            // consent and do not contact those relays before it. Our own
            // descriptor is issued now so an approval can complete the binding
            // at once.
            let mut changed = false;
            if self.contacts.get(&pin).is_none_or(|c| c.ours.is_none()) {
                if self
                    .issue(s, pin, policy.advertised.clone(), false, now)
                    .is_err()
                {
                    return (OfferDecision::Ignored, false);
                }
                changed = true;
            }
            let proposed = Signed {
                bytes,
                created: d.created,
            };
            let c = self.contacts.entry(pin).or_default();
            if c.proposed
                .as_ref()
                .is_none_or(|p| p.created != proposed.created || p.bytes != proposed.bytes)
            {
                c.proposed = Some(proposed);
                changed = true;
            }
            if c.pending_offer.take().is_some() {
                changed = true;
            }
            return (OfferDecision::Consent, changed);
        }
        // Accepted silently (D-90): every newly named relay is a default
        // relay this phone's own settings allow.
        let need_issue = self.contacts.get(&pin).is_none_or(|c| c.ours.is_none())
            || (was_live && newer && !was_answer);
        // When an already-active peer sends a strictly newer descriptor (for
        // example after Stop -> Set up, keeping our old descriptor as its
        // rollback floor), bumping our sequence with the same generation keeps
        // our receiving key intact while letting the peer's rollback floor
        // accept our answer.
        if need_issue
            && self
                .issue(s, pin, policy.advertised.clone(), false, now)
                .is_err()
        {
            return (OfferDecision::Ignored, false);
        }
        let c = self.contacts.entry(pin).or_default();
        if c.accept(&d, bytes).is_err() {
            return (OfferDecision::Ignored, false);
        }
        c.drop_repair_through(&d);
        c.proposed = None;
        c.pending_offer = None;
        if c.exported_at >= c.updating_since {
            c.confirm_update();
        }
        (
            OfferDecision::Imported {
                answer: !was_answer,
            },
            true,
        )
    }
}

impl TransportStore {
    /// Replace what automatic setup may currently do (host pass, in memory).
    pub fn set_offer_policy(&self, policy: OfferPolicy) {
        *self.offer_policy.lock().unwrap() = policy;
    }

    pub fn offer_policy(&self) -> OfferPolicy {
        self.offer_policy.lock().unwrap().clone()
    }

    /// An explicit "set up" by the user: clears a remembered stop and the
    /// attempt schedule for this contact. A pending offer is kept.
    pub async fn setup_clear_stop(&self, pin: PublicKey) -> Result<()> {
        self.transaction(0, true, move |_, st| {
            st.allowed(pin)?;
            let c = st.contacts.entry(pin).or_default();
            c.setup_stop = Some(false);
            c.offer = None;
            Ok(())
        })
        .await
    }

    /// Handle one received offer from the pinned contact `pin` (the node has
    /// already authenticated the session and checked the pin and block).
    pub async fn offer_receive(
        &self,
        pin: PublicKey,
        record: String,
        was_answer: bool,
        now: u64,
    ) -> Result<OfferDecision> {
        let policy = self.offer_policy();
        // Hold one disk permit across checking enrollment and either updating
        // `pending-offers.json` or running the store transaction, so enrollment
        // and pending-file drains cannot race with an incoming offer.
        self.disk(move |s| {
            if !s.dir.join("authorization").try_exists()? {
                return Ok(s.store_pending_offer_file(pin, &record, was_answer, now, &policy));
            }
            let mut st = s.load()?;
            let mut changed = st.expire(now) | st.reconcile_blocks();
            let (decision, did) = st.receive_offer(&s, pin, &record, was_answer, now, &policy);
            changed |= did;
            if changed {
                s.save(&st)?;
            }
            Ok(decision)
        })
        .await
    }

    /// Contacts due an attempt now: internet chat is ready here, the
    /// contact is not stopped, blocked, busy, awaiting consent or already
    /// active, and its pause has elapsed. Read only.
    pub async fn offer_candidates(&self, pins: Vec<PublicKey>, now: u64) -> Result<Vec<PublicKey>> {
        let policy = self.offer_policy();
        self.transaction(now, false, move |_, st| {
            Ok(offer_due(st, &pins, now, &policy))
        })
        .await
    }

    /// Export our descriptor for one due contact and record the attempt
    /// (its pause grows from here). `None` when it is no longer due.
    pub async fn offer_record(&self, pin: PublicKey, now: u64) -> Result<Option<String>> {
        let policy = self.offer_policy();
        self.transaction(now, false, move |s, st| {
            if offer_due(st, &[pin], now, &policy).is_empty() {
                return Ok(None);
            }
            let record = st.offer_export(s, pin, &policy.advertised, now)?;
            let c = st.contacts.get_mut(&pin).unwrap();
            let state = c.offer.get_or_insert(OfferState {
                attempts: 0,
                next_at: 0,
                asked_at: now,
            });
            state.attempts = state.attempts.saturating_add(1);
            state.next_at = now.saturating_add(offer_delay(state.attempts));
            s.save(st)?;
            Ok(Some(record))
        })
        .await
    }

    /// Our descriptor to send back as the one answer to an offer, when the
    /// contact is neither blocked nor stopped.
    pub async fn offer_answer_record(&self, pin: PublicKey, now: u64) -> Result<Option<String>> {
        let policy = self.offer_policy();
        self.transaction(now, false, move |s, st| {
            if !policy.ready
                || policy.advertised.is_empty()
                || st.busy(pin)
                || st.setup_stopped(pin, &policy)
                || st.contacts.get(&pin).is_none_or(|c| c.blocked)
            {
                return Ok(None);
            }
            let before = st
                .contacts
                .get(&pin)
                .map(|c| (c.ours.as_ref().map(|o| o.bytes.clone()), c.exported_at));
            let record = st.offer_export(s, pin, &policy.advertised, now)?;
            // Save only when the export issued a fresh descriptor or moved
            // the export time that confirmations compare against; reusing
            // an unchanged descriptor in the same second needs no fsync.
            let after = st
                .contacts
                .get(&pin)
                .map(|c| (c.ours.as_ref().map(|o| o.bytes.clone()), c.exported_at));
            if before != after {
                s.save(st)?;
            }
            Ok(Some(record))
        })
        .await
    }

    /// Use offers remembered while internet chat was off, now that it is
    /// on. Returns the contacts whose own descriptor should go back once.
    pub async fn offer_activate_pending(
        &self,
        pins: Vec<PublicKey>,
        now: u64,
    ) -> Result<Vec<PublicKey>> {
        let policy = self.offer_policy();
        if !policy.ready || policy.advertised.is_empty() {
            return Ok(vec![]);
        }
        // Hold one disk permit across draining `pending-offers.json` and
        // activating `c.pending_offer`, preserving unexpired entries for
        // contacts outside `pins` (for example single-pin `internet_offer_setup_now`).
        self.disk(move |s| {
            if !s.dir.join("authorization").try_exists()? {
                return Ok(vec![]);
            }
            let mut st = s.load()?;
            let mut changed = st.expire(now) | st.reconcile_blocks();
            let mut answer = vec![];
            let had_file = s.has_pending_file();
            if had_file {
                let loaded = s.load_pending_file();
                let loaded_len = loaded.len();
                let mut retained = vec![];
                for entry in loaded {
                    if entry.expires <= now {
                        continue;
                    }
                    if !pins.contains(&entry.pin) {
                        retained.push(entry);
                        continue;
                    }
                    let (decision, did) =
                        st.receive_offer(&s, entry.pin, &entry.record, entry.answer, now, &policy);
                    changed |= did;
                    if matches!(decision, OfferDecision::Imported { answer: true })
                        && !answer.contains(&entry.pin)
                    {
                        answer.push(entry.pin);
                    }
                }
                if changed {
                    s.save(&st)?;
                    changed = false;
                }
                if retained.is_empty() {
                    s.remove_pending_file();
                } else if retained.len() != loaded_len {
                    let _ = s.save_pending_file(&retained);
                }
            }
            for pin in pins {
                let Some(pending) = st.contacts.get(&pin).and_then(|c| c.pending_offer.clone())
                else {
                    continue;
                };
                if pending.expires <= now {
                    st.contacts.get_mut(&pin).unwrap().pending_offer = None;
                    changed = true;
                    continue;
                }
                let (decision, did) =
                    st.receive_offer(&s, pin, &pending.record, pending.answer, now, &policy);
                changed |= did;
                if matches!(decision, OfferDecision::Imported { answer: true })
                    && !answer.contains(&pin)
                {
                    answer.push(pin);
                }
            }
            if changed {
                s.save(&st)?;
            }
            Ok(answer)
        })
        .await
    }
}

fn offer_due(st: &State, pins: &[PublicKey], now: u64, policy: &OfferPolicy) -> Vec<PublicKey> {
    if !policy.ready || policy.advertised.is_empty() {
        return vec![];
    }
    let mut out = vec![];
    for &pin in pins {
        if st.setup_stopped(pin, policy) || st.busy(pin) || st.live_active(pin, now) {
            continue;
        }
        if let Some(c) = st.contacts.get(&pin)
            && (c.blocked || c.proposed.is_some())
        {
            continue;
        }
        let due = st
            .contacts
            .get(&pin)
            .and_then(|c| c.offer.as_ref())
            .is_none_or(|o| o.next_at <= now);
        if due {
            out.push(pin);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internet::descriptors::{Contact, Signed};
    use pathweft_core::Identity;
    use std::sync::Arc;

    const NOW: u64 = 1_750_000_000;
    const RELAY: &str = "wss://relay-a.org/";

    fn ready() -> OfferPolicy {
        OfferPolicy {
            ready: true,
            advertised: vec![RELAY.into()],
            default_allowed: vec![RELAY.into()],
            stopped: vec![],
        }
    }

    async fn pair() -> (
        TransportStore,
        TransportStore,
        PublicKey,
        PublicKey,
        std::path::PathBuf,
    ) {
        let dir = std::env::temp_dir().join(format!("pw-offers-{}", uuid::Uuid::new_v4()));
        let ia = Identity::generate().unwrap();
        let ib = Identity::generate().unwrap();
        let (ka, kb) = (ia.public_key(), ib.public_key());
        let a = TransportStore::new(&dir.join("a"), Arc::new(ia));
        let b = TransportStore::new(&dir.join("b"), Arc::new(ib));
        a.enroll().await.unwrap();
        b.enroll().await.unwrap();
        a.pin(kb).await.unwrap();
        b.pin(ka).await.unwrap();
        a.set_offer_policy(ready());
        b.set_offer_policy(ready());
        (a, b, ka, kb, dir)
    }

    async fn record_from(store: &TransportStore, pin: PublicKey, at: u64) -> String {
        store
            .descriptor_export(pin, vec![RELAY.into()], at)
            .await
            .unwrap()
    }

    /// A live two-way binding on `relays` (b's descriptor names them, both
    /// sides allow them silently).
    async fn live_pair_on(
        relays: Vec<String>,
    ) -> (
        TransportStore,
        TransportStore,
        PublicKey,
        PublicKey,
        std::path::PathBuf,
    ) {
        let (a, b, ka, kb, dir) = pair().await;
        a.set_offer_policy(OfferPolicy {
            ready: true,
            advertised: vec![RELAY.into()],
            default_allowed: relays.clone(),
            stopped: vec![],
        });
        let record = b.descriptor_export(ka, relays, NOW).await.unwrap();
        assert_eq!(
            a.offer_receive(kb, record, false, NOW).await.unwrap(),
            OfferDecision::Imported { answer: true }
        );
        let ans = a.offer_answer_record(kb, NOW).await.unwrap().unwrap();
        b.offer_receive(ka, ans, true, NOW).await.unwrap();
        (a, b, ka, kb, dir)
    }

    /// One side stops or forgets internet chat and sets it up again: the
    /// other side, still active, must learn the new descriptor.
    #[tokio::test]
    async fn an_active_contact_learns_the_newer_descriptor_after_a_new_setup() {
        let dir = std::env::temp_dir().join(format!("pw-offers-{}", uuid::Uuid::new_v4()));
        let ia = Arc::new(Identity::generate().unwrap());
        let ib = Arc::new(Identity::generate().unwrap());
        let (ka, kb) = (ia.public_key(), ib.public_key());
        let a = TransportStore::new(&dir.join("a"), ia.clone());
        let b = TransportStore::new(&dir.join("b"), ib);
        for (s, pin) in [(&a, kb), (&b, ka)] {
            s.enroll().await.unwrap();
            s.pin(pin).await.unwrap();
            s.set_offer_policy(ready());
        }
        let old = record_from(&a, kb, NOW).await;
        let got = b.offer_receive(ka, old.clone(), false, NOW).await.unwrap();
        assert_eq!(got, OfferDecision::Imported { answer: true });
        let peer = |now| {
            let b = b.clone();
            async move {
                b.transaction(now, false, move |_, st| {
                    Ok(st.contacts[&ka].current(now)?.1)
                })
                .await
                .unwrap()
            }
        };
        let before = peer(NOW).await;
        // The same identity with a fresh enrollment, as after "Forget".
        let again = TransportStore::new(&dir.join("a2"), ia);
        again.enroll().await.unwrap();
        again.pin(kb).await.unwrap();
        again.set_offer_policy(ready());
        let new = record_from(&again, kb, NOW + 10).await;
        let got = b.offer_receive(ka, new, false, NOW + 10).await.unwrap();
        assert_eq!(got, OfferDecision::Imported { answer: true });
        let after = peer(NOW + 10).await;
        assert!(after.generation > before.generation);
        assert_ne!(after.receiving_key, before.receiving_key);
        // The old one, replayed, changes nothing.
        b.offer_receive(ka, old, false, NOW + 20).await.unwrap();
        assert_eq!(peer(NOW + 20).await.generation, after.generation);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn forget_then_offer_from_stopped_contact_is_ignored() {
        // After "Forget internet setup" the store has no entry for the contact;
        // only OfferPolicy.stopped remembers the stop.
        let dir = std::env::temp_dir().join(format!("pw-offers-{}", uuid::Uuid::new_v4()));
        let ia = Identity::generate().unwrap();
        let ib = Identity::generate().unwrap();
        let (ka, kb) = (ia.public_key(), ib.public_key());
        let a = TransportStore::new(&dir.join("a"), Arc::new(ia));
        let b = TransportStore::new(&dir.join("b"), Arc::new(ib));
        a.enroll().await.unwrap();
        b.enroll().await.unwrap();
        b.pin(ka).await.unwrap();
        a.set_offer_policy(OfferPolicy {
            stopped: vec![kb],
            ..ready()
        });
        let record = record_from(&b, ka, NOW).await;
        let got = a.offer_receive(kb, record, false, NOW).await.unwrap();
        assert_eq!(got, OfferDecision::Ignored);
        let snap = a.snapshot(NOW).await.unwrap();
        assert!(snap.bindings.is_empty());
        assert_eq!(snap.stopped, vec![kb]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn stop_then_setup_on_one_side_converges_with_still_active_peer() {
        let (a, b, ka, kb, dir) = pair().await;
        let first = record_from(&b, ka, NOW).await;
        assert_eq!(
            a.offer_receive(kb, first, false, NOW).await.unwrap(),
            OfferDecision::Imported { answer: true }
        );
        let ans = a.offer_answer_record(kb, NOW).await.unwrap().unwrap();
        assert_eq!(
            b.offer_receive(ka, ans, true, NOW).await.unwrap(),
            OfferDecision::Imported { answer: false }
        );
        // A taps Stop (keeps B's descriptor as rollback floor), then Set up.
        a.revoke_contact(kb, false).await.unwrap();
        a.setup_clear_stop(kb).await.unwrap();
        let retry = a.offer_record(kb, NOW + 10).await.unwrap().unwrap();
        // B is still active, accepts A's strictly newer descriptor, and bumps
        // its own sequence so A's rollback floor accepts B's answer.
        assert_eq!(
            b.offer_receive(ka, retry, false, NOW + 10).await.unwrap(),
            OfferDecision::Imported { answer: true }
        );
        let b_ans = b.offer_answer_record(ka, NOW + 10).await.unwrap().unwrap();
        assert_eq!(
            a.offer_receive(kb, b_ans, true, NOW + 10).await.unwrap(),
            OfferDecision::Imported { answer: false }
        );
        assert_eq!(a.snapshot(NOW + 20).await.unwrap().bindings.len(), 1);
        assert_eq!(b.snapshot(NOW + 20).await.unwrap().bindings.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn invite_accept_on_live_contact_that_expires_preserves_live_binding() {
        let (a, b, ka, kb, dir) = pair().await;
        let record = record_from(&b, ka, NOW).await;
        assert_eq!(
            a.offer_receive(kb, record, false, NOW).await.unwrap(),
            OfferDecision::Imported { answer: true }
        );
        let answer = a.offer_answer_record(kb, NOW).await.unwrap().unwrap();
        b.offer_receive(ka, answer, true, NOW).await.unwrap();
        let before = b.snapshot(NOW).await.unwrap().bindings;
        assert_eq!(before.len(), 1);
        let old_key = before[0].local.receiving_key;
        // B accepts an invite from A that A never approves; after expiry, B's
        // existing live binding is restored intact.
        let inv = a
            .invite_create(vec![RELAY.into()], 3600, NOW)
            .await
            .unwrap();
        b.invite_accept(&inv.text, ka, vec![RELAY.into()], NOW + 10)
            .await
            .unwrap();
        let after = b.snapshot(NOW + 3700).await.unwrap();
        assert_eq!(after.bindings.len(), 1);
        assert_eq!(after.bindings[0].local.receiving_key, old_key);
        assert!(after.incomplete.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn refused_relay_in_offer_asks_for_consent_even_if_default() {
        let (a, b, ka, kb, dir) = pair().await;
        let second = "wss://relay-b.org/";
        a.set_offer_policy(OfferPolicy {
            ready: true,
            advertised: vec![RELAY.into()],
            default_allowed: vec![RELAY.into(), second.into()],
            stopped: vec![],
        });
        // Establish initial binding on RELAY, then refuse a proposed change to `second`.
        let r1 = record_from(&b, ka, NOW).await;
        assert_eq!(
            a.offer_receive(kb, r1, false, NOW).await.unwrap(),
            OfferDecision::Imported { answer: true }
        );
        let ans = a.offer_answer_record(kb, NOW).await.unwrap().unwrap();
        b.offer_receive(ka, ans, true, NOW).await.unwrap();
        // Force a refusal of `second` via consent: first disallow `second` as default.
        a.set_offer_policy(OfferPolicy {
            ready: true,
            advertised: vec![RELAY.into()],
            default_allowed: vec![RELAY.into()],
            stopped: vec![],
        });
        let r2 = b
            .descriptor_export(ka, vec![RELAY.into(), second.into()], NOW + 10)
            .await
            .unwrap();
        assert_eq!(
            a.offer_receive(kb, r2, false, NOW + 10).await.unwrap(),
            OfferDecision::Consent
        );
        a.relay_update_decide(kb, false, NOW + 11).await.unwrap();
        // Even if `second` is now in default_allowed, a renewed offer naming it
        // must still ask for consent (not silently accept a refused relay).
        a.set_offer_policy(OfferPolicy {
            ready: true,
            advertised: vec![RELAY.into()],
            default_allowed: vec![RELAY.into(), second.into()],
            stopped: vec![],
        });
        let r3 = b
            .descriptor_export(ka, vec![second.into()], NOW + 20)
            .await
            .unwrap();
        assert_eq!(
            a.offer_receive(kb, r3, false, NOW + 20).await.unwrap(),
            OfferDecision::Consent
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn schedule_grows_and_survives_reload() {
        let (a, _b, _ka, kb, dir) = pair().await;
        assert_eq!(a.offer_candidates(vec![kb], NOW).await.unwrap(), vec![kb]);
        let first = a
            .offer_record(kb, NOW)
            .await
            .unwrap()
            .expect("first attempt");
        assert!(first.starts_with("pathweft:internet-descriptor/1/"));
        // Not due again at once, and not within the first pause.
        assert!(a.offer_candidates(vec![kb], NOW).await.unwrap().is_empty());
        assert!(
            a.offer_candidates(vec![kb], NOW + 3599)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            a.offer_candidates(vec![kb], NOW + 3600).await.unwrap(),
            vec![kb]
        );
        a.offer_record(kb, NOW + 3600).await.unwrap().unwrap();
        // Second pause is four hours; the third is twelve.
        assert!(
            a.offer_candidates(vec![kb], NOW + 3600 + 14_399)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            a.offer_candidates(vec![kb], NOW + 3600 + 14_400)
                .await
                .unwrap(),
            vec![kb]
        );
        // A fresh store object on the same folder sees the same schedule.
        let again = TransportStore::new(&dir.join("a"), a.id.clone());
        again.set_offer_policy(ready());
        assert_eq!(
            again
                .offer_candidates(vec![kb], NOW + 3600 + 14_400)
                .await
                .unwrap(),
            vec![kb],
            "attempts survive a restart"
        );
        assert!(
            again
                .offer_candidates(vec![kb], NOW + 3600)
                .await
                .unwrap()
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn receive_imports_answers_once_and_never_answers_an_answer() {
        let (a, b, ka, kb, dir) = pair().await;
        let record = record_from(&b, ka, NOW).await;
        assert_eq!(
            a.offer_receive(kb, record.clone(), false, NOW)
                .await
                .unwrap(),
            OfferDecision::Imported { answer: true }
        );
        // Binding is live on a now.
        assert_eq!(a.snapshot(NOW).await.unwrap().bindings.len(), 1);
        // A replayed offer changes nothing; a repeat answer inside the
        // echo interval is throttled away, and one after it answers again
        // because the sender retries only on its bounded schedule.
        assert_eq!(
            a.offer_receive(kb, record.clone(), false, NOW)
                .await
                .unwrap(),
            OfferDecision::Imported { answer: true }
        );
        assert_eq!(
            a.offer_receive(kb, record.clone(), false, NOW + 1)
                .await
                .unwrap(),
            OfferDecision::Ignored
        );
        assert_eq!(
            a.offer_receive(kb, record.clone(), false, NOW + 600)
                .await
                .unwrap(),
            OfferDecision::Imported { answer: true }
        );
        // An answer is never answered.
        assert_eq!(
            a.offer_receive(kb, record, true, NOW).await.unwrap(),
            OfferDecision::Ignored
        );
        // Our schedule is done: no more attempts after success.
        assert!(a.offer_candidates(vec![kb], NOW).await.unwrap().is_empty());
        assert_eq!(b.offer_candidates(vec![ka], NOW).await.unwrap(), vec![ka]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn identity_target_and_expiry_are_exact() {
        let (a, b, ka, kb, dir) = pair().await;
        let ic = Identity::generate().unwrap();
        let kc = ic.public_key();
        let c = TransportStore::new(&dir.join("c"), Arc::new(ic));
        c.enroll().await.unwrap();
        c.pin(ka).await.unwrap();
        // A descriptor from someone else, presented as kb's offer.
        let foreign = record_from(&c, ka, NOW).await;
        assert_eq!(
            a.offer_receive(kb, foreign, false, NOW).await.unwrap(),
            OfferDecision::Ignored
        );
        // kb's descriptor for a different target (c), presented to a.
        b.pin(kc).await.unwrap();
        let wrong_target = record_from(&b, kc, NOW).await;
        assert_eq!(
            a.offer_receive(kb, wrong_target, false, NOW).await.unwrap(),
            OfferDecision::Ignored
        );
        // Expired: exported thirty-one days ago, offered now.
        let expired = record_from(&b, ka, NOW - 31 * 86400).await;
        assert_eq!(
            a.offer_receive(kb, expired, false, NOW).await.unwrap(),
            OfferDecision::Ignored
        );
        assert!(a.snapshot(NOW).await.unwrap().bindings.is_empty());
        assert!(a.snapshot(NOW).await.unwrap().pending_offers.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn older_descriptor_never_replaces_newer_pending_or_peer() {
        let (a, b, ka, kb, dir) = pair().await;
        // seq 1 at NOW, seq 2 (other relays) at NOW+10d.
        let seq1 = record_from(&b, ka, NOW).await;
        let seq2 = b
            .descriptor_export(ka, vec!["wss://relay-b.org/".into()], NOW + 10 * 86400)
            .await
            .unwrap();
        // While off, the newer pending offer is kept over the older.
        a.set_offer_policy(OfferPolicy::default());
        assert_eq!(
            a.offer_receive(kb, seq2.clone(), false, NOW + 10 * 86400)
                .await
                .unwrap(),
            OfferDecision::Pending
        );
        assert_eq!(
            a.offer_receive(kb, seq1.clone(), false, NOW + 10 * 86400)
                .await
                .unwrap(),
            OfferDecision::Pending
        );
        let snap = a.snapshot(NOW + 10 * 86400).await.unwrap();
        assert_eq!(snap.pending_offers, vec![kb]);
        // Turn on with relay-b allowed silently: the newer imports, and a
        // later replay of the older cannot downgrade the live binding.
        a.set_offer_policy(OfferPolicy {
            ready: true,
            advertised: vec![RELAY.into()],
            default_allowed: vec![RELAY.into(), "wss://relay-b.org/".into()],
            stopped: vec![],
        });
        assert_eq!(
            a.offer_activate_pending(vec![kb], NOW + 10 * 86400)
                .await
                .unwrap(),
            vec![kb]
        );
        let before = a.snapshot(NOW + 10 * 86400).await.unwrap().bindings[0]
            .remote
            .relays
            .clone();
        assert_eq!(before, vec!["wss://relay-b.org/"]);
        a.offer_receive(kb, seq1, false, NOW + 10 * 86400)
            .await
            .unwrap();
        let after = a.snapshot(NOW + 10 * 86400).await.unwrap().bindings[0]
            .remote
            .relays
            .clone();
        assert_eq!(before, after, "no downgrade by an older offer");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pending_is_bounded_and_expires_at_seven_days() {
        let dir = std::env::temp_dir().join(format!("pw-offers-{}", uuid::Uuid::new_v4()));
        let ia = Identity::generate().unwrap();
        let ka = ia.public_key();
        let a = TransportStore::new(&dir.join("a"), Arc::new(ia));
        a.enroll().await.unwrap();
        a.set_offer_policy(OfferPolicy::default()); // off
        let mut pins = vec![];
        for i in 0..(PENDING_OFFER_TOTAL + 2) {
            let ip = Identity::generate().unwrap();
            let kp = ip.public_key();
            let p = TransportStore::new(&dir.join(format!("p{i}")), Arc::new(ip));
            p.enroll().await.unwrap();
            p.pin(ka).await.unwrap();
            a.pin(kp).await.unwrap();
            let record = record_from(&p, ka, NOW).await;
            let got = a.offer_receive(kp, record, false, NOW).await.unwrap();
            if i < PENDING_OFFER_TOTAL {
                assert_eq!(got, OfferDecision::Pending, "peer {i}");
            } else {
                assert_eq!(got, OfferDecision::Ignored, "past the total bound");
            }
            pins.push(kp);
        }
        let snap = a.snapshot(NOW).await.unwrap();
        assert_eq!(snap.pending_offers.len(), PENDING_OFFER_TOTAL);
        // One per contact: a repeat offer replaces, never adds.
        assert_eq!(
            snap.pending_offers
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            PENDING_OFFER_TOTAL
        );
        // After seven days the remembered offers are gone even though the
        // descriptors themselves live thirty days.
        a.set_offer_policy(ready());
        assert!(
            a.offer_activate_pending(pins, NOW + PENDING_OFFER_LIFE_S + 1)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            a.snapshot(NOW + PENDING_OFFER_LIFE_S + 1)
                .await
                .unwrap()
                .pending_offers
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stopped_contacts_are_ignored_until_explicit_setup() {
        let (a, b, ka, kb, dir) = pair().await;
        let record = record_from(&b, ka, NOW).await;
        a.revoke_contact(kb, false).await.unwrap(); // the user taps Stop
        assert_eq!(
            a.offer_receive(kb, record.clone(), false, NOW)
                .await
                .unwrap(),
            OfferDecision::Ignored
        );
        assert!(a.offer_candidates(vec![kb], NOW).await.unwrap().is_empty());
        let snap = a.snapshot(NOW).await.unwrap();
        assert_eq!(snap.stopped, vec![kb]);
        // Blocked behaves the same, and an unblock does not clear the stop.
        a.revoke_contact(kb, true).await.unwrap();
        a.unblock(kb).await.unwrap();
        assert_eq!(
            a.offer_receive(kb, record.clone(), false, NOW)
                .await
                .unwrap(),
            OfferDecision::Ignored
        );
        // The explicit "set up" clears it.
        a.setup_clear_stop(kb).await.unwrap();
        assert_eq!(
            a.offer_receive(kb, record, false, NOW).await.unwrap(),
            OfferDecision::Imported { answer: true }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn legacy_stopped_shape_is_recognized() {
        // A contact stopped under 0.3.14: peer kept as the rollback floor,
        // no authorization, no own descriptor, not incomplete.
        let (a, _b, _ka, kb, dir) = pair().await;
        let policy = ready();
        let unknown = Identity::generate().unwrap().public_key();
        let shapes = a
            .transaction(NOW, false, move |_, st| {
                let mut c = Contact::default();
                let never_bound = {
                    st.contacts.insert(kb, c.clone());
                    st.setup_stopped(kb, &policy)
                };
                c.peer = Some(Signed {
                    bytes: vec![1],
                    created: NOW,
                });
                st.contacts.insert(kb, c.clone());
                let stopped = st.setup_stopped(kb, &policy);
                c.incomplete = true;
                st.contacts.insert(kb, c.clone());
                let incomplete = st.setup_stopped(kb, &policy);
                c.incomplete = false;
                c.setup_stop = Some(false);
                st.contacts.insert(kb, c);
                let cleared = st.setup_stopped(kb, &policy);
                Ok((
                    never_bound,
                    stopped,
                    incomplete,
                    cleared,
                    st.setup_stopped(unknown, &policy),
                ))
            })
            .await
            .unwrap();
        assert_eq!(shapes, (false, true, false, false, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pending_offer_survives_restart_and_activates() {
        let (a, b, ka, kb, dir) = pair().await;
        let record = record_from(&b, ka, NOW).await;
        a.set_offer_policy(OfferPolicy::default());
        assert_eq!(
            a.offer_receive(kb, record, false, NOW).await.unwrap(),
            OfferDecision::Pending
        );
        // A fresh store object (a restart) still holds the pending offer.
        let again = TransportStore::new(&dir.join("a"), a.id.clone());
        again.set_offer_policy(ready());
        assert_eq!(
            again.offer_activate_pending(vec![kb], NOW).await.unwrap(),
            vec![kb]
        );
        assert_eq!(again.snapshot(NOW).await.unwrap().bindings.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn policy_stopped_list_blocks_even_a_fresh_store() {
        // The forgotten-store case: setup_stop is unset (fresh store after
        // a Forget), but the holder's remembered stopped list still wins.
        let (a, b, ka, kb, dir) = pair().await;
        let record = record_from(&b, ka, NOW).await;
        a.set_offer_policy(OfferPolicy {
            stopped: vec![kb],
            ..ready()
        });
        assert_eq!(
            a.offer_receive(kb, record.clone(), false, NOW)
                .await
                .unwrap(),
            OfferDecision::Ignored
        );
        assert!(a.offer_candidates(vec![kb], NOW).await.unwrap().is_empty());
        a.set_offer_policy(ready());
        assert_eq!(
            a.offer_receive(kb, record, false, NOW).await.unwrap(),
            OfferDecision::Imported { answer: true }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn custom_relays_wait_for_existing_consent() {
        let (a, b, ka, kb, dir) = pair().await;
        // Nothing may be accepted silently here (custom-only world).
        a.set_offer_policy(OfferPolicy {
            ready: true,
            advertised: vec![RELAY.into()],
            default_allowed: vec![],
            stopped: vec![],
        });
        let record = record_from(&b, ka, NOW).await;
        assert_eq!(
            a.offer_receive(kb, record, false, NOW).await.unwrap(),
            OfferDecision::Consent
        );
        let snap = a.snapshot(NOW).await.unwrap();
        assert_eq!(snap.proposed, vec![kb]);
        assert!(snap.bindings.is_empty(), "not contacted before consent");
        assert_eq!(a.relay_updates(NOW).await.unwrap().len(), 1);
        // Declining keeps the binding off.
        assert!(
            a.relay_update_decide(kb, false, NOW)
                .await
                .unwrap()
                .is_none()
        );
        assert!(a.snapshot(NOW).await.unwrap().bindings.is_empty());
        // A fresh offer asks again (the peer retries rarely), and approving
        // through the existing consent completes the binding.
        let record = record_from(&b, ka, NOW).await;
        assert_eq!(
            a.offer_receive(kb, record, false, NOW).await.unwrap(),
            OfferDecision::Consent
        );
        assert!(
            a.relay_update_decide(kb, true, NOW)
                .await
                .unwrap()
                .is_some()
        );
        let snap = a.snapshot(NOW).await.unwrap();
        assert_eq!(snap.bindings.len(), 1);
        assert!(snap.proposed.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_contact_fields_read_both_ways() {
        // New JSON (with the offer fields) parses under a mirror of the
        // pre-change Contact shape, which has no deny_unknown_fields:
        // a 0.3.14 binary reads a newer store and ignores the additions.
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct OldSigned {
            bytes: Vec<u8>,
            created: u64,
        }
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct OldContact {
            ours: Option<OldSigned>,
            peer: Option<OldSigned>,
            authorized: bool,
            blocked: bool,
            overlap: Vec<(u64, u64, Vec<String>)>,
            incomplete: bool,
            updating: bool,
            proposed: Option<OldSigned>,
            seal: Option<u64>,
            echoed_at: u64,
            updating_since: u64,
            update_retry: Option<(u64, u64)>,
            exported_at: u64,
            declined: Option<(u64, u64)>,
            declined_relays: Vec<String>,
        }
        let c = Contact {
            setup_stop: Some(true),
            offer: Some(OfferState {
                attempts: 2,
                next_at: NOW + 10,
                asked_at: NOW,
            }),
            pending_offer: Some(PendingOffer {
                record: "pathweft:internet-descriptor/1/AA".into(),
                expires: NOW + 10,
                generation: 1,
                sequence: 1,
                answer: false,
            }),
            ..Default::default()
        };
        let text = serde_json::to_string(&c).unwrap();
        let old: OldContact = serde_json::from_str(&text).expect("old shape reads new store");
        assert!(!old.authorized && old.peer.is_none());
        // And new code reads an old store (fields absent) with defaults.
        let mut value: serde_json::Value = serde_json::to_value(&c).unwrap();
        let obj = value.as_object_mut().unwrap();
        obj.remove("setup_stop");
        obj.remove("offer");
        obj.remove("pending_offer");
        let back: Contact = serde_json::from_value(value).expect("new shape reads old store");
        assert_eq!(back.setup_stop, None);
        assert!(back.offer.is_none() && back.pending_offer.is_none());
    }

    #[tokio::test]
    async fn live_invite_accept_parks_rotation_and_expiry_keeps_binding_untouched() {
        let (a, b, ka, kb, dir) = live_pair_on(vec![RELAY.into()]).await;
        let old_key = b.snapshot(NOW).await.unwrap().bindings[0]
            .local
            .receiving_key;
        let before = b
            .transaction(NOW, false, move |_, st| {
                let c = &st.contacts[&ka];
                Ok((
                    c.ours.as_ref().unwrap().bytes.clone(),
                    c.seal,
                    c.overlap.clone(),
                    c.authorized,
                    c.incomplete,
                ))
            })
            .await
            .unwrap();
        let inv = a
            .invite_create(vec![RELAY.into()], 3600, NOW)
            .await
            .unwrap();
        b.invite_accept(&inv.text, ka, vec![RELAY.into()], NOW + 10)
            .await
            .unwrap();
        // While pending, outbound still uses the old key and the parked
        // rotation sits only on the exchange.
        let snap = b.snapshot(NOW + 20).await.unwrap();
        assert_eq!(snap.bindings.len(), 1);
        assert_eq!(snap.bindings[0].local.receiving_key, old_key);
        let before_pending = before.clone();
        let pending_key = b
            .transaction(NOW + 20, false, move |_, st| {
                let c = &st.contacts[&ka];
                assert_eq!(c.ours.as_ref().unwrap().bytes, before_pending.0);
                assert_eq!(c.seal, before_pending.1);
                assert_eq!(c.overlap, before_pending.2);
                let e = st.exchanges.iter().find(|e| e.pin == ka).unwrap();
                Ok(e.pending_ours
                    .as_ref()
                    .unwrap()
                    .live(NOW + 20)
                    .unwrap()
                    .receiving_key)
            })
            .await
            .unwrap();
        assert_ne!(pending_key, old_key);
        // Expiry drops only the exchange.
        let after = b.snapshot(NOW + 3700).await.unwrap();
        assert_eq!(after.bindings.len(), 1);
        assert_eq!(after.bindings[0].local.receiving_key, old_key);
        assert!(after.incomplete.is_empty());
        b.transaction(NOW + 3700, false, move |_, st| {
            let c = &st.contacts[&ka];
            assert_eq!(c.ours.as_ref().unwrap().bytes, before.0);
            assert_eq!(c.seal, before.1);
            assert_eq!(c.overlap, before.2);
            assert_eq!(c.authorized, before.3);
            assert_eq!(c.incomplete, before.4);
            assert!(st.exchanges.iter().all(|e| e.pin != ka));
            Ok(())
        })
        .await
        .unwrap();
        let _ = kb;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn live_invite_approval_promotes_pending_and_confirms_with_new_key() {
        use crate::internet::core_adapter::VerifiedControl;
        use pathweft_core::internet::{
            keys,
            records::{Body, TransportDescriptor as Descriptor},
        };
        let (a, b, ka, kb, dir) = live_pair_on(vec![RELAY.into()]).await;
        let inv = a
            .invite_create(vec![RELAY.into()], 3600, NOW)
            .await
            .unwrap();
        let intro = b
            .invite_accept(&inv.text, ka, vec![RELAY.into()], NOW + 10)
            .await
            .unwrap();
        let pending_key = b
            .transaction(NOW + 10, false, move |_, st| {
                Ok(st.exchanges[0]
                    .pending_ours
                    .as_ref()
                    .unwrap()
                    .live(NOW + 10)
                    .unwrap()
                    .receiving_key)
            })
            .await
            .unwrap();
        a.receive(
            VerifiedControl {
                author: keys::public_key(&intro.signer).unwrap(),
                recipient: intro.recipient,
                body: intro.body,
                created_at: NOW + 10,
            },
            false,
            NOW + 10,
        )
        .await
        .unwrap();
        let request = a.requests(NOW + 20).await.unwrap().remove(0);
        let approval = a.request_approve(request.id, NOW + 20).await.unwrap();
        // A waits in Reply for the confirmation.
        let a_key = a.snapshot(NOW + 20).await.unwrap().bindings[0]
            .local
            .receiving_key;
        assert_eq!(a.snapshot(NOW + 20).await.unwrap().confirming, vec![kb]);
        let confirm = b
            .receive(
                VerifiedControl {
                    author: keys::public_key(&approval.signer).unwrap(),
                    recipient: approval.recipient,
                    body: approval.body,
                    created_at: NOW + 20,
                },
                false,
                NOW + 20,
            )
            .await
            .unwrap()
            .expect("confirmation update");
        // B's confirmation is sealed with the new key and carries the
        // promoted descriptor to A's receiving key.
        assert_eq!(keys::public_key(&confirm.signer).unwrap(), pending_key);
        assert_eq!(confirm.recipient, a_key);
        let Body::Update(bytes) = &confirm.body else {
            panic!("confirmation is an update");
        };
        let sent = Descriptor::decode(bytes, NOW + 20).unwrap();
        assert_eq!(sent.receiving_key, pending_key);
        // Deliver it: A accepts, leaves Reply, and both seals are clear.
        a.receive(
            VerifiedControl {
                author: pending_key,
                recipient: confirm.recipient,
                body: confirm.body,
                created_at: NOW + 30,
            },
            false,
            NOW + 30,
        )
        .await
        .unwrap();
        assert!(a.snapshot(NOW + 30).await.unwrap().confirming.is_empty());
        for (store, other) in [(&a, kb), (&b, ka)] {
            store
                .transaction(NOW + 30, false, move |_, st| {
                    let c = &st.contacts[&other];
                    assert_eq!(c.seal, None);
                    assert!(!st.busy(other));
                    Ok(())
                })
                .await
                .unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn stopped_contact_reoffer_asks_consent_for_former_default_relays() {
        let (a, b, ka, kb, dir) = live_pair_on(vec![RELAY.into()]).await;
        // A stops B (peer kept only as a rollback floor), then sets up again
        // under custom-only: the former relay is no longer exempt.
        a.revoke_contact(kb, false).await.unwrap();
        a.setup_clear_stop(kb).await.unwrap();
        a.set_offer_policy(OfferPolicy {
            ready: true,
            advertised: vec![RELAY.into()],
            default_allowed: vec![],
            stopped: vec![],
        });
        let record = b
            .transaction(NOW + 10, false, move |s, st| {
                Ok(st
                    .issue(s, ka, vec![RELAY.into()], false, NOW + 10)?
                    .export(&s.id, NOW + 10)?)
            })
            .await
            .unwrap();
        assert_eq!(
            a.offer_receive(kb, record, false, NOW + 10).await.unwrap(),
            OfferDecision::Consent
        );
        assert_eq!(a.snapshot(NOW + 10).await.unwrap().proposed, vec![kb]);
        assert!(a.snapshot(NOW + 10).await.unwrap().bindings.is_empty());
        // Approving through the existing consent completes the binding.
        assert!(
            a.relay_update_decide(kb, true, NOW + 11)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(a.snapshot(NOW + 11).await.unwrap().bindings.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn always_ask_refusal_asks_again_even_on_relay_removal() {
        let second = "wss://relay-b.org/";
        let (a, b, ka, kb, dir) = live_pair_on(vec![RELAY.into(), second.into()]).await;
        // An old refusal whose relay list is empty means always ask.
        a.transaction(NOW, true, move |_, st| {
            let c = st.contacts.get_mut(&kb).unwrap();
            c.declined = Some((999, 999));
            c.declined_relays = vec![];
            Ok(())
        })
        .await
        .unwrap();
        // Removal only: the new offer names no new relay.
        let record = b
            .descriptor_export(ka, vec![RELAY.into()], NOW + 10)
            .await
            .unwrap();
        assert_eq!(
            a.offer_receive(kb, record, false, NOW + 10).await.unwrap(),
            OfferDecision::Consent
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refused_relay_removal_renewed_asks_again() {
        let second = "wss://relay-b.org/";
        let (a, b, ka, kb, dir) = live_pair_on(vec![RELAY.into(), second.into()]).await;
        a.transaction(NOW, true, move |_, st| {
            let c = st.contacts.get_mut(&kb).unwrap();
            c.declined = Some((999, 999));
            c.declined_relays = vec![RELAY.into()];
            Ok(())
        })
        .await
        .unwrap();
        // Removal of `second`: nothing new is named, but every remaining
        // relay was refused before, so it asks again.
        let record = b
            .descriptor_export(ka, vec![RELAY.into()], NOW + 10)
            .await
            .unwrap();
        assert_eq!(
            a.offer_receive(kb, record, false, NOW + 10).await.unwrap(),
            OfferDecision::Consent
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn live_contact_with_chat_off_never_answers_offers() {
        let (a, b, ka, kb, dir) = live_pair_on(vec![RELAY.into()]).await;
        a.set_offer_policy(OfferPolicy {
            ready: false,
            advertised: vec![RELAY.into()],
            default_allowed: vec![RELAY.into()],
            stopped: vec![],
        });
        let equal = record_from(&b, ka, NOW).await;
        assert_eq!(
            a.offer_receive(kb, equal, false, NOW).await.unwrap(),
            OfferDecision::Ignored
        );
        assert_eq!(a.offer_answer_record(kb, NOW).await.unwrap(), None);
        let snap = a.snapshot(NOW).await.unwrap();
        assert_eq!(snap.bindings.len(), 1);
        assert!(snap.pending_offers.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn consent_approval_after_peer_new_generation_bumps_our_sequence() {
        use pathweft_core::internet::records::{Body, TransportDescriptor as Descriptor};
        let dir = std::env::temp_dir().join(format!("pw-offers-{}", uuid::Uuid::new_v4()));
        let ia = Arc::new(Identity::generate().unwrap());
        let ib = Arc::new(Identity::generate().unwrap());
        let (ka, kb) = (ia.public_key(), ib.public_key());
        let a = TransportStore::new(&dir.join("a"), ia.clone());
        let b = TransportStore::new(&dir.join("b"), ib.clone());
        for (s, pin) in [(&a, kb), (&b, ka)] {
            s.enroll().await.unwrap();
            s.pin(pin).await.unwrap();
            s.set_offer_policy(ready());
        }
        let old = record_from(&b, ka, NOW).await;
        assert_eq!(
            a.offer_receive(kb, old, false, NOW).await.unwrap(),
            OfferDecision::Imported { answer: true }
        );
        let ans = a.offer_answer_record(kb, NOW).await.unwrap().unwrap();
        b.offer_receive(ka, ans, true, NOW).await.unwrap();
        let before = {
            let local = &a.snapshot(NOW).await.unwrap().bindings[0].local;
            (local.generation, local.sequence, local.receiving_key)
        };
        // The peer forgets and sets up again: a strictly newer generation,
        // held for consent under custom-only.
        let again = TransportStore::new(&dir.join("b2"), ib);
        again.enroll().await.unwrap();
        again.pin(ka).await.unwrap();
        again.set_offer_policy(ready());
        let fresh = again
            .descriptor_export(ka, vec!["wss://relay-b.org/".into()], NOW + 10)
            .await
            .unwrap();
        a.set_offer_policy(OfferPolicy {
            ready: true,
            advertised: vec![RELAY.into()],
            default_allowed: vec![],
            stopped: vec![],
        });
        assert_eq!(
            a.offer_receive(kb, fresh, false, NOW + 10).await.unwrap(),
            OfferDecision::Consent
        );
        let work = a
            .relay_update_decide(kb, true, NOW + 11)
            .await
            .unwrap()
            .expect("confirmation");
        let after = {
            let local = &a.snapshot(NOW + 11).await.unwrap().bindings[0].local;
            (local.generation, local.sequence, local.receiving_key)
        };
        assert_eq!(after.0, before.0);
        assert_eq!(after.1, before.1 + 1);
        assert_eq!(after.2, before.2);
        let Body::Update(bytes) = work.body else {
            panic!("confirmation is an update");
        };
        let confirmed = Descriptor::decode(&bytes, NOW + 11).unwrap();
        assert_eq!(confirmed.sequence, before.1 + 1);
        assert_eq!(confirmed.receiving_key, before.2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn unenrolled_receiver_remembers_offer_and_drains_after_enroll() {
        let dir = std::env::temp_dir().join(format!("pw-offers-{}", uuid::Uuid::new_v4()));
        let ia = Identity::generate().unwrap();
        let ib = Identity::generate().unwrap();
        let (ka, kb) = (ia.public_key(), ib.public_key());
        let a = TransportStore::new(&dir.join("a"), Arc::new(ia));
        a.enroll().await.unwrap();
        a.pin(kb).await.unwrap();
        a.set_offer_policy(ready());
        let b = TransportStore::new(&dir.join("b"), Arc::new(ib));
        b.set_offer_policy(ready());
        let record = record_from(&a, kb, NOW).await;
        assert_eq!(
            b.offer_receive(ka, record, false, NOW).await.unwrap(),
            OfferDecision::Pending
        );
        let file = b.dir.join("pending-offers.json");
        assert!(file.exists(), "remembered while unenrolled");
        b.enroll().await.unwrap();
        b.pin(ka).await.unwrap();
        assert_eq!(
            b.offer_activate_pending(vec![ka], NOW).await.unwrap(),
            vec![ka]
        );
        assert!(!file.exists(), "drained file removed");
        assert_eq!(b.snapshot(NOW).await.unwrap().bindings.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
