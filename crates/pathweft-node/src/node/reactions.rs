//! Personal reactions (0.3.23 step R5; design section 5).
//!
//! A reaction change is not an outbox row: it is a row in the chat's extras file with the
//! recipients that have not confirmed it. The owner's change takes effect only after 2 s
//! without another change to the same message (latest wins, one pending row per target in
//! the store). It is sealed and sent directly over the established session (nearby, else the
//! one-shot internet queue), confirmed by an ordinary receipt naming the reaction id, and
//! sent again at 5 min, 30 min, 2 h, then every 6 h, up to 7 days. Nothing here ever goes
//! to a contact that has not proved version 3, and a receipt is answered only after the
//! extras save has landed (on a blocking thread; a blocked chat file means no receipt).

use super::*;
use crate::chat_extras::{ChatId, PendingRow, TargetId};

/// Rest before a reaction change is sent, so rapid taps send only the latest.
pub(super) const DEBOUNCE_MS: u64 = 2_000;
/// Sender limit: reaction sends in any minute, all contacts together.
const OUT_LIMIT: usize = 30;
const OUT_WINDOW_MS: u64 = 60_000;
/// Receiver limit: reactions admitted from one person in one chat in an hour.
const IN_LIMIT: usize = 60;
const IN_WINDOW_MS: u64 = 60 * 60 * 1000;
/// A pending send is dropped 7 days after its first send.
const PENDING_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// Reaction sends in one tick, so a phone with many waiting does not storm them all at once.
const SENDS_PER_TICK: usize = 8;

fn resend_delay_ms(tries_after_send: u32) -> u64 {
    match tries_after_send {
        1 => 5 * 60 * 1000,
        2 => 30 * 60 * 1000,
        3 => 2 * 60 * 60 * 1000,
        _ => 6 * 60 * 60 * 1000,
    }
}

impl State {
    fn reactions_now(&self) -> u64 {
        outbox::now_ms().unwrap_or(0)
    }

    fn personal_chat(contact: NodeId) -> ChatId {
        ChatId::personal(contact)
    }

    /// Whether this contact's own sent texts still hold `id` (the `mine` side of a target).
    pub(super) fn own_sent_contains(&self, contact: NodeId, id: Uuid) -> bool {
        match self.outbox.lock().unwrap().personal_index() {
            Ok(mut rows) => rows.any(|row| row.contact == contact && row.id == id),
            Err(_) => false,
        }
    }

    fn received_contains(&self, contact: NodeId, id: Uuid) -> bool {
        match self.inbox.lock().unwrap().personal_index() {
            Ok(mut rows) => rows.any(|(peer, message, _)| peer == contact && message == id),
            Err(_) => false,
        }
    }

    /// Record the owner's reaction intent and return its emoji. The change itself is sent by
    /// the debounce flush (2 s of rest, latest wins); the checks that end in a named error
    /// happen here, so the screen can say why nothing will go out.
    pub(crate) async fn reaction_set(
        self: &Arc<Self>,
        contact: NodeId,
        message_id: Uuid,
        mine: bool,
        emoji: u8,
    ) -> Result<Value> {
        ensure!(emoji <= 6, "invalid emoji");
        ensure!(!message_id.is_nil(), "message_gone");
        self.contact(&contact).context("Contact unavailable")?;
        self.refuse_blocked(&contact)?;
        ensure!(self.peer_takes_new_forms(contact), "reaction_old_app");
        // A received text under the id of a sent message has no reactions of its own.
        ensure!(
            mine || !self.own_sent_contains(contact, message_id),
            "message_gone"
        );
        if mine {
            let row = {
                let outbox = self.outbox.lock().unwrap();
                outbox
                    .personal_index()?
                    .find(|row| row.contact == contact && row.id == message_id)
            };
            let Some(row) = row else {
                bail!("message_gone");
            };
            ensure!(row.confirmed_ms.is_some(), "reaction_not_delivered");
        } else {
            ensure!(self.received_contains(contact, message_id), "message_gone");
        }
        let generation = {
            let mut intents = self.reaction_intents.lock().unwrap();
            let entry = intents.entry((contact, message_id)).or_insert((emoji, 0));
            entry.0 = emoji;
            entry.1 = entry.1.wrapping_add(1);
            entry.1
        };
        let debounce = self.reaction_debounce_ms.load(Ordering::Relaxed);
        let this = Arc::clone(self);
        tokio::spawn(async move {
            sleep(Duration::from_millis(debounce)).await;
            this.reaction_intent_due(contact, message_id, generation)
                .await;
        });
        Ok(json!({"emoji": emoji}))
    }

