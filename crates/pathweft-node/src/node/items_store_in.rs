//! Receiving side of photos over the internet (E-134): accepted stored-copy
//! offers, one shared HTTPS transfer slot, the piece check-and-save path, the
//! done/delete order, retry schedules and cancellation on removal.
//!
//! The durable truth is the item store row (`IncomingRow::store` and its retry
//! fields). Everything here is memory only and holds no lock across an await.

use super::*;
use crate::internet::photo_store::{ByteRange, GetOutcome, ObjectId, PhotoStore};
use crate::internet::relay_pool::Generation;
use crate::items::{IncomingRow, IncomingStoreBadOutcome, ItemStoreError, Row, StoreSnapshot};
use crate::node::items::{ChatRef, ItemOfferMsg, item_now_ms, kind_name};
use crate::node::store_slot::StoreTransferGuard;
use pathweft_core::{
    ITEM_PIECE_TAG_BYTES, ItemKind, ItemRefuseReason, ItemWantStatus, MAX_ITEM_PIECE_BYTES,
    StorePlace, expected_piece_len, missing_item_ranges,
};

/// Repeated offers for an item we already have are answered at most this often.
const REPEAT_DONE_MS: u64 = 600_000;
/// Wake-driven retry is never more than once a minute.
const WAKE_MIN_MS: u64 = 60_000;
/// An authenticated internet message wakes an early retry only after this silence.
const QUIET_INTERNET_MSG_MS: u64 = 600_000;
/// At most this many early (wake-driven) tries per item in one hour.
const EARLY_TRIES_PER_HOUR: usize = 3;
const EARLY_WINDOW_MS: u64 = 3_600_000;
/// After a local error (read/save), no fetch is tried for this long.
const LOCAL_ERROR_MS: u64 = 30_000;
/// Bound on the repeated-offer answer memory.
const REPEAT_MEMORY: usize = 1024;
/// Bad stored copies per sender within 24 h before that sender is taken nearby only.
const BAD_COPY_LIMIT: usize = 8;
const BAD_COPY_WINDOW_MS: u64 = 24 * 60 * 60 * 1000;
/// Bound on the per-sender bad-copy memory.
const BAD_COPY_MEMORY: usize = 256;

#[derive(Default)]
struct BadCopies {
    times: Vec<u64>,
    ban_until: u64,
}

#[cfg(test)]
pub(crate) type AnswerLog = (
    Uuid,
    NodeId,
    Option<NodeId>,
    ItemWantStatus,
    Option<ItemRefuseReason>,
    bool,
);

#[derive(Default)]
pub(crate) struct StoreIn {
    pub(crate) store: PhotoStore,
    busy: bool,
    active_item: Option<Uuid>,
    active_peer: Option<NodeId>,
    active_group: Option<NodeId>,
    active_task: Option<tokio::task::JoinHandle<()>>,
    wake_pending: bool,
    /// Earlier wake-driven retry time for one item (memory only).
    early: HashMap<Uuid, u64>,
    /// Times of early tries per item in the rolling hour (memory only).
    early_history: HashMap<Uuid, Vec<u64>>,
    /// Last authenticated internet message arrival (store clock, memory only).
    last_auth_msg_ms: Option<u64>,
    /// Local read/save failure backoff (memory only).
    pub(super) local_hold_until: Option<u64>,
    /// Per-sender bad stored copies within the rolling day (memory only).
    bad_copies: HashMap<NodeId, BadCopies>,
    /// Item id -> last time a repeated `done` was answered.
    done_repeats: HashMap<Uuid, u64>,
    /// Tests only: added to the item store clock to move retry times.
    #[cfg(test)]
    pub(crate) shift_ms: u64,
    /// Tests only: every answer sent, with whether it went over the internet.
    #[cfg(test)]
    pub(crate) answers: Vec<AnswerLog>,
    /// Tests only: panic the next fetch task after it took the slot.
    #[cfg(test)]
    pub(crate) panic_next_fetch: bool,
    /// Tests only: the simulated panic has started (before the task unwinds).
    #[cfg(test)]
    pub(crate) panic_triggered: bool,
}

impl StoreIn {
    fn now_ms(&self) -> u64 {
        #[cfg(test)]
        let shift = self.shift_ms;
        #[cfg(not(test))]
        let shift = 0;
        item_now_ms().saturating_add(shift)
    }

    pub(super) fn hold_local_error(&mut self) {
        self.local_hold_until = Some(self.now_ms().saturating_add(LOCAL_ERROR_MS));
    }
}

