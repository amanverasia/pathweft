//! Visiting a contact's published pages (docs/names-and-visits-design.md Part V, job V2):
//! asks, answers, per-contact limits, visit items and their bookkeeping.
//!
//! The author's memory of who asked is only this process's `VisitLimits` (at most an hour,
//! never written, logged or emitted). A visit item is a normal page item marked `visit`, so it
//! stays hidden from `item_list`, `item_received`, the 20 waiting sends and the chat lookups of
//! update and take-down.

use super::*;
use crate::items::{AddOutgoing, IncomingRow, OutgoingRecipient, StoredMeta, VISIT_ITEM_TTL_MS};
use crate::node::items::ChatRef;
use crate::pages::{AskAnswer, AskStartOutcome};
use pathweft_core::{ItemKind, PageLabel, PageMeta};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

const AUTHOR_ASKS_PER_HOUR: usize = 30;
const AUTHOR_PAGES_PER_HOUR: usize = 12;
const AUTHOR_AHEAD_PAGES_PER_HOUR: usize = 8;
const AUTHOR_WINDOW: Duration = Duration::from_secs(3600);
const VISITOR_UNANSWERED_ASKS_PER_DAY: usize = 4;
const VISITOR_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);
/// Growing waits when the internet session is not ready for loading ahead, then every 60 s.
const AHEAD_RETRY_WAITS_MS: [u64; 4] = [5_000, 15_000, 30_000, 60_000];

/// One pending loading-ahead retry for the whole node (never one per contact, never two at once).
#[derive(Default)]
pub(super) struct PageAheadAgain {
    running: bool,
    pending: bool,
    due_ms: u64,
    backoff_step: u32,
    task_gen: u64,
    last_served: Option<NodeId>,
}

/// What one loading-ahead contact check, or one pass over all contacts, still waits for.
#[derive(Default, Clone, Copy)]
struct AheadWait {
    /// At least one contact has a candidate but the internet session is not ready.
    not_ready: bool,
    /// At least one contact has a candidate but the 30 s internet gap is not over.
    gap: bool,
}

impl AheadWait {
    fn merge(&mut self, other: Self) {
        self.not_ready |= other.not_ready;
        self.gap |= other.gap;
    }
}

#[cfg(test)]
struct AheadTimerLiveGuard(Arc<std::sync::atomic::AtomicUsize>);

#[cfg(test)]
impl Drop for AheadTimerLiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What the author may answer with for one page ask (docs/names-and-visits V).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageAnswerLimit {
    /// Claim, list and, when a page is asked for, the page item.
    Page,
    /// Claim and list only: the 9th ahead page in an hour (or the eighth with eight items
    /// already running) is answered with the list so the visitor is not left owing an answer.
    ListOnly,
    /// Silence, also no list: past 30 asks or 12 pages in an hour.
    Silence,
}

/// Memory-only visit limits. Author entries name the contact for at most one hour and are
/// never saved, shown, logged or put into testing data.
#[derive(Default)]
pub(crate) struct VisitLimits {
    author_asks: HashMap<NodeId, VecDeque<Instant>>,
    author_pages: HashMap<NodeId, VecDeque<Instant>>,
    author_ahead_pages: HashMap<NodeId, VecDeque<Instant>>,
    /// Unanswered asks sent to a contact in the last 24 hours, by any way (nearby or over
    /// the internet). The limit keeps taps far below the 20 unanswered sends warning.
    unanswered_asks: HashMap<NodeId, VecDeque<Instant>>,
}

fn prune_window(map: &mut HashMap<NodeId, VecDeque<Instant>>, now: Instant, window: Duration) {
    map.retain(|_, times| {
        while times
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= window)
        {
            times.pop_front();
        }
        !times.is_empty()
    });
}

impl VisitLimits {
    fn author_take(
        map: &mut HashMap<NodeId, VecDeque<Instant>>,
        contact: NodeId,
        limit: usize,
    ) -> bool {
        let now = Instant::now();
        prune_window(map, now, AUTHOR_WINDOW);
        let times = map.entry(contact).or_default();
        if times.len() >= limit {
            return false;
        }
        times.push_back(now);
        true
    }

    /// Count one incoming ask from `contact`; false past 30 in an hour (silence, also no list).
    pub(crate) fn author_ask(&mut self, contact: NodeId) -> bool {
        Self::author_take(&mut self.author_asks, contact, AUTHOR_ASKS_PER_HOUR)
    }

    /// Decide one page answer to `contact`: past 12 pages in an hour it is silence (also no
    /// list); ahead answers are also at most 8 an hour per contact inside the 12, and a 9th
    /// ahead answer gets the list only (never silence, which would leave the visitor owing an
    /// answer and could stop loading ahead for a day).
    pub(crate) fn author_page(&mut self, contact: NodeId, ahead: bool) -> PageAnswerLimit {
        let now = Instant::now();
        prune_window(&mut self.author_pages, now, AUTHOR_WINDOW);
        prune_window(&mut self.author_ahead_pages, now, AUTHOR_WINDOW);
        if self
            .author_pages
            .get(&contact)
            .is_some_and(|times| times.len() >= AUTHOR_PAGES_PER_HOUR)
        {
            return PageAnswerLimit::Silence;
        }
        if ahead
            && self
                .author_ahead_pages
                .get(&contact)
                .is_some_and(|times| times.len() >= AUTHOR_AHEAD_PAGES_PER_HOUR)
        {
            return PageAnswerLimit::ListOnly;
        }
        self.author_pages.entry(contact).or_default().push_back(now);
        if ahead {
            self.author_ahead_pages
                .entry(contact)
                .or_default()
                .push_back(now);
        }
        PageAnswerLimit::Page
    }