    /// The debounce elapsed: send only if this intent is still the latest for its message.
    async fn reaction_intent_due(&self, contact: NodeId, message_id: Uuid, generation: u64) {
        let emoji = {
            let mut intents = self.reaction_intents.lock().unwrap();
            match intents.get(&(contact, message_id)) {
                Some((emoji, current)) if *current == generation => {
                    let emoji = *emoji;
                    intents.remove(&(contact, message_id));
                    Some(emoji)
                }
                _ => None,
            }
        };
        if let Some(emoji) = emoji {
            self.flush_reaction(contact, message_id, emoji).await;
        }
    }

    /// A change the screen already shows will not be made: the open chat reads again, which
    /// takes it back, and says so.
    fn reaction_dropped(&self, contact: NodeId) {
        self.emit(
            "chat_extras_changed",
            json!({"contact": contact, "reaction_dropped": true}),
        );
    }

    /// The owner's change to this message that is still resting, if any (shown at once).
    pub(super) fn reaction_intent(&self, contact: NodeId, message_id: Uuid) -> Option<u8> {
        self.reaction_intents
            .lock()
            .unwrap()
            .get(&(contact, message_id))
            .map(|(emoji, _)| *emoji)
    }

    /// Turn the owner's latest change into a pending send: apply it to the extras store,
    /// save (waiting), then send. A blocked chat file keeps the change in memory only and
    /// sends nothing, because nothing unconfirmed may be lost silently across a restart
    /// without the screens knowing — the pending row is dropped instead.
    async fn flush_reaction(&self, contact: NodeId, message_id: Uuid, emoji: u8) {
        let chat = Self::personal_chat(contact);
        if self.is_blocked(&contact)
            || !self.peer_takes_new_forms(contact)
            || self.chat_extras.blocked(chat)
        {
            self.reaction_dropped(contact);
            return;
        }
        let target = TargetId::personal(message_id);
        let mine = self.own_sent_contains(contact, message_id);
        // Review L1: the counter never restarts at 1. It is our own last `n` plus one, but at
        // least the current unix time in seconds, so a reset extras file (or a fresh install
        // of the same identity) still beats every `n` the receiver has stored.
        let now = self.reactions_now();
        let seconds = (now / 1000) as u32;
        let n = self
            .chat_extras
            .reaction_of(chat, target, self.identity.id())
            .map_or(seconds.max(1), |row| row.n.saturating_add(1).max(seconds));
        if self
            .chat_extras
            .apply_reaction(chat, target, self.identity.id(), emoji, n)
            .is_err()
        {
            self.reaction_dropped(contact);
            return;
        }
        let row = PendingRow {
            id: Uuid::new_v4(),
            target,
            emoji,
            n,
            awaiting: vec![contact],
            first_ms: now,
            next_ms: now,
            tries: 0,
        };
        if self.chat_extras.add_pending(chat, row.clone()).is_err() {
            return;
        }
        if self.chat_extras.save_and_wait(chat).await.is_err() {
            // Not kept on disk: drop the pending row (its change stays visible this run) and
            // send nothing that could be confirmed and then lost.
            self.chat_extras.confirm_pending(chat, row.id, contact);
            let _ = self.chat_extras.save(chat).await;
            return;
        }
        self.send_pending_reaction(chat, &row, mine).await;
    }

