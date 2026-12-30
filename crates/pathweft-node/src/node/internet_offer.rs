//! Automatic internet setup between existing contacts (D-95). An offer is
//! one signed descriptor carried as an `Inner::InternetOffer` inside the
//! established secure session: never plaintext, never an outbox row (so it
//! can never take room from the person's own messages), and never over the
//! internet or a mailbox drop — the tick only sends where a nearby route
//! exists. Offers are not receipted; the bounded attempt schedule in the
//! authorization store is the retry mechanism, and an older receiver drops
//! the unknown kind as malformed (no reset, no receipt, session intact).
use super::*;
use crate::internet::offers::OfferDecision;

/// Offers sent in one tick, so a phone with many contacts nearby does not
/// storm them all at once; the rest follow on later ticks.
pub(super) const OFFER_SENDS_PER_TICK: usize = 4;

impl State {
    fn offer_store(&self) -> Option<crate::internet::transport_store::TransportStore> {
        self.internet_store.lock().unwrap().clone()
    }

    fn offer_now(&self) -> u64 {
        self.internet_clock()
            .unwrap_or_else(|| outbox::now_ms().unwrap_or(0) / 1000)
    }

    /// A nearby route to `id` exists (a direct hop or a discovery link),
    /// as opposed to a mailbox drop or the internet.
    pub(crate) fn nearby_route(&self, id: &NodeId) -> bool {
        let routed = self.router.lock().unwrap().next_hop(id).is_some();
        routed
            || self
                .discovery
                .as_ref()
                .is_some_and(|rt| rt.engine.lock().unwrap().has_route(*id))
    }

    async fn peer_speaks(&self, id: &NodeId) -> bool {
        let Some(sessions) = &self.sessions else {
            return false;
        };
        let Ok(guard) = sessions.lock(*id).await else {
            return false;
        };
        sessions.peer_speaks_locked(&guard).unwrap_or(false)
    }

    /// Seal and send one offer (or the one answer) directly. False when
    /// there is no established secure session to the pinned contact, the
    /// contact is blocked, or the nearby transmit fails; nothing is
    /// queued, so a failure costs no outbox room and no receipt waits.
    async fn send_offer_record(&self, pin: PublicKey, record: String, answer: bool) -> bool {
        let Some(sessions) = &self.sessions else {
            return false;
        };
        let id = pin.node_id();
        let offer = Inner::InternetOffer {
            id: Uuid::new_v4(),
            record,
            answer,
        };
        let plaintext = match offer.to_bytes() {
            Ok(p) => p,
            Err(_) => return false,
        };
        let sealed = {
            let guard = match sessions.lock(id).await {
                Ok(g) => g,
                Err(_) => return false,
            };
            if self.is_blocked(&id) || !sessions.peer_speaks_locked(&guard).unwrap_or(false) {
                return false;
            }
            match sessions.encrypt_locked(&guard, &plaintext) {
                Ok(s) => s,
                Err(_) => return false,
            }
        };
        self.note_active_send(id, &sealed);
        let packet = match self
            .identity
            .seal(pin, Payload::secure(&sealed.header, &sealed.ciphertext))
        {
            Ok(p) => p,
            Err(_) => return false,
        };
        self.counters.secure_sent.fetch_add(1, Ordering::Relaxed);
        self.emit(
            "internet_offer_sent",
            json!({"contact": id, "answer": answer}),
        );
        // `endpoint_reply` reports whether a discovered path was used; a
        // direct nearby hop answers false but was still transmitted.
        self.endpoint_reply(packet, None).await.is_ok()
    }

    /// Send our descriptor back as the single answer to a received offer.
    pub(super) async fn send_internet_offer_answer(&self, pin: PublicKey, source: NodeId) {
        if self.contact(&source) != Some(pin) || self.is_blocked(&source) {
            return;
        }
        let Some(store) = self.offer_store() else {
            return;
        };
        let Ok(Some(record)) = store.offer_answer_record(pin, self.offer_now()).await else {
            return;
        };
        self.send_offer_record(pin, record, true).await;
    }