    /// True while `contact` still owes an answer to an ask (an ahead ask is not sent then).
    pub(crate) fn owes_answer(&mut self, contact: NodeId) -> bool {
        let now = Instant::now();
        prune_window(&mut self.unanswered_asks, now, VISITOR_WINDOW);
        self.unanswered_asks
            .get(&contact)
            .is_some_and(|times| !times.is_empty())
    }

    /// Whether another ask to `contact` may go out now (at most four unanswered in 24 hours,
    /// nearby or over the internet). True means room; the caller records the send when it
    /// actually leaves.
    pub(crate) fn ask_room(&mut self, contact: NodeId) -> bool {
        let now = Instant::now();
        prune_window(&mut self.unanswered_asks, now, VISITOR_WINDOW);
        self.unanswered_asks
            .get(&contact)
            .is_none_or(|times| times.len() < VISITOR_UNANSWERED_ASKS_PER_DAY)
    }

    pub(crate) fn note_ask_sent(&mut self, contact: NodeId) {
        let now = Instant::now();
        prune_window(&mut self.unanswered_asks, now, VISITOR_WINDOW);
        self.unanswered_asks
            .entry(contact)
            .or_default()
            .push_back(now);
    }

    /// A valid claim/list arrived from `contact`: its unanswered asks are answered.
    pub(crate) fn note_answer(&mut self, contact: NodeId) {
        self.unanswered_asks.remove(&contact);
    }

    pub(crate) fn forget(&mut self, contact: NodeId) {
        self.author_asks.remove(&contact);
        self.author_pages.remove(&contact);
        self.author_ahead_pages.remove(&contact);
        self.unanswered_asks.remove(&contact);
    }
}

fn page_fresh_id() -> Uuid {
    Uuid::from_slice(&pathweft_core::random_secret()[..16]).expect("sixteen bytes")
}

fn page_fresh_key() -> [u8; 32] {
    *pathweft_core::random_secret()
}

impl State {
    fn visit_author_ask(&self, contact: NodeId) -> bool {
        self.pages_rt
            .lock()
            .unwrap()
            .visit_limits
            .author_ask(contact)
    }

    fn visit_author_page(&self, contact: NodeId, ahead: bool) -> PageAnswerLimit {
        self.pages_rt
            .lock()
            .unwrap()
            .visit_limits
            .author_page(contact, ahead)
    }

    fn visit_owes_answer(&self, contact: NodeId) -> bool {
        self.pages_rt
            .lock()
            .unwrap()
            .visit_limits
            .owes_answer(contact)
    }

    /// This phone is on Wi-Fi that is not metered: the direct-check network facts when the app
    /// reports them (Android 12+), otherwise the owner command `page_network` (older phones);
    /// unknown counts as not unmetered.
    pub(super) fn page_on_unmetered_wifi(&self) -> bool {
        match self.direct.facts() {
            Some(facts) => facts.kind == super::direct_check::DirectNetKind::Wifi && !facts.metered,
            None => self.page_unmetered_wifi.load(Ordering::Relaxed),
        }
    }

    /// `page_network` (D-152): the app reported whether this phone is on Wi-Fi that is not
    /// metered (older phones report only this, so the direct test stays off there).
    pub(super) fn page_network(&self, unmetered: bool) -> Value {
        let was = self.page_unmetered_wifi.load(Ordering::Relaxed);
        self.page_unmetered_wifi.store(unmetered, Ordering::Relaxed);
        self.page_ahead_on_network_change(was);
        json!({"unmetered": unmetered})
    }