    /// Seal and send one pending reaction directly. True when it went out on a route (nearby
    /// or the one-shot internet queue); the resend time is then recorded. The sender limit
    /// (30 a minute in total) postpones by a second without sealing.
    async fn send_pending_reaction(&self, chat: ChatId, row: &PendingRow, mine: bool) -> bool {
        let TargetId::Personal(to) = row.target else {
            return false;
        };
        let contact = chat.id();
        // Review M3: the gate is checked before sealing (and before spending sender budget),
        // on every send including resends. While it is closed the row simply stays pending.
        if !self.peer_takes_new_forms(contact) {
            return false;
        }
        let now = self.reactions_now();
        let postponed = {
            let mut times = self.reaction_out_times.lock().unwrap();
            while times
                .front()
                .is_some_and(|at| now.saturating_sub(*at) >= OUT_WINDOW_MS)
            {
                times.pop_front();
            }
            if times.len() >= OUT_LIMIT {
                true
            } else {
                times.push_back(now);
                false
            }
        };
        if postponed {
            self.chat_extras
                .mark_pending_sent(chat, row.id, now.saturating_add(1_000));
            let _ = self.chat_extras.save(chat).await;
            return false;
        }
        let Some(sessions) = &self.sessions else {
            return false;
        };
        let Some(pin) = self.contact(&contact) else {
            return false;
        };
        if self.is_blocked(&contact) {
            return false;
        }
        let nearby = self.nearby_route(&contact);
        if !nearby && !self.internet_direct_room(contact) {
            return false;
        }
        let reaction = Inner::Reaction {
            id: row.id,
            to,
            mine,
            emoji: row.emoji,
            n: row.n,
        };
        let plaintext = match reaction.to_bytes() {
            Ok(p) => p,
            Err(_) => return false,
        };
        let sealed = {
            let guard = match sessions.lock(contact).await {
                Ok(g) => g,
                Err(_) => return false,
            };
            if self.is_blocked(&contact) || !sessions.peer_speaks_locked(&guard).unwrap_or(false) {
                return false;
            }
            match sessions.encrypt_locked(&guard, &plaintext) {
                Ok(s) => s,
                Err(_) => return false,
            }
        };
        self.note_active_send(contact, &sealed);
        let packet = match self
            .identity
            .seal(pin, Payload::secure(&sealed.header, &sealed.ciphertext))
        {
            Ok(p) => p,
            Err(_) => return false,
        };
        self.counters.secure_sent.fetch_add(1, Ordering::Relaxed);
        let sent = if nearby {
            self.endpoint_reply(packet, None).await.is_ok()
        } else {
            self.queue_internet_direct(packet)
        };
        if sent {
            let delay = resend_delay_ms(row.tries.saturating_add(1));
            self.chat_extras
                .mark_pending_sent(chat, row.id, now.saturating_add(delay));
            let _ = self.chat_extras.save(chat).await;
        }
        sent
    }

    /// One resend pass (called from the hello loop and directly in tests): drop pending
    /// sends past 7 days, then send what is due. Returns how many went out.
    pub(crate) async fn reactions_tick(&self) -> Result<usize> {
        let now = self.reactions_now();
        let mut sent = 0;
        for chat in self.chat_extras.chats() {
            let ChatId::Personal { id: contact } = chat else {
                continue;
            };
            if self.is_blocked(&contact) {
                continue;
            }
            if self
                .chat_extras
                .drop_pending_expired(chat, now, PENDING_TTL_MS)
                > 0
            {
                let _ = self.chat_extras.save(chat).await;
            }
            for row in self.chat_extras.pending_due(chat, now) {
                if sent >= SENDS_PER_TICK {
                    return Ok(sent);
                }
                if !row.awaiting.contains(&contact) {
                    continue;
                }
                let TargetId::Personal(to) = row.target else {
                    continue;
                };
                let mine = self.own_sent_contains(contact, to);
                if self.send_pending_reaction(chat, &row, mine).await {
                    sent += 1;
                }
            }
        }
        Ok(sent)
    }

    /// Receiver flood limit: at most 60 admitted reactions an hour from one person.
    pub(super) fn reaction_admit_in(&self, source: NodeId) -> bool {
        let now = self.reactions_now();
        let mut times = self.reaction_in_times.lock().unwrap();
        let queue = times.entry(source).or_default();
        while queue
            .front()
            .is_some_and(|at| now.saturating_sub(*at) >= IN_WINDOW_MS)
        {
            queue.pop_front();
        }
        if queue.len() >= IN_LIMIT {
            return false;
        }
        queue.push_back(now);
        true
    }

