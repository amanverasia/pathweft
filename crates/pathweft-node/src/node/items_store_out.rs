//! Sending side of photos over the internet (E-134): durable stored-copy rows, one
//! HTTPS transfer at a time, offers over the internet chat path, internet answers
//! and the pending-delete pass. Nearby always stays first; the item tick drives
//! everything and no lock is held during a transfer.

use super::*;
use crate::internet::photo_store::{
    DeleteHash, DeleteOutcome, DeleteToken, ObjectId, PhotoStore, PutOutcome,
};
use crate::items::{
    ItemResult, ItemStoreError, OutgoingFailReason, OutgoingRow, OutgoingState, PendingDelete, Row,
    STORE_DELETE_RETRY_MS, STORE_TRANSFER_RETRY_MS, StoreRef, StoreSnapshot,
};
use crate::node::items::item_now_ms;
use crate::node::store_slot::StoreTransferGuard;
use pathweft_core::{ItemKind, StorePlace};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// An own page's first offers carry the author claim with them (the second in case
/// the first was lost), and any offer made because the contact was just heard.
const CLAIM_WITH_OFFERS: u8 = 2;

/// No nearby route must be seen this long before a stored copy is started.
pub(crate) const STORE_NO_NEARBY_MS: u64 = 20_000;
/// Offer repeats after the first offer without an answer.
pub(crate) const OFFER_RETRY_MS: [u64; 3] = [600_000, 3_600_000, 21_600_000];
/// The most fresh copies after `gone` refusals (initial copy plus this many).
pub(crate) const MAX_FRESH_COPIES: u8 = 3;
const STORE_MAX_WAIT_MS: u64 = 21_600_000;
const TICK_IDLE_STORE: Duration = Duration::from_secs(5);
/// After a `NotAllowed` outcome, wait at least this long in memory before trying again
/// (no attempt is counted; a policy change still wakes the tick but does not shorten this).
const NOT_ALLOWED_WAIT: Duration = Duration::from_secs(30);
/// After an index save error, hold all store work (both directions) for this long.
const STORE_LOCAL_ERROR_MS: u64 = 30_000;

/// Memory-only runtime of the stored-copy sender. The rows and pending deletes
/// themselves are the durable truth in the item store.
pub(crate) struct StoreOut {
    /// Recipient (or group member row) with no nearby route, since when.
    no_nearby: HashMap<(NodeId, Option<NodeId>), Instant>,
    /// Authenticated internet message arrived from this contact since the last pass.
    heard_internet: HashSet<NodeId>,
    /// Offers to send at once (an authenticated internet message arrived and the last offer is old).
    offer_soon: HashSet<Uuid>,
    /// Object ids that got `NotAllowed`: do not retry before this instant (memory only).
    not_allowed: HashMap<[u8; 16], Instant>,
    /// Local index-save failure hold (store clock ms, memory only; shared with StoreIn).
    local_hold_until: Option<u64>,
    /// Milliseconds without a nearby route before an upload may start (tests shorten it).
    no_nearby_ms: u64,
    /// The one running upload or delete task (the shared slot allows one transfer).
    active_task: Option<tokio::task::JoinHandle<()>>,
    pub(crate) store: PhotoStore,
    /// Tests only: ItemOffers sent over the internet, with the store place they carried.
    #[cfg(test)]
    pub(crate) sent_offers: Vec<(Uuid, Option<StorePlace>)>,
    /// Tests only: pause the next upload task before it reads pieces or PUTs.
    #[cfg(test)]
    pub(crate) before_put_pause: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    /// Tests only: pause the next delete task before it sends DELETE.
    #[cfg(test)]
    pub(crate) before_delete_pause: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    /// Tests only: added to the item store clock to move store times.
    #[cfg(test)]
    pub(crate) shift_ms: u64,
}

fn store_out_now_ms(runtime: &std::sync::Mutex<StoreOut>) -> u64 {
    let base = item_now_ms();
    #[cfg(test)]
    {
        base.saturating_add(runtime.lock().unwrap().shift_ms)
    }
    #[cfg(not(test))]
    {
        let _ = runtime;
        base
    }
}

impl StoreOut {
    fn now_ms(&self) -> u64 {
        let base = item_now_ms();
        #[cfg(test)]
        {
            base.saturating_add(self.shift_ms)
        }
        #[cfg(not(test))]
        {
            base
        }
    }

    fn hold_local_error(&mut self) {
        self.local_hold_until = Some(self.now_ms().saturating_add(STORE_LOCAL_ERROR_MS));
    }
}