    #[cfg(test)]
    pub(crate) fn set_page_ahead_for_test(&self, enabled: bool) {
        self.page_ahead_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Tests only: wait until every spawned loading-ahead pass has finished.
    #[cfg(test)]
    pub(crate) async fn page_ahead_idle_for_test(&self) {
        loop {
            let notified = self.page_ahead_idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.page_ahead_pending.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    #[cfg(test)]
    fn page_ahead_pending_add(&self) {
        self.page_ahead_pending.fetch_add(1, Ordering::SeqCst);
    }

    #[cfg(test)]
    fn page_ahead_pending_done(&self) {
        if self.page_ahead_pending.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.page_ahead_idle.notify_waiters();
        }
    }

    #[cfg(test)]
    pub(crate) fn page_ahead_timer_state_for_test(&self) -> (bool, bool, u64) {
        let timer = self.page_ahead_again.lock().unwrap();
        (timer.running, timer.pending, timer.due_ms)
    }

    #[cfg(test)]
    pub(crate) fn page_ahead_timer_live_for_test(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        Arc::clone(&self.page_ahead_timer_live)
    }

    #[cfg(test)]
    pub(crate) fn page_ahead_timer_max_live_for_test(&self) -> usize {
        self.page_ahead_timer_max_live.load(Ordering::SeqCst)
    }

    /// Tests only: the page clock moved, so wake the retry timer if it is now due.
    #[cfg(test)]
    pub(super) fn page_ahead_clock_advanced(&self) {
        let notify = {
            let timer = self.page_ahead_again.lock().unwrap();
            timer.running && timer.pending && timer.due_ms <= self.page_now_ms()
        };
        if notify {
            self.page_ahead_again_wake.notify_one();
        }
    }

    fn visit_ask_room(&self, contact: NodeId) -> bool {
        self.pages_rt.lock().unwrap().visit_limits.ask_room(contact)
    }

    fn visit_note_ask_sent(&self, contact: NodeId) {
        self.pages_rt
            .lock()
            .unwrap()
            .visit_limits
            .note_ask_sent(contact);
    }

    pub(super) fn visit_note_answer(&self, contact: NodeId) {
        self.pages_rt
            .lock()
            .unwrap()
            .visit_limits
            .note_answer(contact);
    }

    pub(super) fn visit_forget_contact(&self, contact: NodeId) {
        self.pages_rt.lock().unwrap().visit_limits.forget(contact);
    }

    /// Seal one visit ratchet packet (ask, list answer or visit item message). It counts
    /// toward the session's unanswered sends like any other packet; the visitor's four
    /// unanswered-ask limit keeps taps far below the 20-sends warning.
    async fn seal_visit_packet(
        &self,
        contact: NodeId,
        pin: PublicKey,
        plaintext: &[u8],
    ) -> Option<(Envelope, crate::sessions::Sealed)> {
        if self.is_blocked(&contact) || self.contact(&contact) != Some(pin) {
            return None;
        }
        let sessions = self.sessions.as_ref()?;
        let guard = sessions.lock(contact).await.ok()?;
        if self.is_blocked(&contact) || self.contact(&contact) != Some(pin) {
            return None;
        }
        let now_ms = self.session_now_ms().ok()?;
        if self
            .ensure_session_locked(sessions, &guard, contact, pin, now_ms)
            .is_err()
        {
            return None;
        }
        let sealed = sessions.encrypt_locked(&guard, plaintext).ok()?;
        let packet = self
            .identity
            .seal(pin, Payload::secure(&sealed.header, &sealed.ciphertext))
            .ok()?;
        self.note_active_send(contact, &sealed);
        self.counters.secure_sent.fetch_add(1, Ordering::Relaxed);
        Some((packet, sealed))
    }

    /// Send one ask (or its repeat) to a pinned, unblocked contact: nearby when in reach,
    /// otherwise over the internet when allowed. At most four unanswered asks in 24 hours
    /// count in all, by either way. Returns `nearby`, `internet` or `waiting`.
    pub(super) async fn send_page_ask_to(
        &self,
        contact: NodeId,
        pin: PublicKey,
        label: Option<&PageLabel>,
        have: u64,
    ) -> &'static str {
        if self.is_blocked(&contact) || self.contact(&contact) != Some(pin) {
            return "waiting";
        }
        if !self.visit_ask_room(contact) {
            return "waiting";
        }
        let nearby = self.item_nearby(contact, None);
        let internet_allowed = self.internet_direct_room(contact);
        if !nearby && !internet_allowed {
            return "waiting";
        }
        let inner = Inner::PageAsk {
            label: label.cloned(),
            have: label.map(|_| have),
            ahead: false,
        };
        let Ok(plaintext) = inner.to_bytes() else {
            return "waiting";
        };
        let mut packet: Option<(Envelope, crate::sessions::Sealed)> = None;
        if nearby {
            packet = self.seal_visit_packet(contact, pin, &plaintext).await;
            if let Some((packet_bytes, _)) = &packet
                && self
                    .item_transmit(packet_bytes, contact, None, false)
                    .await
                    .is_ok()
            {
                self.visit_note_ask_sent(contact);
                return "nearby";
            }
        }
        if internet_allowed {
            let (packet_bytes, _) = match packet {
                Some(packet) => packet,
                None => match self.seal_visit_packet(contact, pin, &plaintext).await {
                    Some(packet) => packet,
                    None => return "waiting",
                },
            };
            if self.queue_internet_direct(packet_bytes) {
                self.visit_note_ask_sent(contact);
                return "internet";
            }
        }
        "waiting"
    }

    /// Recheck pinned and unblocked, seal a claim/list answer and send it the way the ask
    /// came. Returns whether it left.
    async fn send_claim_answer(
        &self,
        contact: NodeId,
        pin: PublicKey,
        over_internet: bool,
        answer: &AskAnswer,
    ) -> bool {
        if self.is_blocked(&contact) || self.contact(&contact) != Some(pin) {
            return false;
        }
        let inner = Inner::PageClaim {
            page_key: answer.claim.page_key,
            identity: answer.claim.identity,
            signature: answer.claim.signature,
            shelf: answer.shelf.clone(),
        };
        let Ok(plaintext) = inner.to_bytes() else {
            return false;
        };
        let Some((packet, _)) = self.seal_visit_packet(contact, pin, &plaintext).await else {
            return false;
        };
        let sent = if over_internet {
            self.queue_internet_direct(packet)
        } else {
            self.item_transmit(&packet, contact, None, false)
                .await
                .is_ok()
        };
        if sent {
            self.pages_rt.lock().unwrap().claims_sent.insert(contact);
        }
        sent
    }

    /// The author answers one ask: pinned unblocked contact, under the limits, list always,
    /// and the page when its label is live on the list and newer than `have`.
    pub(super) async fn page_ask_received(
        &self,
        key: PublicKey,
        source: NodeId,
        over_internet: bool,
        label: Option<PageLabel>,
        have: Option<u64>,
        ahead: bool,
    ) {
        if self.is_blocked(&source) || self.contact(&source) != Some(key) {
            return;
        }
        if !self.visit_author_ask(source) {
            return;
        }
        let now = self.page_now_ms();
        let label_for_store = label.clone();
        let have_value = have.unwrap_or(0);
        let store = Arc::clone(&self.pages);
        let owner = self.identity.id();
        let answer = tokio::task::spawn_blocking(move || {
            store.own_ask_answer(owner, label_for_store.as_ref(), have_value, now)
        })
        .await;
        let Ok(Ok(mut answer)) = answer else {
            return;
        };
        if ahead && answer.page.is_some() && over_internet && !self.page_on_unmetered_wifi() {
            // An ahead ask over the internet is answered with the list only while this
            // phone is not on unmetered Wi-Fi.
            answer.page = None;
        }
        if answer.page.is_some() {
            match self.visit_author_page(source, ahead) {
                PageAnswerLimit::Page => {}
                PageAnswerLimit::ListOnly => answer.page = None,
                PageAnswerLimit::Silence => return,
            }
        }
        // Checked again before sending: pinned, unblocked, same key.
        if self.is_blocked(&source) || self.contact(&source) != Some(key) {
            return;
        }
        if !self
            .send_claim_answer(source, key, over_internet, &answer)
            .await
        {
            return;
        }
        if self.is_blocked(&source) || self.contact(&source) != Some(key) {
            return;
        }
        if let Some((header, html)) = answer.page
            && let Err(_error) = self
                .send_visit_page_item(source, &header, &html, now, ahead)
                .await
        {
            // A full item store leaves the list answer in place; the tap can be repeated.
        }
    }

    /// Create the page item with `visit` for one contact (24 hours, hidden from chats).
    async fn send_visit_page_item(
        &self,
        contact: NodeId,
        header: &pathweft_core::page::PageHeader,
        html: &[u8],
        now: u64,
        ahead: bool,
    ) -> Result<()> {
        let key = header.page_key;
        let label = header.label.clone();
        let version = header.page_version;
        let label_for_call = label.clone();
        let create = self
            .items_call(move |store| {
                if ahead {
                    store.prepare_ahead_visit_send(contact, key, label_for_call, version)
                } else {
                    store.prepare_visit_send(contact, key, label_for_call, version)
                }
            })
            .await?;
        if !create {
            // Same page and version already on its way: it simply goes on (and an ordinary
            // ask may have just cleared the ahead flag, so wake the stored-copy sender).
            self.item_wake();
            return Ok(());
        }
        let logical_id = page_fresh_id();
        let wire = page_fresh_id();
        let piece_key = page_fresh_key();
        self.item_keys.put(wire, piece_key);
        self.item_keys.save().await?;
        let mut item = Vec::with_capacity(header.bytes().len() + html.len());
        item.extend_from_slice(header.bytes());
        item.extend_from_slice(html);
        let add = AddOutgoing {
            logical_id,
            kind: ItemKind::Page,
            meta: StoredMeta::Page {
                header_len: header.bytes().len() as u32,
                page_key: key,
                label,
                version,
                gone: false,
                visit: true,
            },
            group_id: None,
            recipients: vec![OutgoingRecipient {
                recipient: contact,
                wire_item_id: wire,
                key: piece_key,
            }],
            item,
            created_ms: now,
            expiry_ms: now.saturating_add(VISIT_ITEM_TTL_MS),
            ahead,
        };
        match self.items_call(move |store| store.add_outgoing(add)).await {
            Ok(_) => {
                self.item_wake();
                Ok(())
            }
            Err(error) => {
                self.item_keys.remove(&wire);
                self.item_keys.save_soon();
                Err(error)
            }
        }
    }

    /// A visit offer arrived: true only for an open ask of the same contact, its claimed page
    /// key and the same label (checked before any row, key or fetch is made).
    pub(super) async fn page_visit_offer_fits(&self, source: NodeId, meta: &PageMeta) -> bool {
        let key = meta.page_key;
        let label = meta.label.clone();
        let now = self.page_now_ms();
        self.pages_call(move |store| Ok(store.visit_offer_fits(source, key, &label, now)))
            .await
            .unwrap_or(false)
    }

    pub(super) async fn page_visit_problem(
        &self,
        contact: NodeId,
        label: &PageLabel,
        problem: &'static str,
    ) {
        let label = label.clone();
        let now = self.page_now_ms();
        if let Ok(Some(revision)) = self
            .pages_call(move |store| store.ask_set_problem(contact, Some(&label), problem, now))
            .await
        {
            self.pages_changed(revision);
        }
        self.page_ahead_spawn_contact(contact);
    }

    pub(super) async fn page_visit_finished(&self, row: &IncomingRow, label: &PageLabel) {
        let contact = row.sender;
        let label = label.clone();
        let now = self.page_now_ms();
        if let Ok(Some(revision)) = self
            .pages_call(move |store| store.ask_complete(contact, &label, now))
            .await
        {
            self.visit_note_answer(contact);
            self.pages_changed(revision);
        }
        // When one ahead page is done, the next one follows.
        self.page_ahead_spawn_contact(contact);
    }

    /// A tap on another page replaces the open ask: stop any visit transfer still running for
    /// a different label from that contact.
    async fn cancel_other_incoming_visits(&self, contact: NodeId, label: Option<&PageLabel>) {
        let Ok(snapshot) = self.items_snapshot().await else {
            return;
        };
        let mut drop_ids = Vec::new();
        for row in &snapshot.rows {
            let crate::items::Row::Incoming(row) = row else {
                continue;
            };
            if row.sender != contact || !row.meta.is_visit() || !row.state.is_incomplete() {
                continue;
            }
            let same =
                label.is_some_and(|label| row.meta.page().is_some_and(|meta| meta.label == *label));
            if !same {
                drop_ids.push(row.item_id);
            }
        }
        for item_id in drop_ids {
            let _ = self
                .items_call(move |store| store.delete_item(item_id))
                .await;
        }
    }

    /// The visit item row goes once its page is stored.
    pub(super) async fn page_visit_row_gone(&self, item_id: Uuid) {
        let _ = self
            .items_call(move |store| store.delete_item(item_id))
            .await;
        self.item_wake();
    }

    async fn page_visit_in_flight(&self, contact: NodeId, label: &PageLabel) -> bool {
        let Ok(snapshot) = self.items_snapshot().await else {
            return false;
        };
        snapshot.rows.iter().any(|row| {
            let crate::items::Row::Incoming(row) = row else {
                return false;
            };
            if row.sender != contact || !row.meta.is_visit() || !row.state.is_incomplete() {
                return false;
            }
            row.meta.page().is_some_and(|meta| meta.label == *label)
        })
    }

    async fn page_visit_in_flight_any(&self, contact: NodeId) -> bool {
        let Ok(snapshot) = self.items_snapshot().await else {
            return false;
        };
        snapshot.rows.iter().any(|row| {
            let crate::items::Row::Incoming(row) = row else {
                return false;
            };
            row.sender == contact && row.meta.is_visit() && row.state.is_incomplete()
        })
    }

    fn page_ahead_note_sent(&self, contact: NodeId) {
        self.page_ahead_again.lock().unwrap().last_served = Some(contact);
    }

    /// Contacts ordered from just after the last one served, so several waiting contacts go round.
    fn page_ahead_contacts_in_turn(&self) -> Vec<NodeId> {
        let mut contacts = self.contact_ids();
        contacts.sort_unstable();
        let last = self.page_ahead_again.lock().unwrap().last_served;
        let len = contacts.len();
        if let Some(last) = last
            && let Some(pos) = contacts.iter().position(|contact| *contact == last)
            && len > 0
        {
            contacts.rotate_left((pos + 1) % len);
        }
        contacts
    }

    /// Cancel any pending loading-ahead retry (phone left unmetered Wi-Fi, or nothing left).
    fn page_ahead_cancel_again(&self) {
        let notify = {
            let mut timer = self.page_ahead_again.lock().unwrap();
            let had = timer.pending;
            timer.pending = false;
            timer.due_ms = 0;
            timer.backoff_step = 0;
            had
        };
        if notify {
            self.page_ahead_again_wake.notify_one();
        }
    }

    /// An internet session was just installed: start one normal pass over all contacts when
    /// this phone is on unmetered Wi-Fi, whether or not a retry was pending.
    pub(super) fn page_ahead_session_ready(&self) {
        if self.links.is_shutting_down() || !self.page_on_unmetered_wifi() {
            return;
        }
        self.page_ahead_spawn_all();
    }

    /// Remember what a finished pass still waits for, or stop the timer when nothing does.
    fn page_ahead_after_pass(self: &Arc<Self>, wait: AheadWait, now: u64, internet_due: u64) {
        if !self.page_on_unmetered_wifi() || (!wait.gap && !wait.not_ready) {
            self.page_ahead_cancel_again();
            return;
        }
        let mut notify = false;
        let mut spawn = false;
        {
            let mut timer = self.page_ahead_again.lock().unwrap();
            let due_not_ready = if wait.not_ready {
                let index = (timer.backoff_step as usize).min(AHEAD_RETRY_WAITS_MS.len() - 1);
                timer.backoff_step = timer.backoff_step.saturating_add(1);
                Some(now.saturating_add(AHEAD_RETRY_WAITS_MS[index]))
            } else {
                timer.backoff_step = 0;
                None
            };
            let due_gap = if wait.gap {
                let due = if internet_due == 0 { now } else { internet_due };
                Some(due.max(now))
            } else {
                None
            };
            let due = match (due_gap, due_not_ready) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            match due {
                Some(due) => {
                    let changed = !timer.pending || timer.due_ms != due;
                    timer.pending = true;
                    timer.due_ms = due;
                    notify |= changed;
                    spawn = !timer.running;
                }
                None => {
                    timer.pending = false;
                    timer.due_ms = 0;
                    timer.backoff_step = 0;
                    notify = true;
                }
            }
        }
        if spawn {
            self.page_ahead_ensure_task();
        }
        if notify {
            self.page_ahead_again_wake.notify_one();
        }
    }

    /// Start the one pending retry timer task if it is not running.
    fn page_ahead_ensure_task(self: &Arc<Self>) {
        if self.links.is_shutting_down() {
            return;
        }
        let task_gen = {
            let mut timer = self.page_ahead_again.lock().unwrap();
            if timer.running || !timer.pending {
                return;
            }
            timer.running = true;
            timer.task_gen = timer.task_gen.wrapping_add(1);
            timer.task_gen
        };
        let Some(state) = self.pages_self.get().and_then(std::sync::Weak::upgrade) else {
            self.page_ahead_again.lock().unwrap().running = false;
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            state.page_ahead_again.lock().unwrap().running = false;
            return;
        };
        let weak = Arc::downgrade(&state);
        let wake = Arc::clone(&state.page_ahead_again_wake);
        let mut shutdown = state.links.shutdown_receiver();
        #[cfg(test)]
        let live_guard = {
            let live = state.page_ahead_timer_live.fetch_add(1, Ordering::SeqCst) + 1;
            state
                .page_ahead_timer_max_live
                .fetch_max(live, Ordering::SeqCst);
            AheadTimerLiveGuard(Arc::clone(&state.page_ahead_timer_live))
        };
        let task = handle.spawn(async move {
            #[cfg(test)]
            let mut live_guard = Some(live_guard);
            loop {
                if *shutdown.borrow() {
                    break;
                }
                let Some(state) = weak.upgrade() else {
                    break;
                };
                let (run_now, due) = {
                    let timer = state.page_ahead_again.lock().unwrap();
                    if timer.task_gen != task_gen
                        || !timer.running
                        || !timer.pending
                        || !state.page_on_unmetered_wifi()
                        || state.links.is_shutting_down()
                    {
                        break;
                    }
                    let now = state.page_now_ms();
                    (timer.due_ms <= now, timer.due_ms)
                };
                if run_now {
                    let state_pass = Arc::clone(&state);
                    drop(state);
                    let _guard = state_pass.page_ahead_lock.lock().await;
                    if *shutdown.borrow() || state_pass.links.is_shutting_down() {
                        continue;
                    }
                    let should_run = {
                        let timer = state_pass.page_ahead_again.lock().unwrap();
                        timer.running
                            && timer.pending
                            && timer.task_gen == task_gen
                            && timer.due_ms <= state_pass.page_now_ms()
                            && state_pass.page_on_unmetered_wifi()
                    };
                    if !should_run {
                        continue;
                    }
                    let wait = state_pass.page_ahead_run_all_pass().await;
                    let now = state_pass.page_now_ms();
                    let due = if wait.gap {
                        state_pass.page_ahead_internet_due().await
                    } else {
                        0
                    };
                    state_pass.page_ahead_after_pass(wait, now, due);
                    continue;
                }
                let now = state.page_now_ms();
                let wait = Duration::from_millis(due.saturating_sub(now));
                drop(state);
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => break,
                    _ = wake.notified() => {}
                    _ = tokio::time::sleep(wait) => {}
                }
            }
            if let Some(state) = weak.upgrade() {
                let mut timer = state.page_ahead_again.lock().unwrap();
                // Drop the live count before releasing `running`, so a new timer can
                // never overlap this one.
                #[cfg(test)]
                drop(live_guard.take());
                if timer.task_gen == task_gen {
                    timer.running = false;
                    timer.pending = false;
                    timer.due_ms = 0;
                    timer.backoff_step = 0;
                }
            }
        });
        state.links.track_task(task);
    }