/// Clears the active fetch marks on normal finish, cancellation or panic.
struct StoreInFetchGuard {
    state: Arc<State>,
    item_id: Uuid,
}

impl Drop for StoreInFetchGuard {
    fn drop(&mut self) {
        let mut inner = self
            .state
            .store_in
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if inner.active_item == Some(self.item_id) {
            inner.busy = false;
            inner.active_item = None;
            inner.active_peer = None;
            inner.active_group = None;
            inner.active_task = None;
            drop(inner);
            self.state.item_wake();
        }
    }
}

/// What the app sees as `"store"`: absent when none, `"waiting"` or `"downloading"`.
pub(super) fn incoming_store_state(row: &IncomingRow) -> Option<&'static str> {
    row.store.as_ref().map(|store| {
        if store.downloading {
            "downloading"
        } else {
            "waiting"
        }
    })
}

fn sealed_total_len(total_len: u32, piece_count: u16) -> usize {
    total_len as usize + usize::from(piece_count) * ITEM_PIECE_TAG_BYTES
}

fn piece_byte_span(
    row: &IncomingRow,
    range: pathweft_core::PieceRange,
    expected_total: usize,
) -> (u64, u64) {
    let start = u64::from(range.start) * MAX_ITEM_PIECE_BYTES as u64;
    let end = if range.end >= u32::from(row.piece_count) {
        expected_total as u64 - 1
    } else {
        u64::from(range.end) * MAX_ITEM_PIECE_BYTES as u64 - 1
    };
    (start, end)
}

impl State {
    pub(super) fn store_in_now(&self) -> u64 {
        #[cfg(test)]
        let shift = self.store_in.lock().unwrap().shift_ms;
        #[cfg(not(test))]
        let shift = 0;
        item_now_ms().saturating_add(shift)
    }

    /// Whether stored copies from this sender are still taken (false during the
    /// 24 h nearby-only window after 8 bad copies).
    pub(super) fn item_store_in_store_allowed(&self, sender: NodeId) -> bool {
        let now = self.store_in_now();
        let mut inner = self.store_in.lock().unwrap();
        match inner.bad_copies.get(&sender) {
            Some(record) if record.ban_until > now => false,
            Some(record) if record.ban_until != 0 => {
                inner.bad_copies.remove(&sender);
                true
            }
            _ => true,
        }
    }

    fn item_store_in_note_bad_copy(&self, sender: NodeId) {
        let now = self.store_in_now();
        let mut inner = self.store_in.lock().unwrap();
        if !inner.bad_copies.contains_key(&sender) && inner.bad_copies.len() >= BAD_COPY_MEMORY {
            inner.bad_copies.retain(|_, record| {
                record.ban_until > now
                    || record
                        .times
                        .iter()
                        .any(|at| now.saturating_sub(*at) < BAD_COPY_WINDOW_MS)
            });
            if inner.bad_copies.len() >= BAD_COPY_MEMORY
                && let Some(oldest) = inner
                    .bad_copies
                    .iter()
                    .min_by_key(|(_, record)| record.times.last().copied().unwrap_or(0))
                    .map(|(id, _)| *id)
            {
                inner.bad_copies.remove(&oldest);
            }
        }
        let record = inner.bad_copies.entry(sender).or_default();
        record
            .times
            .retain(|at| now.saturating_sub(*at) < BAD_COPY_WINDOW_MS);
        record.times.push(now);
        if record.times.len() >= BAD_COPY_LIMIT {
            record.times.clear();
            record.ban_until = now.saturating_add(BAD_COPY_WINDOW_MS);
        }
    }

    fn store_in_policy(&self) -> Option<Generation> {
        let endpoint = self.group_endpoint.lock().unwrap().upgrade()?;
        if !endpoint.current() {
            return None;
        }
        Some(endpoint.policy.clone())
    }

    fn store_in_group_member(&self, group: NodeId, peer: NodeId) -> bool {
        self.groups
            .group_members(group)
            .is_some_and(|members| members.contains(&peer) && members.contains(&self.identity.id()))
    }

    /// Ordinary chat with this pinned contact (or group text to this member)
    /// goes over the internet right now under the existing rules.
    fn store_in_internet_ok(&self, peer: NodeId, group: Option<NodeId>) -> bool {
        if self.is_blocked(&peer) || self.contact(&peer).is_none() {
            return false;
        }
        match group {
            None => self.internet_direct_allowed(peer) && self.internet_text_way(peer),
            Some(group) => {
                self.store_in_group_member(group, peer)
                    && self.internet_group(group, peer)
                    && self.internet_direct_allowed(peer)
            }
        }
    }