/// Hold all store work of both directions after an index save error.
pub(super) fn hold_store_work(
    out: &Arc<std::sync::Mutex<StoreOut>>,
    inn: &Arc<std::sync::Mutex<items_store_in::StoreIn>>,
) {
    out.lock().unwrap().hold_local_error();
    inn.lock().unwrap().hold_local_error();
}

fn call_io_error<T>(result: &Result<T>) -> bool {
    matches!(result, Err(error) if error.to_string().starts_with("item_storage:"))
}

fn save_io_error<T>(result: &Result<ItemResult<T>, tokio::task::JoinError>) -> bool {
    match result {
        Ok(Ok(_)) => false,
        Ok(Err(ItemStoreError::Io(_))) => true,
        Ok(Err(_)) => false,
        Err(_) => true,
    }
}

impl Default for StoreOut {
    fn default() -> Self {
        Self {
            no_nearby: HashMap::new(),
            heard_internet: HashSet::new(),
            offer_soon: HashSet::new(),
            not_allowed: HashMap::new(),
            local_hold_until: None,
            no_nearby_ms: STORE_NO_NEARBY_MS,
            active_task: None,
            store: PhotoStore::new(),
            #[cfg(test)]
            sent_offers: Vec::new(),
            #[cfg(test)]
            before_put_pause: None,
            #[cfg(test)]
            before_delete_pause: None,
            #[cfg(test)]
            shift_ms: 0,
        }
    }
}

fn random16() -> [u8; 16] {
    loop {
        let bytes = *Uuid::new_v4().as_bytes();
        if bytes != [0; 16] {
            return bytes;
        }
    }
}

fn fresh_store_ref(copies: u8) -> StoreRef {
    StoreRef {
        object_id: random16(),
        delete_token: random16(),
        uploaded: false,
        next_ms: 0,
        attempts: 0,
        copies,
        stopped: false,
    }
}

/// When the last offer of this stored copy went out, derived from its durable
/// repeat schedule (`next_ms` is the next repeat, so subtract the last interval).
fn last_offer_ms(store: &StoreRef) -> Option<u64> {
    let interval = match store.attempts {
        0 => return None,
        1 => OFFER_RETRY_MS[0],
        2 => OFFER_RETRY_MS[1],
        _ => OFFER_RETRY_MS[2],
    };
    Some(store.next_ms.saturating_sub(interval))
}

fn offer_interval_after(attempts: u8) -> u64 {
    match attempts {
        0 => OFFER_RETRY_MS[0],
        1 => OFFER_RETRY_MS[1],
        _ => OFFER_RETRY_MS[2],
    }
}