    /// Handle a received offer under the contact lock. The caller (the
    /// secure receive) has authenticated the session; here the sender must
    /// still be exactly the pinned, unblocked contact. Returns whether our
    /// own descriptor should go back once (never for an answer).
    pub(super) async fn internet_offer_receive(
        &self,
        key: PublicKey,
        record: &str,
        was_answer: bool,
    ) -> Result<bool> {
        self.pair_apply_declines().await;
        let Some(store) = self.offer_store() else {
            return Ok(false);
        };
        // A store error (for example an unenrolled store on an older
        // build) must never abort the secure receive before its ratchet
        // commit: log-and-ignore here and answer nothing.
        let decision = match store
            .offer_receive(key, record.to_owned(), was_answer, self.offer_now())
            .await
        {
            Ok(decision) => decision,
            Err(_) => return Ok(false),
        };
        Ok(matches!(decision, OfferDecision::Imported { answer: true }))
    }

    /// One setup pass: use offers remembered from while internet chat was
    /// off, then send due offers to nearby pinned contacts. Returns how
    /// many offers were sent. Called by the holder that runs internet
    /// service (and directly in tests); a no-op without an attached store
    /// or while internet chat is not ready here.
    pub(crate) async fn internet_offer_tick(&self, now: u64) -> Result<usize> {
        // D2/H4: apply durable internet declines before any D-95 offer pass.
        self.pair_apply_declines().await;
        let Some(store) = self.offer_store() else {
            return Ok(0);
        };
        let policy = store.offer_policy();
        if !policy.ready || policy.advertised.is_empty() {
            return Ok(0);
        }
        let pins: Vec<PublicKey> = self.contacts.read().unwrap().values().copied().collect();
        for pin in store.offer_activate_pending(pins.clone(), now).await? {
            if self.contact(&pin.node_id()) == Some(pin) && !self.is_blocked(&pin.node_id()) {
                self.send_internet_offer_answer(pin, pin.node_id()).await;
            }
        }
        let mut sent = 0;
        for pin in store.offer_candidates(pins, now).await? {
            if sent >= OFFER_SENDS_PER_TICK {
                break;
            }
            let id = pin.node_id();
            if self.contact(&id) != Some(pin) || self.is_blocked(&id) || !self.nearby_route(&id) {
                continue;
            }
            if !self.peer_speaks(&id).await {
                continue;
            }
            let Some(record) = store.offer_record(pin, now).await? else {
                continue;
            };
            if self.send_offer_record(pin, record, false).await {
                sent += 1;
            }
        }
        Ok(sent)
    }

    /// An explicit "set up" for one contact: clears its stop and attempts
    /// setup now (using a remembered offer first when there is one).
    /// Returns whether a descriptor went out on the nearby path.
    pub(crate) async fn internet_offer_setup_now(&self, pin: PublicKey, now: u64) -> Result<bool> {
        let Some(store) = self.offer_store() else {
            return Ok(false);
        };
        store.setup_clear_stop(pin).await?;
        let id = pin.node_id();
        if self.contact(&id) != Some(pin) || self.is_blocked(&id) {
            return Ok(false);
        }
        if store
            .offer_activate_pending(vec![pin], now)
            .await?
            .contains(&pin)
        {
            self.send_internet_offer_answer(pin, id).await;
            return Ok(true);
        }
        if !self.nearby_route(&id) || !self.peer_speaks(&id).await {
            return Ok(false);
        }
        let Some(record) = store.offer_record(pin, now).await? else {
            return Ok(false);
        };
        Ok(self.send_offer_record(pin, record, false).await)
    }
}

impl Node {
    /// One automatic-setup pass at the current time (see
    /// `State::internet_offer_tick`).
    pub async fn internet_offer_tick(&self) -> Result<usize> {
        self.state.internet_offer_tick(self.state.offer_now()).await
    }

    /// The pinned public key for a contact id, if it is a contact here.
    pub fn contact_key(&self, id: NodeId) -> Option<PublicKey> {
        self.state.contact(&id)
    }

    /// Clear one contact's setup stop and try setup for it now.
    pub async fn internet_offer_setup_now(&self, pin: PublicKey) -> Result<bool> {
        self.state
            .internet_offer_setup_now(pin, self.state.offer_now())
            .await
    }
}