    pub(super) fn item_store_in_ready_internet(&self, peer: NodeId, group: Option<NodeId>) -> bool {
        self.store_in_internet_ok(peer, group)
    }

    /// Loading ahead: the stored copy of an ahead visit offer is not fetched while this
    /// phone's network is metered or unknown; a tap on the same page makes the ask ordinary.
    fn store_in_ahead_metered(&self, row: &IncomingRow) -> bool {
        if self.page_on_unmetered_wifi() {
            return false;
        }
        let Some(meta) = row.meta.page() else {
            return false;
        };
        meta.visit
            && self
                .pages
                .visit_ask_is_ahead(row.sender, meta.page_key, &meta.label)
    }

    /// A real change arrived: a new internet policy or network. A backed-off
    /// fetch may try early (once a minute, at most three an hour per item).
    pub(super) fn item_store_in_note_policy_changed(&self) {
        self.store_in.lock().unwrap().wake_pending = true;
        self.item_wake();
    }

    /// The first authenticated internet message after at least ten quiet minutes
    /// is a real change; continuous messages do not bring a retry forward.
    pub(super) fn item_store_in_note_internet_message(&self) {
        let now = self.store_in_now();
        let trigger = {
            let mut inner = self.store_in.lock().unwrap();
            let quiet = inner
                .last_auth_msg_ms
                .is_none_or(|last| now.saturating_sub(last) >= QUIET_INTERNET_MSG_MS);
            inner.last_auth_msg_ms = Some(now);
            if quiet {
                inner.wake_pending = true;
            }
            quiet
        };
        if trigger {
            self.item_wake();
        }
    }

    /// Stop the running fetch of one item (deleted, blocked, chat removed).
    pub(super) fn item_store_in_cancel_item(&self, item_id: Uuid) {
        let mut inner = self.store_in.lock().unwrap();
        if inner.active_item == Some(item_id) {
            if let Some(task) = inner.active_task.take() {
                task.abort();
            }
            inner.busy = false;
            inner.active_item = None;
            inner.active_peer = None;
            inner.active_group = None;
        }
        inner.early.remove(&item_id);
    }

    pub(super) fn item_store_in_cancel_peer(&self, peer: NodeId) {
        let mut inner = self.store_in.lock().unwrap();
        if inner.active_peer == Some(peer) {
            if let Some(task) = inner.active_task.take() {
                task.abort();
            }
            inner.busy = false;
            inner.active_item = None;
            inner.active_peer = None;
            inner.active_group = None;
        }
    }

    pub(super) fn item_store_in_cancel_group(&self, group: NodeId) {
        let mut inner = self.store_in.lock().unwrap();
        if inner.active_group == Some(group) {
            if let Some(task) = inner.active_task.take() {
                task.abort();
            }
            inner.busy = false;
            inner.active_item = None;
            inner.active_peer = None;
            inner.active_group = None;
        }
    }

    pub(super) fn item_store_in_cancel_all(&self) {
        let mut inner = self.store_in.lock().unwrap();
        if let Some(task) = inner.active_task.take() {
            task.abort();
        }
        inner.busy = false;
        inner.active_item = None;
        inner.active_peer = None;
        inner.active_group = None;
        inner.early.clear();
        inner.early_history.clear();
    }