    async fn page_ahead_internet_due(&self) -> u64 {
        self.pages_call(|store| Ok(store.ahead_internet_due_ms()))
            .await
            .unwrap_or(0)
    }

    /// Start one loading-ahead pass in the background (after a list, message or finished page).
    pub(super) fn page_ahead_spawn_contact(&self, _contact: NodeId) {
        #[cfg(test)]
        if !self.page_ahead_enabled.load(Ordering::Relaxed) {
            return;
        }
        let Some(state) = self.pages_self.get().and_then(std::sync::Weak::upgrade) else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        #[cfg(test)]
        state.page_ahead_pending_add();
        handle.spawn(async move {
            let _guard = state.page_ahead_lock.lock().await;
            let wait = state.page_ahead_run_all_pass().await;
            let now = state.page_now_ms();
            let due = if wait.gap {
                state.page_ahead_internet_due().await
            } else {
                0
            };
            state.page_ahead_after_pass(wait, now, due);
            #[cfg(test)]
            state.page_ahead_pending_done();
        });
    }

    /// One loading-ahead pass over all contacts (this phone came onto unmetered Wi-Fi).
    pub(super) fn page_ahead_spawn_all(&self) {
        #[cfg(test)]
        if !self.page_ahead_enabled.load(Ordering::Relaxed) {
            return;
        }
        let Some(state) = self.pages_self.get().and_then(std::sync::Weak::upgrade) else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        #[cfg(any(test, feature = "test-support"))]
        state.page_ahead_all_spawns.fetch_add(1, Ordering::SeqCst);
        #[cfg(test)]
        state.page_ahead_pending_add();
        handle.spawn(async move {
            let _guard = state.page_ahead_lock.lock().await;
            let wait = state.page_ahead_run_all_pass().await;
            let now = state.page_now_ms();
            let due = if wait.gap {
                state.page_ahead_internet_due().await
            } else {
                0
            };
            state.page_ahead_after_pass(wait, now, due);
            #[cfg(test)]
            state.page_ahead_pending_done();
        });
    }