    /// Apply a received reaction (under the session lock, before the commit): keep the
    /// highest `n`, save first, and only then let the caller confirm. A reaction to a
    /// message this phone does not hold is confirmed and ignored (personal chats). Returns
    /// (receipt to send, changed).
    pub(super) async fn receive_reaction(
        &self,
        source: NodeId,
        reaction_id: Uuid,
        to: Uuid,
        mine: bool,
        emoji: u8,
        n: u32,
    ) -> (Option<Uuid>, bool) {
        // `mine` names the reactor's side; either of this phone's two stores proves the
        // message is held here, so a mismatch falls back to the other store instead of
        // losing the reaction.
        let _ = mine;
        if !self.received_contains(source, to) && !self.own_sent_contains(source, to) {
            return (Some(reaction_id), false);
        }
        let chat = Self::personal_chat(source);
        let target = TargetId::personal(to);
        // Review L1: what may be confirmed is decided against the row kept before applying.
        // A change is confirmed only when it was applied, when the kept row is already newer
        // (our change is superseded there), or when the kept row is the same change again
        // (`n` and emoji equal — a resend whose receipt was lost). An equal `n` with a
        // different emoji is a fork: confirming it would leave the sender believing a change
        // is shown here that is not.
        let existing = self.chat_extras.reaction_of(chat, target, source);
        let outcome = match self
            .chat_extras
            .apply_reaction(chat, target, source, emoji, n)
        {
            Ok(outcome) => outcome,
            Err(_) => return (None, false),
        };
        let changed = matches!(outcome, crate::chat_extras::ReactionOutcome::Applied);
        let confirm =
            changed || existing.is_some_and(|row| row.n > n || (row.n == n && row.emoji == emoji));
        if !confirm {
            return (None, false);
        }
        match self.chat_extras.save_and_wait(chat).await {
            Ok(()) => (Some(reaction_id), changed),
            // The change was not kept (blocked chat file): no receipt, so the sender sends
            // it again; applying the same `n` again is harmless.
            Err(_) => (None, changed),
        }
    }

    /// Answer a reaction with an ordinary receipt naming its id, on the answer record for
    /// `via` (the same minting the text receipt path uses, without an inbox slot).
    pub(super) async fn send_reaction_receipt(
        &self,
        key: PublicKey,
        source: NodeId,
        via: Option<u32>,
        reaction_id: Uuid,
    ) {
        let Some(sessions) = &self.sessions else {
            return;
        };
        let guard = match sessions.lock(source).await {
            Ok(g) => g,
            Err(_) => return,
        };
        if self.is_blocked(&source) {
            return;
        }
        let target = match sessions.reply_record_locked(&guard, via) {
            Ok(Some(id)) => id,
            _ => return,
        };
        let receipt = Inner::Receipt {
            message_id: reaction_id,
        };
        let plaintext = match receipt.to_bytes() {
            Ok(p) => p,
            Err(_) => return,
        };
        let sealed = match self.mint_on_locked(sessions, &guard, source, target, &plaintext) {
            Ok(Some(sealed)) => sealed,
            _ => return,
        };
        let packet = match self
            .identity
            .seal(key, Payload::secure(&sealed.header, &sealed.ciphertext))
        {
            Ok(p) => p,
            Err(_) => return,
        };
        self.counters
            .secure_receipts_sent
            .fetch_add(1, Ordering::Relaxed);
        let _ = self.endpoint_reply(packet, Some(reaction_id)).await;
    }
}

impl Node {
    /// Set (or with emoji 0 remove) the owner's reaction to one personal message. Returns
    /// `{"emoji": emoji}` once the intent is recorded; the send follows 2 s of rest.
    pub async fn reaction_set(
        &self,
        contact: NodeId,
        message_id: Uuid,
        mine: bool,
        emoji: u8,
    ) -> Result<Value> {
        self.state
            .reaction_set(contact, message_id, mine, emoji)
            .await
    }

    /// One reaction resend pass (see `State::reactions_tick`).
    pub async fn reactions_tick(&self) -> Result<usize> {
        self.state.reactions_tick().await
    }
}