fn put_retry_wait(attempts: u8, server_wait: Option<Duration>) -> u64 {
    let ladder =
        STORE_TRANSFER_RETRY_MS[usize::from(attempts).min(STORE_TRANSFER_RETRY_MS.len() - 1)];
    let server = server_wait
        .map(|wait| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    ladder.max(server).min(STORE_MAX_WAIT_MS)
}

fn delete_retry_wait(attempts: u8) -> u64 {
    STORE_DELETE_RETRY_MS[usize::from(attempts).min(STORE_DELETE_RETRY_MS.len() - 1)]
}

impl State {
    fn store_out_now(&self) -> u64 {
        store_out_now_ms(&self.store_out)
    }

    pub(super) fn store_hold_all(&self) {
        hold_store_work(&self.store_out, &self.store_in);
    }

    /// The store HTTPS policy token of the current internet worker, or None when
    /// internet chat is off, stopping, roaming-blocked or has no current worker.
    fn store_policy(&self) -> Option<crate::internet::relay_pool::Generation> {
        let endpoint = self.group_endpoint.lock().unwrap().upgrade()?;
        if !endpoint.current() {
            return None;
        }
        Some(endpoint.policy.clone())
    }

    fn store_group_member(&self, group: NodeId, peer: NodeId) -> bool {
        self.groups
            .group_members(group)
            .is_some_and(|members| members.contains(&peer) && members.contains(&self.identity.id()))
    }

    /// Ordinary chat with this pinned contact (or group text to this member) goes
    /// over the internet right now under the existing rules: Internet switch,
    /// roaming/network (current worker and policy), known contact, relays, not blocked.
    fn store_internet_ok(&self, peer: NodeId, group: Option<NodeId>) -> bool {
        if self.is_blocked(&peer) || self.contact(&peer).is_none() {
            return false;
        }
        match group {
            None => self.internet_direct_allowed(peer) && self.internet_text_way(peer),
            Some(group) => {
                self.store_group_member(group, peer)
                    && self.internet_group(group, peer)
                    && self.internet_direct_allowed(peer)
            }
        }
    }

    /// What the app sees as `"store"`: omitted when none, "waiting", "uploading" or "stored".
    pub(super) fn outgoing_store_state(&self, row: &OutgoingRow) -> Option<&'static str> {
        let store = row.store?;
        if store.stopped {
            return None;
        }
        if store.uploaded {
            return Some("stored");
        }
        let uploading = self.store_slot.upload_wire() == Some(row.wire_item_id);
        Some(if uploading { "uploading" } else { "waiting" })
    }

    /// An authenticated internet message from `peer` arrived: an offer older than
    /// 10 minutes may be repeated at once.
    pub(super) fn item_store_note_internet_message(&self, peer: NodeId) {
        self.store_out.lock().unwrap().heard_internet.insert(peer);
        self.item_wake();
    }

    /// Internet refused the stored copy as gone: make a fresh object id and token
    /// under the same row key (max 3 per row), queue the old object for deletion,
    /// or stop using the store and wait for nearby after the limit.
    pub(super) async fn item_store_gone(
        &self,
        logical: Uuid,
        recipient: NodeId,
        _wire: Uuid,
        old: Option<StoreRef>,
    ) {
        let Some(old) = old else { return };
        // Only an uploaded copy that was actually offered at least once can be gone;
        // a late answer for an older copy must not use up a fresh one.
        if !old.uploaded || old.attempts == 0 || old.stopped {
            return;
        }
        let next = if old.copies < MAX_FRESH_COPIES {
            fresh_store_ref(old.copies + 1)
        } else {
            StoreRef {
                stopped: true,
                uploaded: false,
                next_ms: 0,
                attempts: 0,
                ..old
            }
        };
        let result = self
            .items_call(move |store| {
                store.compare_and_set_outgoing_store(
                    logical,
                    recipient,
                    Some(old.object_id),
                    next,
                    false,
                )
            })
            .await;
        if matches!(result, Ok(true)) {
            self.item_wake();
        } else if call_io_error(&result) {
            self.store_hold_all();
        }
    }

    fn store_offer_inner(row: &OutgoingRow, key: [u8; 32], place: StorePlace) -> Inner {
        let (photo, voice, duration_ms, codec, page) = match &row.meta {
            crate::items::StoredMeta::Photo {
                thumbnail_len,
                width,
                height,
                caption,
            } => (
                Some(pathweft_core::PhotoMeta {
                    thumbnail_len: *thumbnail_len,
                    width: *width,
                    height: *height,
                    caption: caption.clone(),
                }),
                None,
                None,
                None,
                None,
            ),
            crate::items::StoredMeta::Voice {
                waveform_len,
                duration_ms,
            } => (
                None,
                Some(pathweft_core::VoiceMeta {
                    waveform_len: *waveform_len,
                }),
                Some(*duration_ms),
                Some(pathweft_core::ItemCodec::AacLcMp4),
                None,
            ),
            crate::items::StoredMeta::Page { .. } => (None, None, None, None, row.meta.page()),
        };
        Inner::ItemOffer {
            item_id: row.wire_item_id,
            item_kind: row.kind,
            group_id: row.group_id,
            total_len: row.total_len,
            piece_size: row.piece_size,
            piece_count: row.piece_count,
            hash: row.hash,
            expiry_ms: row.expiry_ms,
            sent_at_ms: row.created_ms,
            key,
            photo,
            voice,
            duration_ms,
            codec,
            store: Some(place),
            page,
        }
    }

    /// Seal the offer (and, for an own page, the author claim after it) in the same
    /// ratchet session as a text to that contact and
    /// queue it for the same internet relays. No outbox row and no nearby send.
    async fn store_send_offer(
        &self,
        row: &OutgoingRow,
        store_ref: &StoreRef,
        key: [u8; 32],
    ) -> bool {
        let peer = row.recipient;
        let group = row.group_id;
        if !self.store_internet_ok(peer, group) {
            return false;
        }
        let Some(pin) = self.contact(&peer) else {
            return false;
        };
        let Some(sessions) = &self.sessions else {
            return false;
        };
        if !self.internet_direct_allowed(peer) || !self.internet_send_room(peer) {
            return false;
        }
        let place = StorePlace {
            object_id: store_ref.object_id,
            delete_token: store_ref.delete_token,
        };
        let inner = Self::store_offer_inner(row, key, place);
        let Ok(plaintext) = inner.to_bytes() else {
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
        let queued = self.store_internet_ok(peer, group) && self.queue_internet_direct(packet);
        if !queued {
            return false;
        }
        #[cfg(test)]
        {
            self.store_out
                .lock()
                .unwrap()
                .sent_offers
                .push((row.wire_item_id, Some(place)));
        }
        // After the offer, so the claim never takes the offer's place in the queue. Later
        // repeats to a silent contact go without it: they would fill the queue and use up
        // the sends a session allows without an answer.
        let heard = {
            let out = self.store_out.lock().unwrap();
            out.offer_soon.contains(&row.wire_item_id)
        };
        if let crate::items::StoredMeta::Page { page_key, .. } = &row.meta
            && !row.meta.is_visit()
            && (store_ref.attempts < CLAIM_WITH_OFFERS || heard)
        {
            self.send_page_claim_with_offer(peer, *page_key).await;
        }
        queued
    }

    fn spawn_store_upload(
        &self,
        row: &OutgoingRow,
        store_ref: StoreRef,
        policy: crate::internet::relay_pool::Generation,
        guard: StoreTransferGuard,
    ) {
        let photos = self.store_out.lock().unwrap().store;
        let items_body = Arc::clone(&self.items);
        let items_save = Arc::clone(&self.items);
        let items_drop = Arc::clone(&self.items);
        let runtime = Arc::clone(&self.store_out);
        let store_in = Arc::clone(&self.store_in);
        let ahead = row.ahead;
        let state = self.pages_self.get().and_then(std::sync::Weak::upgrade);
        let (wire, piece_count, logical, recipient) = (
            row.wire_item_id,
            row.piece_count,
            row.logical_id,
            row.recipient,
        );
        let object_id = ObjectId::new(store_ref.object_id);
        let expected = store_ref.object_id;
        let task = tokio::spawn(async move {
            // The guard frees the shared slot on finish, panic or a dropped task and wakes the tick.
            let _guard = guard;
            #[cfg(test)]
            {
                let pause = runtime.lock().unwrap().before_put_pause.take();
                if let Some((arrived, release)) = pause {
                    arrived.notify_one();
                    release.notified().await;
                }
            }
            let unmetered = state
                .as_ref()
                .is_some_and(|state| state.page_on_unmetered_wifi());
            if ahead && !unmetered {
                // Loading ahead over the internet needs unmetered Wi-Fi right before the
                // upload; otherwise the ahead item goes at once and the visitor tries again.
                let result = tokio::task::spawn_blocking(move || {
                    items_drop.mark_outgoing(
                        logical,
                        recipient,
                        OutgoingState::Failed(OutgoingFailReason::Refused),
                        None,
                    )
                })
                .await;
                if save_io_error(&result) {
                    hold_store_work(&runtime, &store_in);
                } else if let Some(state) = &state {
                    state.item_wake();
                }
                return;
            }
            let body = tokio::task::spawn_blocking(move || -> crate::items::ItemResult<Vec<u8>> {
                let mut body = Vec::new();
                for index in 0..u32::from(piece_count) {
                    body.extend_from_slice(&items_body.outgoing_piece(wire, index)?);
                }
                Ok(body)
            })
            .await
            .ok()
            .and_then(|result| result.ok());
            let outcome = match body {
                Some(body) => {
                    let token = DeleteToken::new(store_ref.delete_token);
                    let hash = DeleteHash::of_token(&token);
                    Some(photos.put(&policy, object_id, hash, &body).await)
                }
                None => None,
            };
            if matches!(outcome, Some(PutOutcome::NotAllowed)) {
                // No attempt counted; wait in memory before trying again.
                runtime
                    .lock()
                    .unwrap()
                    .not_allowed
                    .insert(expected, Instant::now() + NOT_ALLOWED_WAIT);
                return;
            }
            let mut updated = store_ref;
            let (save, queue_if_stale) = match outcome {
                Some(PutOutcome::Stored) | Some(PutOutcome::Exists) => {
                    updated.uploaded = true;
                    updated.next_ms = 0;
                    updated.attempts = 0;
                    (true, true)
                }
                Some(PutOutcome::SlowDown(wait)) => {
                    let delay = put_retry_wait(updated.attempts, wait);
                    updated.attempts = updated.attempts.saturating_add(1);
                    updated.next_ms = store_out_now_ms(&runtime).saturating_add(delay);
                    (true, false)
                }
                // A failed read of the pieces is retried like a failed PUT.
                None
                | Some(PutOutcome::Offline)
                | Some(PutOutcome::Full)
                | Some(PutOutcome::UploadsOff)
                | Some(PutOutcome::BadServer) => {
                    let delay = put_retry_wait(updated.attempts, None);
                    updated.attempts = updated.attempts.saturating_add(1);
                    updated.next_ms = store_out_now_ms(&runtime).saturating_add(delay);
                    (true, false)
                }
                Some(PutOutcome::NotAllowed) => unreachable!("handled above"),
            };
            if save {
                let result = tokio::task::spawn_blocking(move || {
                    items_save.compare_and_set_outgoing_store(
                        logical,
                        recipient,
                        Some(expected),
                        updated,
                        queue_if_stale,
                    )
                })
                .await;
                if save_io_error(&result) {
                    hold_store_work(&runtime, &store_in);
                }
            }
            runtime.lock().unwrap().not_allowed.remove(&expected);
        });
        self.store_out.lock().unwrap().active_task = Some(task);
    }

    fn spawn_store_delete(
        &self,
        delete: PendingDelete,
        policy: crate::internet::relay_pool::Generation,
        guard: StoreTransferGuard,
    ) {
        let photos = self.store_out.lock().unwrap().store;
        let items_done = Arc::clone(&self.items);
        let items_reschedule = Arc::clone(&self.items);
        let runtime = Arc::clone(&self.store_out);
        let store_in = Arc::clone(&self.store_in);
        let object_id = ObjectId::new(delete.object_id);
        let token = DeleteToken::new(delete.delete_token);
        let task = tokio::spawn(async move {
            let _guard = guard;
            #[cfg(test)]
            {
                let pause = runtime.lock().unwrap().before_delete_pause.take();
                if let Some((arrived, release)) = pause {
                    arrived.notify_one();
                    release.notified().await;
                }
            }
            let outcome = photos.delete(&policy, object_id, &token).await;
            match outcome {
                DeleteOutcome::Gone => {
                    let id = delete.object_id;
                    let result =
                        tokio::task::spawn_blocking(move || items_done.store_delete_done(id)).await;
                    if save_io_error(&result) {
                        hold_store_work(&runtime, &store_in);
                    }
                    runtime
                        .lock()
                        .unwrap()
                        .not_allowed
                        .remove(&delete.object_id);
                }
                DeleteOutcome::NotAllowed => {
                    runtime
                        .lock()
                        .unwrap()
                        .not_allowed
                        .insert(delete.object_id, Instant::now() + NOT_ALLOWED_WAIT);
                }
                // A 403 (short or not) is retried on the normal ladder; the pending
                // delete gives up after 8 days by itself.
                DeleteOutcome::WrongToken | DeleteOutcome::BadServer | DeleteOutcome::Offline => {
                    let delay = delete_retry_wait(delete.attempts);
                    let next_ms = store_out_now_ms(&runtime).saturating_add(delay);
                    let attempts = delete.attempts.saturating_add(1);
                    let id = delete.object_id;
                    let result = tokio::task::spawn_blocking(move || {
                        items_reschedule.reschedule_store_delete(id, next_ms, attempts)
                    })
                    .await;
                    if save_io_error(&result) {
                        hold_store_work(&runtime, &store_in);
                    }
                    runtime
                        .lock()
                        .unwrap()
                        .not_allowed
                        .remove(&delete.object_id);
                }
            }
        });
        self.store_out.lock().unwrap().active_task = Some(task);
    }

    /// Stop the running upload or delete task, if any, and wait until it has
    /// stopped: nothing from this node may reach the store after Node::stop.
    pub(super) async fn item_store_out_stop(&self) {
        let task = self.store_out.lock().unwrap().active_task.take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    fn store_out_candidates<'a>(
        &self,
        snapshot: &'a StoreSnapshot,
    ) -> Vec<(&'a OutgoingRow, bool, bool)> {
        let mut candidates: Vec<(&OutgoingRow, bool, bool)> = Vec::new();
        for row in &snapshot.rows {
            let Row::Outgoing(row) = row else { continue };
            if !row.state.is_waiting()
                || !matches!(row.kind, ItemKind::Photo | ItemKind::Page)
                || self.is_blocked(&row.recipient)
            {
                continue;
            }
            if let Some(group) = row.group_id
                && !self.store_group_member(group, row.recipient)
            {
                continue;
            }
            let nearby = self.item_nearby(row.recipient, row.group_id)
                || self.item_live(row.recipient, row.group_id);
            let internet = self.store_internet_ok(row.recipient, row.group_id);
            candidates.push((row, nearby, internet));
        }
        candidates
    }

    /// One pass of the stored-copy sender: update absence timers, send due
    /// offers over the internet chat path, then start at most one HTTPS transfer.
    pub(super) async fn items_store_out_pass(&self, snapshot: &StoreSnapshot) {
        let now_ms = self.store_out_now();
        if self
            .store_out
            .lock()
            .unwrap()
            .local_hold_until
            .is_some_and(|until| until > now_ms)
        {
            return;
        }
        // A member removed from a group gets no more wants and its stored copy goes.
        let mut removed: Vec<(Uuid, NodeId)> = Vec::new();
        for row in &snapshot.rows {
            let Row::Outgoing(row) = row else { continue };
            if row.state.is_waiting()
                && matches!(row.kind, ItemKind::Photo | ItemKind::Page)
                && let Some(group) = row.group_id
                && !self.store_group_member(group, row.recipient)
            {
                removed.push((row.logical_id, row.recipient));
            }
        }
        for (logical, recipient) in removed {
            let result = self
                .items_call(move |store| {
                    store.mark_outgoing(
                        logical,
                        recipient,
                        OutgoingState::Failed(OutgoingFailReason::Refused),
                        None,
                    )
                })
                .await;
            if call_io_error(&result) {
                self.store_hold_all();
                return;
            }
        }
        let policy = self.store_policy();
        let candidates = self.store_out_candidates(snapshot);

        // Update absence timers and the immediate-repeat mark.
        let mut due_offers: Vec<(&OutgoingRow, StoreRef)> = Vec::new();
        {
            let mut out = self.store_out.lock().unwrap();
            let now_instant = Instant::now();
            out.not_allowed.retain(|_, at| *at > now_instant);
            let mut keys: HashSet<(NodeId, Option<NodeId>)> = HashSet::new();
            let mut seen_peers: HashSet<NodeId> = HashSet::new();
            for (row, nearby, internet) in &candidates {
                let key = (row.recipient, row.group_id);
                keys.insert(key);
                seen_peers.insert(row.recipient);
                if *nearby {
                    out.no_nearby.remove(&key);
                    out.offer_soon.remove(&row.wire_item_id);
                    continue;
                }
                out.no_nearby.entry(key).or_insert_with(Instant::now);
                let Some(store_ref) = row.store else { continue };
                if store_ref.uploaded
                    && !store_ref.stopped
                    && *internet
                    && out.heard_internet.contains(&row.recipient)
                    && last_offer_ms(&store_ref)
                        .is_some_and(|last| now_ms.saturating_sub(last) > OFFER_RETRY_MS[0])
                {
                    out.offer_soon.insert(row.wire_item_id);
                }
            }
            out.no_nearby.retain(|key, _| keys.contains(key));
            out.heard_internet.retain(|peer| !seen_peers.contains(peer));
            out.offer_soon
                .retain(|wire| candidates.iter().any(|(row, ..)| row.wire_item_id == *wire));
            // Offers due now: uploaded, not stopped, not nearby, internet chat available.
            for (row, nearby, internet) in &candidates {
                if *nearby || !*internet {
                    continue;
                }
                let Some(store_ref) = row.store else { continue };
                if !store_ref.uploaded || store_ref.stopped {
                    continue;
                }
                let due = store_ref.next_ms == 0
                    || now_ms >= store_ref.next_ms
                    || out.offer_soon.contains(&row.wire_item_id);
                if due {
                    due_offers.push((row, store_ref));
                }
            }
        }

        for (row, store_ref) in due_offers {
            let Some(key) = self.item_keys.get(&row.wire_item_id) else {
                continue;
            };
            if !self.store_send_offer(row, &store_ref, key).await {
                continue;
            }
            let mut updated = store_ref;
            let interval = offer_interval_after(updated.attempts);
            updated.attempts = updated.attempts.saturating_add(1);
            updated.next_ms = self.store_out_now().saturating_add(interval);
            let (logical, recipient, wire, object_id) = (
                row.logical_id,
                row.recipient,
                row.wire_item_id,
                store_ref.object_id,
            );
            let saved = self
                .items_call(move |store| {
                    store.compare_and_set_outgoing_store(
                        logical,
                        recipient,
                        Some(object_id),
                        updated,
                        false,
                    )
                })
                .await;
            if saved.is_ok() {
                self.store_out.lock().unwrap().offer_soon.remove(&wire);
            } else if call_io_error(&saved) {
                self.store_hold_all();
                return;
            }
        }

        if self.store_slot.busy() || policy.is_none() {
            return;
        }
        if candidates.is_empty() && snapshot.store_deletes.is_empty() {
            return;
        }
        // The snapshot was taken before the passes above and their awaits; an upload
        // or delete may have finished meanwhile. Read the rows again before starting
        // any transfer so a completed upload is not started a second time.
        let fresh = match self.items_snapshot().await {
            Ok(fresh) => fresh,
            Err(_) => return,
        };
        let candidates = self.store_out_candidates(&fresh);

        // Pending deletes that are due go first (they are small and free the store).
        let due_delete = {
            let out = self.store_out.lock().unwrap();
            let now_instant = Instant::now();
            fresh
                .store_deletes
                .iter()
                .filter(|delete| {
                    delete.next_ms <= now_ms
                        && out
                            .not_allowed
                            .get(&delete.object_id)
                            .is_none_or(|at| *at <= now_instant)
                })
                .min_by_key(|delete| delete.next_ms)
                .cloned()
        };
        if let Some(delete) = due_delete {
            let Some(policy) = policy else { return };
            let Some(guard) = self.store_slot.try_take(None) else {
                return;
            };
            self.spawn_store_delete(delete, policy, guard);
            return;
        }

        // Start at most one upload. No new upload while a nearby route is live;
        // a running PUT is left to finish.
        let mut new_copy: Option<(&OutgoingRow, StoreRef)> = None;
        let mut existing: Option<(&OutgoingRow, StoreRef)> = None;
        {
            let out = self.store_out.lock().unwrap();
            let now_instant = Instant::now();
            let threshold = Duration::from_millis(out.no_nearby_ms);
            for (row, nearby, internet) in &candidates {
                if *nearby || !*internet {
                    continue;
                }
                match row.store {
                    None => {
                        // A visit item asked for over the internet starts its stored copy at
                        // once, without the 20 s wait for a nearby route.
                        let skipped = if row.meta.is_visit() {
                            false
                        } else {
                            out.no_nearby
                                .get(&(row.recipient, row.group_id))
                                .is_none_or(|at| at.elapsed() < threshold)
                        };
                        if skipped {
                            continue;
                        }
                        new_copy = Some((row, fresh_store_ref(0)));
                        break;
                    }
                    Some(store_ref) if !store_ref.uploaded && !store_ref.stopped => {
                        let cooling = out
                            .not_allowed
                            .get(&store_ref.object_id)
                            .is_some_and(|at| *at > now_instant);
                        if !cooling && store_ref.next_ms <= now_ms {
                            existing = Some((row, store_ref));
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        let Some(policy) = policy else { return };
        if let Some((row, store_ref)) = new_copy {
            let (logical, recipient, wire) = (row.logical_id, row.recipient, row.wire_item_id);
            let Some(guard) = self.store_slot.try_take(Some(wire)) else {
                return;
            };
            let saved = self
                .items_call(move |store| {
                    store.compare_and_set_outgoing_store(logical, recipient, None, store_ref, false)
                })
                .await;
            if matches!(saved, Ok(true)) {
                self.spawn_store_upload(row, store_ref, policy, guard);
            } else if call_io_error(&saved) {
                self.store_hold_all();
            }
        } else if let Some((row, store_ref)) = existing {
            let wire = row.wire_item_id;
            let Some(guard) = self.store_slot.try_take(Some(wire)) else {
                return;
            };
            self.spawn_store_upload(row, store_ref, policy, guard);
        }
    }

    /// How long until the next stored-copy action, so the item tick sleeps no longer than needed.
    /// `None` whenever there is nothing genuinely due to sleep for: a running transfer, no
    /// internet policy, or a contact with no internet way. Each of those ends in a wake (the
    /// finished transfer, a policy or network change, the contact coming back, an internet
    /// message), so the phone is not woken every few seconds while waiting for days.
    pub(super) fn items_store_out_wait(&self, snapshot: &StoreSnapshot) -> Option<Duration> {
        let now_ms = self.store_out_now();
        if let Some(until) = self
            .store_out
            .lock()
            .unwrap()
            .local_hold_until
            .filter(|until| *until > now_ms)
        {
            return Some(Duration::from_millis(until - now_ms).max(Duration::from_millis(1)));
        }
        if self.store_policy().is_none() || self.store_slot.busy() {
            return None;
        }
        let mut wait: Option<Duration> = None;
        let mut add = |duration: Duration| {
            wait = Some(match wait {
                Some(old) => old.min(duration),
                None => duration,
            });
        };
        let out = self.store_out.lock().unwrap();
        let now_instant = Instant::now();
        let threshold = Duration::from_millis(out.no_nearby_ms);
        let mut any_store = false;
        for row in &snapshot.rows {
            let Row::Outgoing(row) = row else { continue };
            if !row.state.is_waiting()
                || !matches!(row.kind, ItemKind::Photo | ItemKind::Page)
                || self.is_blocked(&row.recipient)
            {
                continue;
            }
            if let Some(group) = row.group_id
                && !self.store_group_member(group, row.recipient)
            {
                continue;
            }
            if row.store.is_some_and(|store| store.stopped) {
                continue;
            }
            // No internet way (or no store route yet): a contact coming back, an internet
            // message or a service/message route change wakes the tick.
            if !self.store_internet_ok(row.recipient, row.group_id) {
                continue;
            }
            any_store = true;
            let nearby = self.item_nearby(row.recipient, row.group_id)
                || self.item_live(row.recipient, row.group_id);
            if nearby {
                continue;
            }
            match row.store {
                None => {
                    if row.meta.is_visit() {
                        add(Duration::ZERO);
                        continue;
                    }
                    let elapsed = out
                        .no_nearby
                        .get(&(row.recipient, row.group_id))
                        .map_or(Duration::ZERO, |at| at.elapsed());
                    let left = threshold.saturating_sub(elapsed);
                    add(left.max(TICK_IDLE_STORE));
                }
                Some(store_ref) if !store_ref.uploaded => {
                    if let Some(until) = out
                        .not_allowed
                        .get(&store_ref.object_id)
                        .filter(|at| **at > now_instant)
                    {
                        add(until.saturating_duration_since(now_instant));
                        continue;
                    }
                    let left = store_ref.next_ms.saturating_sub(now_ms);
                    add(Duration::from_millis(left).max(TICK_IDLE_STORE));
                }
                Some(store_ref) => {
                    let forced = out.offer_soon.contains(&row.wire_item_id);
                    let left = if forced || store_ref.next_ms == 0 {
                        0
                    } else {
                        store_ref.next_ms.saturating_sub(now_ms)
                    };
                    add(Duration::from_millis(left).max(TICK_IDLE_STORE));
                }
            }
        }
        for delete in &snapshot.store_deletes {
            any_store = true;
            if let Some(until) = out
                .not_allowed
                .get(&delete.object_id)
                .filter(|at| **at > now_instant)
            {
                add(until.saturating_duration_since(now_instant));
                continue;
            }
            let left = delete.next_ms.saturating_sub(now_ms);
            add(Duration::from_millis(left).max(TICK_IDLE_STORE));
        }
        if any_store { wait } else { None }
    }

    #[cfg(test)]
    pub(crate) fn item_store_use_lab(&self, port: u16) {
        self.store_out.lock().unwrap().store = PhotoStore::lab(port);
        self.store_in.lock().unwrap().store = PhotoStore::lab(port);
    }

    #[cfg(test)]
    pub(crate) fn item_store_set_no_nearby_ms(&self, ms: u64) {
        self.store_out.lock().unwrap().no_nearby_ms = ms;
    }

    #[cfg(test)]
    pub(crate) fn item_store_test_arm_index_save_failure(&self, times: usize) {
        let dir = storage::state_path(&self.control_socket, ".items").unwrap();
        crate::items::arm_fail_index_save(&dir.join("index.json"), times);
    }

    #[cfg(test)]
    pub(crate) fn item_store_test_disarm_index_save_failure(&self) {
        let dir = storage::state_path(&self.control_socket, ".items").unwrap();
        crate::items::disarm_fail_index_save(&dir.join("index.json"));
    }

    #[cfg(test)]
    pub(crate) fn item_store_test_hold_until(&self) -> Option<u64> {
        let now_out = self.store_out_now();
        let now_in = self.store_in_now();
        let out = self
            .store_out
            .lock()
            .unwrap()
            .local_hold_until
            .filter(|until| *until > now_out);
        let inn = self
            .store_in
            .lock()
            .unwrap()
            .local_hold_until
            .filter(|until| *until > now_in);
        match (out, inn) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn item_store_pause_before_put(
        &self,
    ) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let (arrived, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        self.store_out.lock().unwrap().before_put_pause =
            Some((Arc::clone(&arrived), Arc::clone(&release)));
        (arrived, release)
    }

    #[cfg(test)]
    pub(crate) fn item_store_pause_before_delete(
        &self,
    ) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let (arrived, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        self.store_out.lock().unwrap().before_delete_pause =
            Some((Arc::clone(&arrived), Arc::clone(&release)));
        (arrived, release)
    }
}