    /// Stop the running fetch, if any, and wait until it has stopped: nothing
    /// from this node may reach the store after Node::stop.
    pub(super) async fn item_store_in_stop(&self) {
        let task = {
            let mut inner = self.store_in.lock().unwrap();
            let task = inner.active_task.take();
            inner.busy = false;
            inner.active_item = None;
            inner.active_peer = None;
            inner.active_group = None;
            inner.early.clear();
            inner.early_history.clear();
            task
        };
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    /// Offer gate for internet origin (requirement 1): only a pinned, unblocked
    /// contact on its established ratchet session, only a photo, only with a
    /// stored place, and groups only where group text goes over the internet.
    pub(super) fn item_store_in_offer_allowed(
        &self,
        key: PublicKey,
        source: NodeId,
        scope: Option<NodeId>,
        offer: &ItemOfferMsg,
    ) -> bool {
        if !internet::internet_origin() {
            return true;
        }
        if scope.is_some() || self.is_blocked(&source) || self.contact(&source) != Some(key) {
            return false;
        }
        if !matches!(offer.kind, ItemKind::Photo | ItemKind::Page) || offer.store.is_none() {
            return false;
        }
        if let Some(group) = offer.group_id
            && !self.internet_group(group, source)
        {
            return false;
        }
        true
    }

    /// A newer offer carries another stored place for a row we still wait on:
    /// cancel any old fetch and replace the place (at most four places per item).
    pub(super) async fn item_store_in_update_place(&self, row: &IncomingRow, place: StorePlace) {
        if !row.state.is_incomplete()
            || row.store_places >= crate::items::MAX_INCOMING_STORE_PLACES
            || !self.item_store_in_store_allowed(row.sender)
        {
            return;
        }
        if row.store.is_some_and(|old| {
            old.object_id == place.object_id && old.delete_token == place.delete_token
        }) {
            return;
        }
        self.item_store_in_cancel_item(row.item_id);
        let now = self.store_in_now();
        if let Err(ItemStoreError::Io(_)) = self
            .items
            .set_incoming_store_place_async(
                row.item_id,
                row.sender,
                place.object_id,
                place.delete_token,
                now,
            )
            .await
        {
            self.store_hold_all();
        }
        self.item_wake();
    }

    /// Send one ItemWant answer over the nearby route, else (for a stored copy)
    /// over the same internet path chat messages use now. Returns whether it left.
    pub(super) async fn item_store_in_send_answer(
        &self,
        item_id: Uuid,
        peer: NodeId,
        group: Option<NodeId>,
        status: ItemWantStatus,
        reason: Option<ItemRefuseReason>,
        allow_internet: bool,
    ) -> bool {
        #[cfg(test)]
        if status == ItemWantStatus::Done && self.items_rt.lock().unwrap().lose_done {
            // A lost answer: the node acts as if it left, but the sender never gets it.
            return true;
        }
        let inner = Inner::ItemWant {
            item_id,
            status,
            ranges: Vec::new(),
            reason,
        };
        let sent = if self.item_live(peer, group) {
            self.item_secure_send(peer, group, inner.clone())
                .await
                .is_ok()
        } else {
            false
        };
        if sent {
            self.item_store_in_note_answer(item_id, peer, group, status, reason, false);
            return true;
        }
        if !allow_internet || !self.store_in_internet_ok(peer, group) {
            return false;
        }
        let Some(pin) = self.contact(&peer) else {
            return false;
        };
        if self.is_blocked(&peer) || !self.internet_direct_room(peer) {
            return false;
        }
        let Ok(plaintext) = inner.to_bytes() else {
            return false;
        };
        let Some(sessions) = &self.sessions else {
            return false;
        };
        let sealed = {
            let Ok(guard) = sessions.lock(peer).await else {
                return false;
            };
            if self.is_blocked(&peer) {
                return false;
            }
            let Ok(now_ms) = self.session_now_ms() else {
                return false;
            };
            if self
                .ensure_session_locked(sessions, &guard, peer, pin, now_ms)
                .is_err()
            {
                return false;
            }
            let Ok(sealed) = sessions.encrypt_locked(&guard, &plaintext) else {
                return false;
            };
            sealed
        };
        self.note_active_send(peer, &sealed);
        let Ok(packet) = self
            .identity
            .seal(pin, Payload::secure(&sealed.header, &sealed.ciphertext))
        else {
            return false;
        };
        self.counters.secure_sent.fetch_add(1, Ordering::Relaxed);
        if !self.internet_direct_room(peer) || !self.queue_internet_direct(packet) {
            return false;
        }
        self.item_store_in_note_answer(item_id, peer, group, status, reason, true);
        true
    }

    fn item_store_in_note_answer(
        &self,
        item_id: Uuid,
        peer: NodeId,
        group: Option<NodeId>,
        status: ItemWantStatus,
        reason: Option<ItemRefuseReason>,
        internet: bool,
    ) {
        #[cfg(test)]
        self.store_in
            .lock()
            .unwrap()
            .answers
            .push((item_id, peer, group, status, reason, internet));
        #[cfg(not(test))]
        let _ = (item_id, peer, group, status, reason, internet);
    }

    /// Queue an answer for the item tick (retried when no route is up right now).
    pub(super) fn item_store_in_queue_answer(
        &self,
        item_id: Uuid,
        peer: NodeId,
        group: Option<NodeId>,
        status: ItemWantStatus,
        reason: Option<ItemRefuseReason>,
        internet_ok: bool,
    ) {
        self.items_rt.lock().unwrap().answer_routed(
            item_id,
            peer,
            group,
            status,
            reason,
            internet_ok,
        );
        self.item_wake();
    }

    /// A repeated offer for an item we have already received (or deleted):
    /// answer `done` again at most once per ten minutes and item.
    pub(super) async fn item_store_in_repeat_done(
        &self,
        item_id: Uuid,
        peer: NodeId,
        group: Option<NodeId>,
        allow_internet: bool,
    ) {
        let now = self.store_in_now();
        let allowed = {
            let mut inner = self.store_in.lock().unwrap();
            if inner
                .done_repeats
                .get(&item_id)
                .is_some_and(|at| now.saturating_sub(*at) < REPEAT_DONE_MS)
            {
                false
            } else {
                if inner.done_repeats.len() >= REPEAT_MEMORY {
                    inner
                        .done_repeats
                        .retain(|_, at| now.saturating_sub(*at) < REPEAT_DONE_MS);
                    if inner.done_repeats.len() >= REPEAT_MEMORY
                        && let Some((oldest, _)) = inner
                            .done_repeats
                            .iter()
                            .min_by_key(|(_, at)| **at)
                            .map(|(id, at)| (*id, *at))
                    {
                        inner.done_repeats.remove(&oldest);
                    }
                }
                inner.done_repeats.insert(item_id, now);
                true
            }
        };
        if !allowed {
            return;
        }
        let sent = self
            .item_store_in_send_answer(
                item_id,
                peer,
                group,
                ItemWantStatus::Done,
                None,
                allow_internet,
            )
            .await;
        if !sent {
            self.item_store_in_queue_answer(
                item_id,
                peer,
                group,
                ItemWantStatus::Done,
                None,
                allow_internet,
            );
        }
    }

    /// Complete a row whose store place is still present: same piece checks,
    /// hash and JPEG check as nearby pieces, but a wrong hash keeps the row and
    /// its place for the one retry instead of marking it broken.
    pub(super) async fn item_store_in_complete(self: &Arc<Self>, row: &IncomingRow) {
        let Some(store) = row.store else {
            return;
        };
        let item_id = row.item_id;
        let object_id = store.object_id;
        let now = item_now_ms();
        match self
            .items
            .complete_incoming_store_async(item_id, object_id, now)
            .await
        {
            Ok(_) => {
                if row.kind == ItemKind::Page {
                    // Verify the signed header, PageMeta and whole-item hash before the
                    // page store sees the bytes; done/refused answers ride the internet path.
                    self.item_page_after_bytes(row, true).await;
                } else {
                    self.item_store_in_after_complete_ok(row).await;
                }
            }
            Err(ItemStoreError::HashMismatch) => {
                if row.kind == ItemKind::Page {
                    self.item_page_fail(
                        row,
                        crate::items::IncomingFailReason::Broken,
                        Some(ItemRefuseReason::Bad),
                        true,
                    )
                    .await;
                } else {
                    self.item_store_in_wrong_bytes(row, object_id, true).await;
                }
            }
            Err(ItemStoreError::NotFound) | Err(ItemStoreError::NotReady) => {}
            Err(error) => {
                if matches!(error, ItemStoreError::Io(_)) {
                    self.store_hold_all();
                }
                let now = self.store_in_now();
                if let Err(ItemStoreError::Io(_)) = self
                    .items
                    .incoming_store_transient_failure_async(item_id, object_id, now)
                    .await
                {
                    self.store_hold_all();
                }
                self.item_wake();
            }
        }
    }

    async fn item_store_in_after_complete_ok(self: &Arc<Self>, row: &IncomingRow) {
        let item_id = row.item_id;
        let sent = self
            .item_store_in_send_answer(
                item_id,
                row.sender,
                row.group_id,
                ItemWantStatus::Done,
                None,
                true,
            )
            .await;
        if !sent {
            self.item_store_in_queue_answer(
                item_id,
                row.sender,
                row.group_id,
                ItemWantStatus::Done,
                None,
                true,
            );
        }
        let mut details = match row.group_id {
            Some(group) => ChatRef::Group(group),
            None => ChatRef::Contact(row.sender),
        }
        .json_fields();
        details["id"] = json!(item_id);
        details["kind"] = json!(kind_name(row.kind));
        details["author"] = json!(row.sender);
        if let Some(caption) = row.meta.caption() {
            details["caption"] = json!(caption);
        }
        self.emit("item_received", details);
        self.item_wake();
    }

    async fn item_store_in_wrong_bytes(
        self: &Arc<Self>,
        row: &IncomingRow,
        object_id: [u8; 16],
        queue_delete: bool,
    ) {
        let now = self.store_in_now();
        let outcome = self
            .items
            .incoming_store_bad_failure_async(row.item_id, object_id, now, queue_delete)
            .await;
        if matches!(outcome, Err(ItemStoreError::Io(_))) {
            self.store_hold_all();
        }
        if queue_delete && matches!(outcome, Ok((_, IncomingStoreBadOutcome::Retry))) {
            self.item_store_in_note_bad_copy(row.sender);
        }
        if let Ok((_, IncomingStoreBadOutcome::Dropped)) = outcome {
            if row.kind == ItemKind::Page {
                self.item_page_fail(
                    row,
                    crate::items::IncomingFailReason::Broken,
                    Some(ItemRefuseReason::Gone),
                    true,
                )
                .await;
            } else {
                let sent = self
                    .item_store_in_send_answer(
                        row.item_id,
                        row.sender,
                        row.group_id,
                        ItemWantStatus::Refused,
                        Some(ItemRefuseReason::Gone),
                        true,
                    )
                    .await;
                if !sent {
                    self.item_store_in_queue_answer(
                        row.item_id,
                        row.sender,
                        row.group_id,
                        ItemWantStatus::Refused,
                        Some(ItemRefuseReason::Gone),
                        true,
                    );
                }
            }
        }
        self.item_wake();
    }

    /// One pass of the stored-copy receiver: wake-driven early retries, then at
    /// most one fetched item. No lock is held across an await and no periodic
    /// tick is requested while a transfer runs or no internet way exists.
    pub(super) async fn items_store_in_pass(self: &Arc<Self>, snapshot: &StoreSnapshot) {
        let now = self.store_in_now();
        {
            let mut inner = self.store_in.lock().unwrap();
            if inner.busy || inner.active_item.is_some() {
                return;
            }
            if inner.local_hold_until.is_some_and(|until| until > now) {
                return;
            }
            if inner.wake_pending {
                inner.wake_pending = false;
                for row in &snapshot.rows {
                    let Row::Incoming(row) = row else { continue };
                    let Some(store) = row.store else { continue };
                    if !row.state.is_incomplete() {
                        continue;
                    }
                    let target = now.max(store.last_ms.saturating_add(WAKE_MIN_MS));
                    if store.next_ms > target {
                        let history = inner.early_history.entry(row.item_id).or_default();
                        history.retain(|at| now.saturating_sub(*at) < EARLY_WINDOW_MS);
                        if history.len() < EARLY_TRIES_PER_HOUR {
                            inner.early.insert(row.item_id, target);
                        }
                    }
                }
            }
        }
        let Some(policy) = self.store_in_policy() else {
            return;
        };
        let mut chosen: Option<(IncomingRow, crate::items::IncomingStoreRef, bool)> = None;
        {
            let inner = self.store_in.lock().unwrap();
            for row in &snapshot.rows {
                let Row::Incoming(row) = row else { continue };
                if !row.state.is_incomplete() || self.is_blocked(&row.sender) {
                    continue;
                }
                if self.store_in_ahead_metered(row) {
                    continue;
                }
                if let Some(group) = row.group_id
                    && !self.store_in_group_member(group, row.sender)
                {
                    continue;
                }
                let Some(store) = row.store else { continue };
                if !self.store_in_internet_ok(row.sender, row.group_id) {
                    continue;
                }
                if inner
                    .bad_copies
                    .get(&row.sender)
                    .is_some_and(|record| record.ban_until > now)
                {
                    continue;
                }
                if self.item_store_in_nearby_coming(row, now) {
                    continue;
                }
                let regular_due = store.next_ms <= now;
                let early_due = inner.early.get(&row.item_id).is_some_and(|at| *at <= now);
                if !regular_due && !early_due {
                    continue;
                }
                // A regularly due row always goes before an early retry, and a
                // failing row whose next_ms is still in the future is kept back.
                let early_only = !regular_due;
                let better = match &chosen {
                    None => true,
                    Some((old, _, old_early)) => {
                        (early_only, row.created_ms) < (*old_early, old.created_ms)
                    }
                };
                if better {
                    chosen = Some((row.clone(), store, early_only));
                }
            }
        }
        let Some((row, store, used_early)) = chosen else {
            return;
        };
        let Some(slot) = self.store_slot.try_take(None) else {
            return;
        };
        let (gate_tx, gate_rx) = oneshot::channel::<()>();
        let this = Arc::clone(self);
        let item_id = row.item_id;
        let peer = row.sender;
        let group = row.group_id;
        let active = StoreInFetchGuard {
            state: Arc::clone(self),
            item_id,
        };
        let task = tokio::spawn(async move {
            let _active = active;
            let _ = gate_rx.await;
            this.item_store_in_fetch_task(item_id, store.object_id, policy, slot)
                .await;
        });
        {
            let mut inner = self.store_in.lock().unwrap();
            inner.busy = true;
            inner.active_item = Some(item_id);
            inner.active_peer = Some(peer);
            inner.active_group = group;
            inner.active_task = Some(task);
            inner.early.remove(&item_id);
            if used_early {
                let history = inner.early_history.entry(item_id).or_default();
                history.retain(|at| now.saturating_sub(*at) < EARLY_WINDOW_MS);
                history.push(now);
            }
        }
        let _ = gate_tx.send(());
        self.item_wake();
    }

    async fn item_store_in_fetch_task(
        self: Arc<Self>,
        item_id: Uuid,
        object_id: [u8; 16],
        policy: Generation,
        slot: StoreTransferGuard,
    ) {
        #[cfg(test)]
        let panic_now = {
            let mut inner = self.store_in.lock().unwrap();
            let take = std::mem::take(&mut inner.panic_next_fetch);
            if take {
                inner.panic_triggered = true;
            }
            take
        };
        #[cfg(test)]
        if panic_now {
            panic!("simulated store fetch panic");
        }
        let result = self
            .item_store_in_fetch_loop(item_id, object_id, &policy, slot)
            .await;
        if result.is_err() {
            let now = self.store_in_now();
            if self
                .items
                .incoming_store_transient_failure_async(item_id, object_id, now)
                .await
                .is_err()
            {
                self.store_hold_all();
            }
        }
    }

    async fn item_store_in_fetch_loop(
        self: &Arc<Self>,
        item_id: Uuid,
        object_id: [u8; 16],
        policy: &Generation,
        slot: StoreTransferGuard,
    ) -> Result<()> {
        let _slot = slot;
        loop {
            let Some(row) =
                self.items_snapshot()
                    .await?
                    .rows
                    .into_iter()
                    .find_map(|row| match row {
                        Row::Incoming(row) if row.item_id == item_id => Some(row),
                        _ => None,
                    })
            else {
                return Ok(());
            };
            if !row.state.is_incomplete() || self.is_blocked(&row.sender) {
                return Ok(());
            }
            if self.store_in_ahead_metered(&row) {
                return Ok(());
            }
            if let Some(group) = row.group_id
                && !self.item_in_group(group, row.sender)
            {
                return Ok(());
            }
            let Some(store) = row.store else {
                return Ok(());
            };
            if store.object_id != object_id {
                return Ok(());
            }
            if !self.item_store_in_store_allowed(row.sender) {
                return Ok(());
            }
            let missing = missing_item_ranges(row.piece_count, &row.received);
            if missing.is_empty() {
                self.item_store_in_complete(&row).await;
                return Ok(());
            }
            let range = missing[0];
            let expected = sealed_total_len(row.total_len, row.piece_count);
            let (start, end) = piece_byte_span(&row, range, expected);
            let request_range = if range.start == 0 && range.end == u32::from(row.piece_count) {
                None
            } else {
                Some(ByteRange::new(start, end))
            };
            let now = self.store_in_now();
            if let Err(error) = self
                .items
                .begin_incoming_store_get_async(item_id, object_id, now)
                .await
            {
                if matches!(error, ItemStoreError::Io(_)) {
                    self.store_hold_all();
                }
                return Ok(());
            }
            let client = self.store_in.lock().unwrap().store;
            let mut body = Vec::new();
            let outcome = client
                .get(
                    policy,
                    ObjectId::new(object_id),
                    request_range,
                    expected,
                    &mut body,
                )
                .await;
            match outcome {
                GetOutcome::Fetched => {
                    let mut bad = false;
                    let mut stop_row = false;
                    let mut offset = 0usize;
                    for index in range.start..range.end {
                        let Some(want) = expected_piece_len(
                            row.total_len,
                            row.piece_size,
                            row.piece_count,
                            index,
                        ) else {
                            bad = true;
                            break;
                        };
                        let want = want + ITEM_PIECE_TAG_BYTES;
                        if offset + want > body.len() {
                            bad = true;
                            break;
                        }
                        let piece = body[offset..offset + want].to_vec();
                        offset += want;
                        match self
                            .items
                            .write_piece_store_async(item_id, object_id, index, piece)
                            .await
                        {
                            Ok(_) => {}
                            Err(ItemStoreError::InvalidPiece) => {
                                bad = true;
                                break;
                            }
                            Err(ItemStoreError::NotFound) | Err(ItemStoreError::NotReady) => {
                                stop_row = true;
                                break;
                            }
                            Err(ItemStoreError::Io(_))
                            | Err(ItemStoreError::Closed)
                            | Err(ItemStoreError::JobQueueFull) => {
                                self.store_hold_all();
                                return Err(anyhow::anyhow!("local piece write failed"));
                            }
                            Err(_) => {
                                stop_row = true;
                                break;
                            }
                        }
                    }
                    if stop_row {
                        return Ok(());
                    }
                    if bad {
                        if row.kind == ItemKind::Page {
                            self.item_page_fail(
                                &row,
                                crate::items::IncomingFailReason::Broken,
                                Some(ItemRefuseReason::Bad),
                                true,
                            )
                            .await;
                        } else {
                            self.item_store_in_wrong_bytes(&row, object_id, true).await;
                        }
                        return Ok(());
                    }
                    let now = self.store_in_now();
                    if let Err(ItemStoreError::Io(_)) = self
                        .items
                        .incoming_store_get_succeeded_async(item_id, object_id, now)
                        .await
                    {
                        self.store_hold_all();
                        return Ok(());
                    }
                    tokio::task::yield_now().await;
                    continue;
                }
                GetOutcome::Gone => {
                    self.item_store_in_wrong_bytes(&row, object_id, false).await;
                    return Ok(());
                }
                GetOutcome::BadServer | GetOutcome::Offline => {
                    let now = self.store_in_now();
                    if let Err(ItemStoreError::Io(_)) = self
                        .items
                        .incoming_store_transient_failure_async(item_id, object_id, now)
                        .await
                    {
                        self.store_hold_all();
                    }
                    return Ok(());
                }
                GetOutcome::NotAllowed => {
                    let now = self.store_in_now();
                    if let Err(ItemStoreError::Io(_)) = self
                        .items
                        .incoming_store_not_allowed_async(item_id, object_id, now)
                        .await
                    {
                        self.store_hold_all();
                    }
                    return Ok(());
                }
            }
        }
    }

    /// How long until the next store receiver action; `None` means wait for a wake
    /// (no policy, no internet way, a transfer running, or nothing waiting).
    pub(super) fn items_store_in_wait(&self, snapshot: &StoreSnapshot) -> Option<Duration> {
        let now = self.store_in_now();
        let inner = self.store_in.lock().unwrap();
        if inner.busy || inner.active_item.is_some() {
            return None;
        }
        if let Some(until) = inner.local_hold_until
            && until > now
        {
            return Some(Duration::from_millis(until - now).max(Duration::from_millis(1)));
        }
        self.store_in_policy()?;
        if self.store_slot.busy() {
            return None;
        }
        let mut wait: Option<u64> = None;
        for row in &snapshot.rows {
            let Row::Incoming(row) = row else { continue };
            if !row.state.is_incomplete() || self.is_blocked(&row.sender) {
                continue;
            }
            if self.store_in_ahead_metered(row) {
                continue;
            }
            if let Some(group) = row.group_id
                && !self.store_in_group_member(group, row.sender)
            {
                continue;
            }
            let Some(store) = row.store else { continue };
            if !self.store_in_internet_ok(row.sender, row.group_id) {
                continue;
            }
            if inner
                .bad_copies
                .get(&row.sender)
                .is_some_and(|record| record.ban_until > now)
            {
                continue;
            }
            if self.item_store_in_nearby_coming(row, now) {
                continue;
            }
            let due = inner
                .early
                .get(&row.item_id)
                .copied()
                .map_or(store.next_ms, |early| early.min(store.next_ms));
            if due > now {
                let left = due - now;
                wait = Some(wait.map_or(left, |old| old.min(left)));
            } else {
                return None;
            }
        }
        wait.map(Duration::from_millis)
    }

    #[cfg(test)]
    pub(crate) fn item_store_in_advance_test_clock(&self, ms: u64) {
        {
            let mut inner = self.store_in.lock().unwrap();
            inner.shift_ms = inner.shift_ms.saturating_add(ms);
        }
        {
            let mut out = self.store_out.lock().unwrap();
            out.shift_ms = out.shift_ms.saturating_add(ms);
        }
        self.item_wake();
    }

    #[cfg(test)]
    pub(crate) fn item_store_in_panic_next_fetch(&self) {
        self.store_in.lock().unwrap().panic_next_fetch = true;
    }

    #[cfg(test)]
    pub(crate) fn item_store_in_panic_triggered(&self) -> bool {
        self.store_in.lock().unwrap().panic_triggered
    }

    #[cfg(test)]
    pub(crate) fn item_store_in_active(&self) -> Option<Uuid> {
        self.store_in.lock().unwrap().active_item
    }

    #[cfg(test)]
    pub(crate) fn item_store_in_answers(&self) -> Vec<AnswerLog> {
        self.store_in.lock().unwrap().answers.clone()
    }
}