    async fn page_ahead_run_all_pass(self: &Arc<Self>) -> AheadWait {
        let mut wait = AheadWait::default();
        for contact in self.page_ahead_contacts_in_turn() {
            if self.is_blocked(&contact) {
                continue;
            }
            let one = self.page_ahead_run_contact(contact).await;
            wait.merge(one);
        }
        wait
    }

    pub(super) fn page_ahead_on_network_change(&self, was_unmetered: bool) {
        let now = self.page_on_unmetered_wifi();
        if was_unmetered != now {
            // Wakes stored-copy gates: visitor ahead fetches resume, author ahead uploads
            // stop (or go) on the new network.
            self.item_wake();
        }
        if !was_unmetered && now {
            self.page_ahead_spawn_all();
        } else if was_unmetered && !now {
            self.page_ahead_cancel_again();
        }
    }

    /// Send one ahead ask (`"ahead":true`), nearby first, otherwise over the internet only on
    /// unmetered Wi-Fi when the 30 s spacing allows.
    async fn send_ahead_ask_to(
        &self,
        contact: NodeId,
        pin: PublicKey,
        label: &PageLabel,
        have: u64,
        nearby: bool,
        internet_now_possible: bool,
    ) -> &'static str {
        if self.is_blocked(&contact) || self.contact(&contact) != Some(pin) {
            return "waiting";
        }
        if !self.visit_ask_room(contact) {
            return "waiting";
        }
        let inner = Inner::PageAsk {
            label: Some(label.clone()),
            have: Some(have),
            ahead: true,
        };
        let Ok(plaintext) = inner.to_bytes() else {
            return "waiting";
        };
        let mut packet: Option<(Envelope, crate::sessions::Sealed)> = None;
        if nearby {
            packet = self.seal_visit_packet(contact, pin, &plaintext).await;
            if let Some((packet_bytes, _)) = &packet
                && self
                    .item_transmit(packet_bytes, contact, None, false)
                    .await
                    .is_ok()
            {
                self.visit_note_ask_sent(contact);
                return "nearby";
            }
        }
        let now = self.page_now_ms();
        let internet_ok = internet_now_possible
            && self.page_on_unmetered_wifi()
            && self.internet_direct_room(contact)
            && self
                .pages_call(move |store| Ok(store.ahead_internet_ready(now)))
                .await
                .unwrap_or(false);
        if internet_ok {
            let (packet_bytes, _) = match packet {
                Some(packet) => packet,
                None => match self.seal_visit_packet(contact, pin, &plaintext).await {
                    Some(packet) => packet,
                    None => return "waiting",
                },
            };
            if self.queue_internet_direct(packet_bytes) {
                self.visit_note_ask_sent(contact);
                return "internet";
            }
        }
        "waiting"
    }

    /// Why an internet ahead ask cannot go out now, or `None` when it can. `Absent` and
    /// `NoRoute` wait for no timer: an installed session starts a pass, and a contact with no
    /// route is simply not reachable over the internet.
    async fn page_ahead_internet_wait(&self, contact: NodeId) -> Option<AheadWait> {
        let mut wait = AheadWait::default();
        if !self.page_on_unmetered_wifi() {
            return Some(wait);
        }
        match self.internet_direct_answer(contact) {
            super::internet::InternetDirectAnswer::Absent
            | super::internet::InternetDirectAnswer::NoRoute => return Some(wait),
            super::internet::InternetDirectAnswer::NotCurrent => {
                wait.not_ready = true;
                return Some(wait);
            }
            super::internet::InternetDirectAnswer::Allowed => {}
        }
        if !self.internet_send_room(contact) {
            wait.not_ready = true;
            return Some(wait);
        }
        let now = self.page_now_ms();
        let ready = self
            .pages_call(move |store| Ok(store.ahead_internet_ready(now)))
            .await
            .unwrap_or(false);
        if !ready {
            wait.gap = true;
        }
        wait.gap.then_some(wait)
    }

    async fn page_ahead_run_contact(&self, contact: NodeId) -> AheadWait {
        let wait = AheadWait::default();
        if self.is_blocked(&contact) {
            return wait;
        }
        let Some(pin) = self.contact(&contact) else {
            return wait;
        };
        let nearby = self.item_nearby(contact, None);
        if !nearby && !self.page_on_unmetered_wifi() {
            return wait;
        }
        if self.visit_owes_answer(contact) {
            return wait;
        }
        if self.page_visit_in_flight_any(contact).await {
            return wait;
        }
        let now = self.page_now_ms();
        let Ok(candidate) = self
            .pages_call(move |store| Ok(store.ahead_candidate(contact, now)))
            .await
        else {
            return wait;
        };
        let Some(candidate) = candidate else {
            return wait;
        };
        if !nearby && let Some(wait) = self.page_ahead_internet_wait(contact).await {
            return wait;
        }
        let internet_possible = self.page_on_unmetered_wifi() && self.internet_direct_room(contact);
        let now = self.page_now_ms();
        let candidate_for_call = candidate.clone();
        let Ok(Some(AskStartOutcome::Send {
            label: Some(label),
            have,
            asked_ms,
            ..
        })) = self
            .pages_call(move |store| store.begin_ahead_ask(contact, &candidate_for_call, now))
            .await
        else {
            return wait;
        };
        let sent = self
            .send_ahead_ask_to(contact, pin, &label, have, nearby, internet_possible)
            .await;
        let now = self.page_now_ms();
        let _ = self
            .pages_call(move |store| store.record_ahead_ask_sent(contact, asked_ms, sent, now))
            .await;
        if sent == "waiting" {
            return self
                .page_ahead_internet_wait(contact)
                .await
                .unwrap_or_default();
        }
        self.page_ahead_note_sent(contact);
        wait
    }

    /// After a sealed message from `contact`, repeat the open ask when it is still unanswered,
    /// at most three repeats and 60 seconds apart (docs/names-and-visits V step 5).
    pub(super) async fn page_ask_retry_on_receive(&self, contact: NodeId, key: PublicKey) {
        if self.is_blocked(&contact) || self.contact(&contact) != Some(key) {
            return;
        }
        let now = self.page_now_ms();
        let Ok(Some(retry)) = self
            .pages_call(move |store| store.ask_retry_ready(contact, now))
            .await
        else {
            return;
        };
        if let Some(label) = retry.label.as_ref()
            && self.page_visit_in_flight(contact, label).await
        {
            return;
        }
        let Some(pin) = self.contact(&contact) else {
            return;
        };
        let sent = self
            .send_page_ask_to(contact, pin, retry.label.as_ref(), retry.have)
            .await;
        let now = self.page_now_ms();
        if let Ok(Some(revision)) = self
            .pages_call(move |store| {
                store.record_page_ask_retry_sent(contact, retry.asked_ms, sent, now)
            })
            .await
        {
            self.pages_changed(revision);
        }
    }

    /// `page_visit` (V contract): ask for the list and optionally one page newer than held.
    pub(super) async fn page_visit(&self, contact: NodeId, label: Option<String>) -> Result<Value> {
        self.page_validate_chat(Some(ChatRef::Contact(contact)))?;
        let label = match label {
            None => None,
            Some(text) => Some(
                PageLabel::parse(&text)
                    .map_err(|_| anyhow::anyhow!("page_bad_label: invalid page label"))?,
            ),
        };
        let now = self.page_now_ms();
        let label_for_store = label.clone();
        let outcome = self
            .pages_call(move |store| store.start_page_ask(contact, label_for_store, now))
            .await?;
        match outcome {
            AskStartOutcome::Fresh { revision } => Ok(json!({
                "sent": "fresh",
                "page_revision": revision,
            })),
            AskStartOutcome::Send {
                label,
                have,
                page_key: _,
                track,
                asked_ms,
                revision,
            } => {
                self.pages_changed(revision);
                // A tap replaces an ahead ask with an ordinary one, so a waiting stored
                // copy fetch may start at once even on mobile data.
                self.item_wake();
                let Some(pin) = self.contact(&contact) else {
                    return Err(anyhow::anyhow!(
                        "page_bad_chat: not a pinned, unblocked contact"
                    ));
                };
                if track {
                    self.cancel_other_incoming_visits(contact, label.as_ref())
                        .await;
                }
                let sent = self
                    .send_page_ask_to(contact, pin, label.as_ref(), have)
                    .await;
                let mut final_revision = revision;
                if track {
                    let now = self.page_now_ms();
                    if let Ok(Some(new_revision)) = self
                        .pages_call(move |store| {
                            store.record_page_ask_sent(contact, asked_ms, sent, now)
                        })
                        .await
                    {
                        final_revision = new_revision;
                        self.pages_changed(new_revision);
                    }
                }
                Ok(json!({
                    "sent": sent,
                    "page_revision": final_revision,
                }))
            }
        }
    }
}
