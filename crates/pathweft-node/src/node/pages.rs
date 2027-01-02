//! PAGES owner commands and events (docs/pages-design.md parts B, C and G).
//! Every store call runs on a blocking thread with no async lock held; page keys,
//! claims, titles and HTML never appear in logs, events (except the contract's
//! explicit report text) or error texts.

use super::page_visits::VisitLimits;
use super::*;
use crate::items::{IncomingRow, Row, StoredMeta};
pub(super) use crate::pages::PageOfferCheck;
use crate::pages::{PageStore, PageStoreError, PageView, ReceivedOutcome};
use pathweft_core::page::{PageError, PageHeader};
use pathweft_core::{ItemKind, ItemRefuseReason, ItemWantStatus, PageKey, PageLabel, PageMeta};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `pages_changed` events are joined to at most two a second.
const PAGES_EMIT_MIN_GAP: Duration = Duration::from_millis(500);

/// Bounded memory of gone-notice answers already sent (sender, page key, label, version).
const MAX_GONE_ANSWERS: usize = 256;

#[derive(Default)]
pub(crate) struct PagesRuntime {
    last_emit: Option<Instant>,
    pending_revision: Option<u64>,
    scheduled: bool,
    /// Whether this phone already has a page key (set at start and when one is made).
    pub(super) has_page_key: bool,
    /// Contacts a claim went out to this node start.
    pub(super) claims_sent: std::collections::HashSet<NodeId>,
    /// Contacts with a claim send in flight right now.
    pub(super) claims_in_flight: std::collections::HashSet<NodeId>,
    /// Bumped whenever the list changes, so an in-flight claim with the old list is not
    /// remembered as sent.
    pub(super) shelf_generation: u64,
    /// Gone-notice answers sent: (sender, page key, label, version), oldest first.
    gone_answers: std::collections::VecDeque<(NodeId, PageKey, PageLabel, u64)>,
    /// Claims sealed in this start, whatever became of them.
    #[cfg(test)]
    pub(super) claims_sealed: usize,
    /// Visit limits kept in memory only (an hour at most for author entries).
    pub(super) visit_limits: VisitLimits,
}

impl PagesRuntime {
    pub(super) fn new(has_page_key: bool) -> Self {
        Self {
            has_page_key,
            ..Self::default()
        }
    }

    /// Remember a gone-notice answer; false when this sender, page and version were
    /// already answered. Keeps at most `MAX_GONE_ANSWERS` entries.
    fn remember_gone_answer(
        &mut self,
        sender: NodeId,
        key: PageKey,
        label: PageLabel,
        version: u64,
    ) -> bool {
        let entry = (sender, key, label, version);
        if self.gone_answers.contains(&entry) {
            return false;
        }
        while self.gone_answers.len() >= MAX_GONE_ANSWERS {
            self.gone_answers.pop_front();
        }
        self.gone_answers.push_back(entry);
        true
    }
}

fn page_store_error(error: PageStoreError) -> anyhow::Error {
    anyhow::anyhow!("{error}")
}

fn parse_page_key(text: &str) -> Result<PageKey> {
    PageKey::parse(text).map_err(|_| anyhow::anyhow!("page_bad_request: invalid page key"))
}

fn parse_page_label(text: &str) -> Result<PageLabel> {
    PageLabel::parse(text).map_err(|_| anyhow::anyhow!("page_bad_label: invalid page label"))
}

fn decode_page_base64(text: &str) -> Result<Vec<u8>> {
    let max_encoded = pathweft_core::page::MAX_PAGE_HTML_BYTES.div_ceil(3) * 4;
    if text.len() > max_encoded {
        return Err(anyhow::anyhow!("page_too_large: the page is too large"));
    }
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, text)
        .map_err(|_| anyhow::anyhow!("page_bad_request: invalid page request"))?;
    if base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes) != text {
        return Err(anyhow::anyhow!("page_bad_request: invalid page request"));
    }
    if bytes.is_empty() {
        return Err(anyhow::anyhow!("page_bad_request: invalid page request"));
    }
    if bytes.len() > pathweft_core::page::MAX_PAGE_HTML_BYTES {
        return Err(anyhow::anyhow!("page_too_large: the page is too large"));
    }
    Ok(bytes)
}

fn page_fresh_id() -> Uuid {
    Uuid::from_slice(&pathweft_core::random_secret()[..16]).expect("sixteen bytes")
}

fn page_fresh_key() -> [u8; 32] {
    *pathweft_core::random_secret()
}

impl State {
    /// Capacity and block check for an incoming page offer, before any row, key,
    /// file or stored-copy fetch is made (docs/pages-design.md B).
    pub(super) async fn page_offer_check(
        &self,
        meta: &PageMeta,
        total_len: u32,
        sender: NodeId,
    ) -> Result<PageOfferCheck> {
        let meta = meta.clone();
        let now = self.page_now_ms();
        self.pages_call(move |store| Ok(store.offer_check(&meta, total_len, sender, now)))
            .await
    }

    /// Send the page-key claim to one pinned, unblocked contact, at most once per
    /// contact per list version: nearby, else (`allow_internet`) over the internet path
    /// chat messages use now. A contact is marked only after the send went out, and only
    /// if the list did not change while it was in flight.
    pub(super) async fn send_page_claim_to(&self, contact: NodeId, allow_internet: bool) {
        let Some(pin) = self.contact(&contact) else {
            return;
        };
        if self.is_blocked(&contact) {
            return;
        }
        for attempt in 0..3 {
            let generation = {
                let mut rt = self.pages_rt.lock().unwrap();
                if !rt.has_page_key
                    || rt.claims_sent.contains(&contact)
                    || rt.claims_in_flight.contains(&contact)
                {
                    return;
                }
                rt.claims_in_flight.insert(contact);
                rt.shelf_generation
            };
            let sent = self
                .send_page_claim_inner(contact, pin, None, allow_internet)
                .await;
            let retry = {
                let mut rt = self.pages_rt.lock().unwrap();
                rt.claims_in_flight.remove(&contact);
                if sent.is_some() {
                    if rt.shelf_generation == generation {
                        rt.claims_sent.insert(contact);
                        false
                    } else {
                        attempt < 2
                    }
                } else {
                    false
                }
            };
            if !retry {
                return;
            }
        }
    }

    /// The list changed: a change clears `claims_sent`, so each nearby contact gets the
    /// claim at once and everyone else once more after their next sealed message.
    pub(super) fn page_list_changed(self: &Arc<Self>) {
        let has_key = {
            let mut rt = self.pages_rt.lock().unwrap();
            rt.claims_sent.clear();
            rt.shelf_generation = rt.shelf_generation.wrapping_add(1);
            rt.has_page_key
        };
        if has_key {
            self.send_page_claims_all();
        }
    }

    /// An offer of a page with `page_key` just went to `contact` over the internet: when
    /// the page is our own, send the claim the same way, so the page shows its author.
    /// Sent even when one went out before, because that one may have been lost; the
    /// receiver keeps the first and ignores repeats.
    pub(super) async fn send_page_claim_with_offer(&self, contact: NodeId, page_key: PageKey) {
        let Some(pin) = self.contact(&contact) else {
            return;
        };
        if self
            .send_page_claim_inner(contact, pin, Some(page_key), true)
            .await
            == Some(())
        {
            self.pages_rt.lock().unwrap().claims_sent.insert(contact);
        }
    }

    /// `only`: send nothing unless our page key is this one. Returns the shelf version sent.
    async fn send_page_claim_inner(
        &self,
        contact: NodeId,
        pin: PublicKey,
        only: Option<PageKey>,
        allow_internet: bool,
    ) -> Option<()> {
        if self.is_blocked(&contact) || self.contact(&contact) != Some(pin) {
            return None;
        }
        let Some(sessions) = &self.sessions else {
            return None;
        };
        // No way out: spend no ratchet step and no save on it.
        if !self.item_nearby(contact, None)
            && !(allow_internet && self.internet_direct_room(contact))
        {
            return None;
        }
        let owner = self.identity.id();
        let now = self.page_now_ms();
        let store = Arc::clone(&self.pages);
        let Ok(Some((claim, shelf))) =
            tokio::task::spawn_blocking(move || store.own_claim_and_shelf(owner, now)).await
        else {
            return None;
        };
        if only.is_some_and(|key| key != claim.page_key) {
            return None;
        }
        let inner = Inner::PageClaim {
            page_key: claim.page_key,
            identity: claim.identity,
            signature: claim.signature,
            shelf,
        };
        let Ok(plaintext) = inner.to_bytes() else {
            return None;
        };
        let sealed = {
            let Ok(guard) = sessions.lock(contact).await else {
                return None;
            };
            if self.is_blocked(&contact) {
                return None;
            }
            let Ok(now_ms) = self.session_now_ms() else {
                return None;
            };
            if self
                .ensure_session_locked(sessions, &guard, contact, pin, now_ms)
                .is_err()
            {
                return None;
            }
            let Ok(sealed) = sessions.encrypt_locked(&guard, &plaintext) else {
                return None;
            };
            sealed
        };
        self.note_active_send(contact, &sealed);
        let Ok(packet) = self
            .identity
            .seal(pin, Payload::secure(&sealed.header, &sealed.ciphertext))
        else {
            return None;
        };
        self.counters.secure_sent.fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        {
            self.pages_rt.lock().unwrap().claims_sealed += 1;
        }
        if self
            .item_transmit(&packet, contact, None, false)
            .await
            .is_ok()
        {
            return Some(());
        }
        // The same sealed packet, so a failed nearby try costs no second ratchet step.
        (allow_internet && self.queue_internet_direct(packet)).then_some(())
    }

    /// Spawn one claim send per pinned, unblocked contact (after a newly created key).
    /// Nearby only: over the internet the claim goes with a page or after a contact's
    /// next message, so a new key never fills the small internet queue with one send
    /// per contact.
    pub(super) fn send_page_claims_all(self: &Arc<Self>) {
        if !self.pages_rt.lock().unwrap().has_page_key {
            return;
        }
        for contact in self.contact_ids() {
            if self.is_blocked(&contact) {
                continue;
            }
            let this = Arc::clone(self);
            tokio::spawn(async move {
                this.send_page_claim_to(contact, false).await;
            });
        }
    }

    /// Record a claim and its `shelf` list received over the authenticated session from
    /// `source`; only a pinned, unblocked contact whose NodeId equals the claimed identity
    /// is accepted.
    pub(super) async fn page_claim_received(
        &self,
        key: PublicKey,
        source: NodeId,
        claim: pathweft_core::PageClaim,
        shelf: pathweft_core::PageShelf,
    ) {
        if self.is_blocked(&source)
            || self.contact(&source) != Some(key)
            || claim.identity != source
        {
            return;
        }
        self.visit_note_answer(source);
        let now = self.page_now_ms();
        let store = Arc::clone(&self.pages);
        let outcome = tokio::task::spawn_blocking(move || {
            store.record_claim_with_shelf(&claim, &shelf, source, now)
        })
        .await;
        if let Ok(Ok(outcome)) = outcome {
            let mut revision = None;
            if let crate::pages::ClaimOutcome::First { revision: r }
            | crate::pages::ClaimOutcome::Conflict { revision: r } = outcome.claim
            {
                revision = Some(r);
            }
            if let Some(r) = outcome.revision {
                revision = Some(revision.map_or(r, |old: u64| old.max(r)));
            }
            if let Some(revision) = revision {
                self.pages_changed(revision);
            }
            // After a list arrived, the next missing page is loaded ahead.
            self.page_ahead_spawn_contact(source);
        }
    }

    /// An offer for a page whose stored notice is gone and at least as new:
    /// refuse as gone, and send the stored header-only notice back in the same
    /// chat only when ours is newer or the offer is live. An equal gone offer
    /// gets the refusal alone, so two phones with the same notice never answer
    /// each other endlessly.
    pub(super) async fn page_gone_offer(
        &self,
        meta: &PageMeta,
        source: NodeId,
        group: Option<NodeId>,
        item_id: Uuid,
        allow_internet: bool,
    ) -> bool {
        let key = meta.page_key;
        let label = meta.label.clone();
        let existing = match self
            .pages_call({
                let label = label.clone();
                move |store| Ok(store.existing(&key, &label))
            })
            .await
        {
            Ok(existing) => existing,
            Err(_) => return false,
        };
        let Some(existing) = existing else {
            return false;
        };
        if !existing.gone || meta.version > existing.version {
            return false;
        }
        self.items_rt.lock().unwrap().answer_routed(
            item_id,
            source,
            group,
            ItemWantStatus::Refused,
            Some(ItemRefuseReason::Gone),
            allow_internet,
        );
        // The stored notice goes only to the phone that asked, never into a group,
        // and at most once per sender, page and version.
        if group.is_none() && (existing.version > meta.version || !meta.gone) {
            let remember = {
                let mut rt = self.pages_rt.lock().unwrap();
                rt.remember_gone_answer(source, key, label, existing.version)
            };
            if remember {
                let now = self.page_now_ms();
                let _ = self
                    .send_page_to_chat(
                        item_chat::ChatRef::Contact(source),
                        &existing.header,
                        &[],
                        now,
                    )
                    .await;
            }
        }
        self.item_wake();
        true
    }

    /// Save one outgoing page item (header || HTML) for one chat, with fresh wire ids
    /// and keys per recipient. Shared by publish/pass-on and (3b-2) gone notices.
    pub(super) async fn send_page_to_chat(
        &self,
        chat: item_chat::ChatRef,
        header: &PageHeader,
        html: &[u8],
        now: u64,
    ) -> Result<(Uuid, u64)> {
        let (recipients, group_id) = match chat {
            item_chat::ChatRef::Contact(peer) => (vec![peer], None),
            item_chat::ChatRef::Group(group) => {
                let members = self.item_group_members(group)?;
                if members.is_empty() {
                    return Err(anyhow::anyhow!(
                        "page_bad_chat: the group has no other members"
                    ));
                }
                (members, Some(group))
            }
        };
        let expiry = now
            + if group_id.is_some() {
                30 * 24 * 60 * 60 * 1000
            } else {
                7 * 24 * 60 * 60 * 1000
            };
        let logical_id = page_fresh_id();
        let mut item = Vec::with_capacity(header.bytes().len() + html.len());
        item.extend_from_slice(header.bytes());
        item.extend_from_slice(html);
        let meta = StoredMeta::Page {
            header_len: header.bytes().len() as u32,
            page_key: header.page_key,
            label: header.label.clone(),
            version: header.page_version,
            gone: header.gone,
            visit: false,
        };
        let mut outgoing = Vec::new();
        let mut wires = Vec::new();
        for recipient in &recipients {
            let wire = page_fresh_id();
            wires.push(wire);
            let key = page_fresh_key();
            self.item_keys.put(wire, key);
            outgoing.push(crate::items::OutgoingRecipient {
                recipient: *recipient,
                wire_item_id: wire,
                key,
            });
        }
        let add = crate::items::AddOutgoing {
            logical_id,
            kind: ItemKind::Page,
            meta,
            group_id,
            recipients: outgoing,
            item,
            created_ms: now,
            expiry_ms: expiry,
            ahead: false,
        };
        self.item_keys.save().await?;
        let revision = match self.items_call(move |store| store.add_outgoing(add)).await {
            Ok(revision) => revision,
            Err(error) => {
                for wire in &wires {
                    self.item_keys.remove(wire);
                }
                self.item_keys.save_soon();
                return Err(error);
            }
        };
        self.item_wake();
        Ok((logical_id, revision))
    }

    /// Distinct chats that already have an own page row for this (page key, label).
    /// Chats whose contact or group is gone are kept so the answer can name them in `failed`.
    async fn page_own_chats(
        &self,
        key: PageKey,
        label: &PageLabel,
    ) -> Result<Vec<item_chat::ChatRef>> {
        let snapshot = self.items_snapshot().await?;
        let mut chats = Vec::new();
        let mut seen: std::collections::HashSet<(bool, NodeId)> = std::collections::HashSet::new();
        for row in snapshot.rows {
            let Row::Outgoing(row) = row else {
                continue;
            };
            let StoredMeta::Page {
                page_key,
                label: row_label,
                visit,
                ..
            } = &row.meta
            else {
                continue;
            };
            if *visit || *page_key != key || row_label != label {
                continue;
            }
            let chat = match row.group_id {
                Some(group) => item_chat::ChatRef::Group(group),
                None => item_chat::ChatRef::Contact(row.recipient),
            };
            let marker = match chat {
                item_chat::ChatRef::Contact(id) => (false, id),
                item_chat::ChatRef::Group(id) => (true, id),
            };
            if seen.insert(marker) {
                chats.push(chat);
            }
        }
        Ok(chats)
    }

    /// Chats with an own page row for this page that have no delivered notice of
    /// `version` yet (any logical notice whose recipient rows all reached `sent`).
    async fn page_take_down_chats(
        &self,
        key: PageKey,
        label: &PageLabel,
        version: u64,
    ) -> Result<Vec<item_chat::ChatRef>> {
        let snapshot = self.items_snapshot().await?;
        let mut chats = Vec::new();
        let mut seen: std::collections::HashSet<(bool, NodeId)> = std::collections::HashSet::new();
        let mut notices: std::collections::HashMap<
            (bool, NodeId, Uuid),
            Vec<crate::items::OutgoingState>,
        > = std::collections::HashMap::new();
        for row in snapshot.rows {
            let Row::Outgoing(row) = row else {
                continue;
            };
            let StoredMeta::Page {
                page_key,
                label: row_label,
                version: row_version,
                gone,
                visit,
                ..
            } = &row.meta
            else {
                continue;
            };
            if *visit || *page_key != key || row_label != label {
                continue;
            }
            let market = match row.group_id {
                Some(group) => (true, group),
                None => (false, row.recipient),
            };
            if seen.insert(market) {
                chats.push(match row.group_id {
                    Some(group) => item_chat::ChatRef::Group(group),
                    None => item_chat::ChatRef::Contact(row.recipient),
                });
            }
            if *gone && *row_version == version {
                notices
                    .entry((market.0, market.1, row.logical_id))
                    .or_default()
                    .push(row.state);
            }
        }
        let mut delivered: std::collections::HashSet<(bool, NodeId)> =
            std::collections::HashSet::new();
        for ((group, id, _), states) in notices {
            if !states.is_empty()
                && states
                    .iter()
                    .all(|state| *state == crate::items::OutgoingState::Sent)
            {
                delivered.insert((group, id));
            }
        }
        chats.retain(|chat| {
            let marker = match chat {
                item_chat::ChatRef::Contact(id) => (false, *id),
                item_chat::ChatRef::Group(id) => (true, *id),
            };
            !delivered.contains(&marker)
        });
        Ok(chats)
    }

    fn page_sent_entry(chat: item_chat::ChatRef, logical_id: Uuid, revision: u64) -> Value {
        let mut entry = json!({"id": logical_id, "revision": revision});
        match chat {
            item_chat::ChatRef::Contact(contact) => entry["contact"] = json!(contact),
            item_chat::ChatRef::Group(group) => entry["group"] = json!(group),
        }
        entry
    }

    fn page_failed_entry(chat: item_chat::ChatRef, error: &anyhow::Error) -> Value {
        let mut entry = json!({"error": format!("{error:#}")});
        match chat {
            item_chat::ChatRef::Contact(contact) => entry["contact"] = json!(contact),
            item_chat::ChatRef::Group(group) => entry["group"] = json!(group),
        }
        entry
    }

    /// Send the page to each chat; one chat's error (queue full, contact gone) never
    /// stops the others: `sent` names who got it and `failed` who did not.
    async fn send_page_chats(
        &self,
        chats: Vec<item_chat::ChatRef>,
        header: &PageHeader,
        html: &[u8],
    ) -> (Vec<Value>, Vec<Value>) {
        let mut sent = Vec::new();
        let mut failed = Vec::new();
        for chat in chats {
            if let Err(error) = self.page_validate_chat(Some(chat)) {
                failed.push(Self::page_failed_entry(chat, &error));
                continue;
            }
            let now = self.page_now_ms();
            match self.send_page_to_chat(chat, header, html, now).await {
                Ok((logical_id, item_revision)) => {
                    sent.push(Self::page_sent_entry(chat, logical_id, item_revision));
                }
                Err(error) => failed.push(Self::page_failed_entry(chat, &error)),
            }
        }
        (sent, failed)
    }

    /// Save the page to one chat or to every chat that already has an own page row,
    /// each with a new item id and fresh piece keys per recipient.
    async fn send_page_update(
        self: &Arc<Self>,
        chat: Option<item_chat::ChatRef>,
        header: &PageHeader,
        html: &[u8],
    ) -> Result<(Vec<Value>, Vec<Value>)> {
        let chats = match chat {
            Some(chat) => vec![chat],
            None => self.page_own_chats(header.page_key, &header.label).await?,
        };
        Ok(self.send_page_chats(chats, header, html).await)
    }

    /// Run one page store call on a blocking thread; never on an async worker and
    /// never with a lock held by the caller across it.
    pub(super) async fn pages_call<T: Send + 'static>(
        &self,
        call: impl FnOnce(Arc<PageStore>) -> Result<T, PageStoreError> + Send + 'static,
    ) -> Result<T> {
        let store = Arc::clone(&self.pages);
        tokio::task::spawn_blocking(move || call(store))
            .await
            .map_err(|_| anyhow::anyhow!("node is stopped"))?
            .map_err(page_store_error)
    }

    /// Join `pages_changed` notifications to at most two a second and always
    /// deliver the newest revision.
    pub(super) fn pages_changed(&self, revision: u64) {
        let should_spawn = {
            let mut rt = self.pages_rt.lock().unwrap();
            rt.pending_revision = Some(
                rt.pending_revision
                    .map_or(revision, |old| old.max(revision)),
            );
            if rt.scheduled {
                false
            } else {
                rt.scheduled = true;
                true
            }
        };
        if should_spawn {
            let this = self.pages_self.get().and_then(std::sync::Weak::upgrade);
            if let (Some(this), Ok(handle)) = (this, tokio::runtime::Handle::try_current()) {
                handle.spawn(async move {
                    this.pages_emit_loop().await;
                });
            } else {
                self.pages_rt.lock().unwrap().scheduled = false;
            }
        }
    }

    async fn pages_emit_loop(self: &Arc<Self>) {
        loop {
            let (due, revision, wait) = {
                let mut rt = self.pages_rt.lock().unwrap();
                let Some(revision) = rt.pending_revision else {
                    rt.scheduled = false;
                    return;
                };
                match rt.last_emit {
                    Some(at) if at.elapsed() < PAGES_EMIT_MIN_GAP => {
                        (false, revision, PAGES_EMIT_MIN_GAP - at.elapsed())
                    }
                    _ => {
                        rt.pending_revision = None;
                        rt.last_emit = Some(Instant::now());
                        (true, revision, Duration::ZERO)
                    }
                }
            };
            if due {
                self.emit("pages_changed", json!({"revision": revision}));
                continue;
            }
            tokio::time::sleep(wait).await;
        }
    }

    fn page_chat_fields(
        contact: Option<NodeId>,
        group: Option<NodeId>,
    ) -> Result<Option<item_chat::ChatRef>> {
        match (contact, group) {
            (Some(_), Some(_)) => Err(anyhow::anyhow!("page_bad_chat: name exactly one chat")),
            (Some(contact), None) => Ok(Some(item_chat::ChatRef::Contact(contact))),
            (None, Some(group)) => Ok(Some(item_chat::ChatRef::Group(group))),
            (None, None) => Ok(None),
        }
    }

    pub(super) fn page_validate_chat(&self, chat: Option<item_chat::ChatRef>) -> Result<()> {
        match chat {
            None => Ok(()),
            Some(item_chat::ChatRef::Contact(contact)) => match self.contact(&contact) {
                Some(_) if !self.is_blocked(&contact) => Ok(()),
                _ => Err(anyhow::anyhow!(
                    "page_bad_chat: not a pinned, unblocked contact"
                )),
            },
            Some(item_chat::ChatRef::Group(group)) => match self.item_group_members(group) {
                Ok(_) => Ok(()),
                Err(_) => Err(anyhow::anyhow!(
                    "page_bad_chat: this group is not known here"
                )),
            },
        }
    }

    fn page_view_json(&self, view: &PageView, blocked: bool) -> Value {
        let header = &view.header;
        let mut out = json!({
            "page_key": header.page_key.to_string(),
            "label": header.label.as_str(),
            "title": header.title,
            "name": header.name,
            "version": header.page_version,
            "publish_ms": header.publish_ms,
            "end_ms": header.end_ms,
            "gone": header.gone,
            "own": view.own,
            "size": view.size(),
            "claim": view.claim.as_str(),
            "blocked": blocked,
            "conflict": view.conflict,
        });
        if let Some(contact) = view.claim.contact() {
            out["claim_contact"] = json!(contact);
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn page_publish(
        self: &Arc<Self>,
        label: String,
        title: String,
        name: String,
        end_ms: u64,
        html_b64: String,
        contact: Option<NodeId>,
        group: Option<NodeId>,
        share: Option<bool>,
    ) -> Result<Value> {
        let chat = Self::page_chat_fields(contact, group)?;
        self.page_validate_chat(chat)?;
        let html = decode_page_base64(&html_b64)?;
        let now = self.page_now_ms();
        let label_text = label.clone();
        let html_for_store = html.clone();
        let outcome = self
            .pages_call(move |store| {
                store.publish_with_share(
                    &label_text,
                    &title,
                    &name,
                    end_ms,
                    &html_for_store,
                    now,
                    share,
                )
            })
            .await?;
        let header = outcome.header;
        let revision = outcome.revision;
        let shared = outcome.shared;
        let list_changed = outcome.list_changed;
        self.purge_page_items_here(
            header.page_key,
            Some(header.label.clone()),
            Some(header.page_version),
        )
        .await;
        self.cancel_older_page_items_here(
            header.page_key,
            header.label.clone(),
            header.page_version,
        )
        .await;
        let key_created = {
            let mut rt = self.pages_rt.lock().unwrap();
            let created = !rt.has_page_key;
            rt.has_page_key = true;
            created
        };
        self.pages_changed(revision);
        if key_created || list_changed {
            self.page_list_changed();
        }
        let (sent, failed) = self.send_page_update(chat, &header, &html).await?;
        Ok(json!({
            "page_key": header.page_key.to_string(),
            "label": header.label.as_str(),
            "version": header.page_version,
            "publish_ms": header.publish_ms,
            "size": header.content_len,
            "html_sha256": hex::encode(header.content_sha256),
            "header": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, header.bytes()),
            "shared": shared,
            "sent": sent,
            "failed": failed,
            "page_revision": revision,
        }))
    }

    pub(super) async fn page_share(self: &Arc<Self>, label: String, on: bool) -> Result<Value> {
        let now = self.page_now_ms();
        let label_for_share = label.clone();
        let share_label = pathweft_core::PageLabel::parse(&label)
            .map_err(|_| anyhow::anyhow!("page_bad_label: invalid page label"))?;
        let outcome = self
            .pages_call(move |store| store.set_shared(&label_for_share, on, now))
            .await?;
        if !on
            && outcome.list_changed
            && let Some(key) = outcome.page_key
        {
            let cancel_label = share_label.clone();
            let _ = self
                .items_call(move |store| store.cancel_visit_page(key, cancel_label))
                .await;
            self.item_wake();
        }
        if outcome.list_changed {
            self.pages_changed(outcome.revision);
            self.page_list_changed();
        }
        Ok(json!({
            "shared": outcome.shared,
            "page_revision": outcome.revision,
        }))
    }

    pub(super) async fn page_shelf(&self, contact: NodeId) -> Result<Value> {
        self.page_validate_chat(Some(item_chat::ChatRef::Contact(contact)))?;
        let now = self.page_now_ms();
        let outcome = self
            .pages_call(move |store| Ok(store.shelf(contact, now)))
            .await?;
        let pages: Vec<Value> = outcome
            .pages
            .iter()
            .map(|page| {
                let header = &page.header;
                json!({
                    "label": header.label.as_str(),
                    "title": header.title,
                    "version": header.page_version,
                    "publish_ms": header.publish_ms,
                    "end_ms": header.end_ms,
                    "gone": header.gone,
                    "have": page.have,
                })
            })
            .collect();
        let mut out = json!({
            "contact": contact,
            "pages": pages,
            "page_revision": outcome.revision,
        });
        if let Some(page_key) = outcome.page_key {
            out["page_key"] = json!(page_key.to_string());
        }
        if let Some(heard_ms) = outcome.heard_ms {
            out["heard_ms"] = json!(heard_ms);
        }
        if let Some(ask) = outcome.ask {
            let ask_label = ask.label.clone();
            let mut entry = json!({
                "asked_ms": ask.asked_ms,
                "sent": ask.sent,
            });
            if let Some(label) = ask.label {
                entry["label"] = json!(label.as_str());
            }
            if let Some(problem) = ask.problem {
                entry["problem"] = json!(problem);
            }
            if let Some(label) = ask_label
                && let Ok(snapshot) = self.items_snapshot().await
            {
                let want_key = outcome.page_key;
                for row in &snapshot.rows {
                    let crate::items::Row::Incoming(row) = row else {
                        continue;
                    };
                    if row.sender != contact || !row.meta.is_visit() {
                        continue;
                    }
                    let Some(meta) = row.meta.page() else {
                        continue;
                    };
                    if meta.label != label || want_key.is_some_and(|key| meta.page_key != key) {
                        continue;
                    }
                    if row.state.is_incomplete() {
                        let received: u32 = row
                            .received
                            .iter()
                            .map(|range| range.end.saturating_sub(range.start))
                            .sum();
                        // Unknown until at least one piece arrived: leave percent absent
                        // rather than report a false 0.
                        if received > 0 && row.piece_count > 0 {
                            let percent = (received * 100 / u32::from(row.piece_count)).min(100);
                            entry["percent"] = json!(percent);
                        }
                    }
                    break;
                }
            }
            out["ask"] = entry;
        }
        Ok(out)
    }

    pub(super) async fn page_take_down(self: &Arc<Self>, label: String) -> Result<Value> {
        let now = self.page_now_ms();
        let outcome = self
            .pages_call(move |store| store.take_down(&label, now))
            .await?;
        let header = outcome.header;
        let revision = outcome.revision;
        let list_changed = outcome.list_changed;
        self.purge_page_items_here(
            header.page_key,
            Some(header.label.clone()),
            Some(header.page_version),
        )
        .await;
        self.cancel_older_page_items_here(
            header.page_key,
            header.label.clone(),
            header.page_version,
        )
        .await;
        if !outcome.already_gone {
            self.pages_changed(revision);
        }
        if list_changed {
            self.page_list_changed();
        }
        let chats = self
            .page_take_down_chats(header.page_key, &header.label, header.page_version)
            .await?;
        let (sent, failed) = self.send_page_chats(chats, &header, &[]).await;
        Ok(json!({
            "page_key": header.page_key.to_string(),
            "label": header.label.as_str(),
            "version": header.page_version,
            "publish_ms": header.publish_ms,
            "size": 0,
            "html_sha256": "0".repeat(64),
            "header": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, header.bytes()),
            "sent": sent,
            "failed": failed,
            "page_revision": revision,
        }))
    }

    pub(super) async fn page_send(
        self: &Arc<Self>,
        page_key: String,
        label: String,
        contact: Option<NodeId>,
        group: Option<NodeId>,
    ) -> Result<Value> {
        let chat = Self::page_chat_fields(contact, group)?
            .ok_or_else(|| anyhow::anyhow!("page_bad_chat: name exactly one chat"))?;
        self.page_validate_chat(Some(chat))?;
        let key = parse_page_key(&page_key)?;
        let label = parse_page_label(&label)?;
        let label_for_read = label.clone();
        let (header, html) = self
            .pages_call(move |store| store.read_for_send(&key, &label_for_read))
            .await?;
        // Passing a visited page on removes the visit mark.
        if let Some(revision) = self
            .pages_call(move |store| store.clear_visit(&key, &label))
            .await?
        {
            self.pages_changed(revision);
        }
        let now = self.page_now_ms();
        let (logical_id, revision) = self.send_page_to_chat(chat, &header, &html, now).await?;
        Ok(json!({"id": logical_id, "revision": revision}))
    }

    pub(super) async fn page_read(&self, page_key: &str, label: &str) -> Result<Value> {
        let key = parse_page_key(page_key)?;
        let label = parse_page_label(label)?;
        let key_text = key.to_string();
        let label_text = label.as_str().to_owned();
        let label_for_call = label.clone();
        let read = self
            .pages_call(move |store| store.read_opened(&key, &label_for_call))
            .await?;
        let base = json!({
            "page_key": key_text,
            "label": label_text,
            "present": read.page.is_some(),
            "blocked": read.blocked,
        });
        let Some(view) = read.page else {
            let mut out = base;
            out["page_revision"] = json!(read.revision);
            return Ok(out);
        };
        let header = &view.header;
        let claim_contact = view.claim.contact();
        let mut out = json!({
            "page_key": header.page_key.to_string(),
            "label": header.label.as_str(),
            "present": true,
            "blocked": read.blocked,
            "own": view.own,
            "gone": header.gone,
            "version": header.page_version,
            "publish_ms": header.publish_ms,
            "end_ms": header.end_ms,
            "title": header.title,
            "name": header.name,
            "size": view.size(),
            "html_sha256": hex::encode(header.content_sha256),
            "claim": view.claim.as_str(),
            "conflict": view.conflict,
            "header": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, header.bytes()),
            "page_revision": read.revision,
        });
        if let Some(contact) = claim_contact {
            out["claim_contact"] = json!(contact);
        }
        if let Some(html) = read.html {
            out["html"] = json!(base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                html
            ));
        }
        Ok(out)
    }

    pub(super) async fn page_list(&self, start: usize, limit: Option<usize>) -> Result<Value> {
        let limit = limit.unwrap_or(50).clamp(1, 100);
        let outcome = self
            .pages_call(move |store| Ok(store.list(start, limit)))
            .await?;
        let pages: Vec<Value> = outcome
            .pages
            .iter()
            .map(|view| {
                let mut out = self.page_view_json(view, false);
                // `page_list` carries the claim contact only when claimed, and `shared`
                // only on own rows.
                if let Some(contact) = view.claim.contact() {
                    out["claim_contact"] = json!(contact);
                }
                if view.own {
                    out["shared"] = json!(view.shared);
                }
                out
            })
            .collect();
        Ok(json!({
            "pages": pages,
            "total": outcome.total,
            "revision": outcome.revision,
        }))
    }

    pub(super) async fn page_delete(
        self: &Arc<Self>,
        page_key: &str,
        label: &str,
    ) -> Result<Value> {
        let key = parse_page_key(page_key)?;
        let label = parse_page_label(label)?;
        let label_for_call = label.clone();
        let now = self.page_now_ms();
        let outcome = self
            .pages_call(move |store| store.delete_at(&key, &label_for_call, now))
            .await?;
        let revision = outcome.revision;
        let list_changed = outcome.list_changed;
        self.purge_page_items_here(key, Some(label), None).await;
        self.pages_changed(revision);
        if list_changed {
            self.page_list_changed();
        }
        Ok(json!({
            "deleted": outcome.deleted,
            "freed": outcome.freed,
            "page_revision": revision,
        }))
    }

    pub(super) async fn page_block(self: &Arc<Self>, page_key: &str) -> Result<Value> {
        let key = parse_page_key(page_key)?;
        let (outcome, changed) = self
            .pages_call(move |store| {
                let before = store.revision();
                let outcome = store.block(key)?;
                let changed = outcome.revision != before;
                Ok((outcome, changed))
            })
            .await?;
        self.purge_page_items_here(key, None, None).await;
        if changed {
            self.pages_changed(outcome.revision);
        }
        Ok(json!({
            "blocked": outcome.blocked,
            "page_revision": outcome.revision,
        }))
    }

    pub(super) async fn page_unblock(self: &Arc<Self>, page_key: &str) -> Result<Value> {
        let key = parse_page_key(page_key)?;
        let outcome = self.pages_call(move |store| store.unblock(key)).await?;
        self.pages_changed(outcome.revision);
        Ok(json!({
            "blocked": outcome.blocked,
            "page_revision": outcome.revision,
        }))
    }

    pub(super) fn page_blocks(&self) -> Result<Value> {
        let keys = self.pages.blocks();
        let blocks: Vec<String> = keys.iter().map(|key| key.to_string()).collect();
        Ok(json!({"blocks": blocks, "total": blocks.len()}))
    }

    pub(super) fn page_space(&self) -> Value {
        let space = self.pages.space();
        json!({
            "used": space.used,
            "limit": space.limit,
            "count": space.count,
            "count_limit": space.count_limit,
            "html_limit": space.html_limit,
            "blocks": space.blocks,
            "blocks_limit": space.blocks_limit,
        })
    }

    pub(super) fn page_revision(&self) -> Value {
        json!({"revision": self.pages.revision()})
    }

    pub(super) async fn page_report_text(&self, page_key: &str, label: &str) -> Result<Value> {
        let key = parse_page_key(page_key)?;
        let label = parse_page_label(label)?;
        let label_for_call = label.clone();
        let read = self
            .pages_call(move |store| store.read(&key, &label_for_call))
            .await?;
        let Some(view) = read.page else {
            return Err(anyhow::anyhow!("page_not_found: no such page"));
        };
        let header = &view.header;
        let label_text = if header.label.is_empty() {
            "(home)"
        } else {
            header.label.as_str()
        };
        let sha_text = if header.gone {
            "none (taken down)".to_owned()
        } else {
            hex::encode(header.content_sha256)
        };
        let text = format!(
            "Title: {}\nClaimed name: {}\nPage key: {}\nLabel: {}\nVersion: {}\nPublished: {} ms\nHTML SHA-256: {}\nClaim: {}",
            header.title,
            if header.name.is_empty() {
                "(none)"
            } else {
                header.name.as_str()
            },
            header.page_key,
            label_text,
            header.page_version,
            header.publish_ms,
            sha_text,
            view.claim.as_str(),
        );
        Ok(json!({
            "text": text,
            "page_key": header.page_key.to_string(),
            "label": header.label.as_str(),
            "version": header.page_version,
        }))
    }
    /// A complete incoming page: verify the signed header against the offer's
    /// PageMeta and whole-item hash, then store it under (page key, label).
    pub(super) async fn item_complete_page(self: &Arc<Self>, row: &IncomingRow) {
        let item_id = row.item_id;
        match self
            .items
            .complete_incoming_async(item_id, items::item_now_ms())
            .await
        {
            Ok(_) => {}
            Err(crate::items::ItemStoreError::HashMismatch) => {
                if row.meta.is_visit()
                    && let Some(meta) = row.meta.page()
                {
                    self.page_visit_problem(row.sender, &meta.label, "damaged")
                        .await;
                }
                self.items_rt.lock().unwrap().answer_routed(
                    item_id,
                    row.sender,
                    row.group_id,
                    ItemWantStatus::Refused,
                    Some(ItemRefuseReason::Bad),
                    row.store.is_some(),
                );
                self.item_wake();
                return;
            }
            Err(_) => return,
        }
        self.item_page_after_bytes(row, row.store.is_some()).await;
    }

    pub(super) async fn item_page_after_bytes(self: &Arc<Self>, row: &IncomingRow, internet: bool) {
        let Some(meta) = row.meta.page() else {
            self.item_page_fail(
                row,
                crate::items::IncomingFailReason::Broken,
                Some(ItemRefuseReason::Bad),
                internet,
            )
            .await;
            return;
        };
        let item_id = row.item_id;
        let bytes = match self
            .items_call(move |store| store.read_incoming_data(item_id))
            .await
        {
            Ok(bytes) => bytes,
            Err(_) => {
                self.item_page_fail(
                    row,
                    crate::items::IncomingFailReason::Broken,
                    Some(ItemRefuseReason::Bad),
                    internet,
                )
                .await;
                return;
            }
        };
        if bytes.len() != row.total_len as usize || meta.header_len as usize > bytes.len() {
            self.item_page_fail(
                row,
                crate::items::IncomingFailReason::Broken,
                Some(ItemRefuseReason::Bad),
                internet,
            )
            .await;
            return;
        }
        let (header_bytes, html) = bytes.split_at(meta.header_len as usize);
        let verified = PageHeader::decode_verified(header_bytes).and_then(|header| {
            if !meta.matches_header(&header) {
                return Err(PageError::BadHeader);
            }
            meta.check_against_header(&header, row.total_len, &row.hash)?;
            if header.gone && !html.is_empty() {
                return Err(PageError::BadHeader);
            }
            Ok(header)
        });
        let Ok(header) = verified else {
            self.item_page_fail(
                row,
                crate::items::IncomingFailReason::Broken,
                Some(ItemRefuseReason::Bad),
                internet,
            )
            .await;
            return;
        };
        if meta.visit && !self.page_visit_offer_fits(row.sender, &meta).await {
            // The ask ended while the bytes were on their way: leave no row, key or file.
            self.item_store_in_cancel_item(item_id);
            let _ = self
                .items_call(move |store| store.delete_item(item_id))
                .await;
            if self.item_keys.remove(&item_id) {
                self.item_keys.save_soon();
            }
            self.item_wake();
            return;
        }
        let now = self.page_now_ms();
        let store_header = header.clone();
        let store_html = html.to_vec();
        let hash = row.hash;
        let sender = row.sender;
        let visit = meta.visit;
        let store = Arc::clone(&self.pages);
        let outcome = tokio::task::spawn_blocking(move || {
            if visit {
                store.store_received_visit(&store_header, &store_html, &hash, now, sender)
            } else {
                store.store_received_from(&store_header, &store_html, &hash, now, sender)
            }
        })
        .await;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(_) => {
                self.item_page_fail(
                    row,
                    crate::items::IncomingFailReason::Broken,
                    Some(ItemRefuseReason::Bad),
                    internet,
                )
                .await;
                return;
            }
        };
        let row_label = meta.label.clone();
        match outcome {
            Ok(ReceivedOutcome::Stored { header, revision }) => {
                self.pages_changed(revision);
                if visit {
                    self.page_visit_finished(row, &row_label).await;
                }
                if header.gone {
                    self.purge_page_items_here(header.page_key, Some(header.label.clone()), None)
                        .await;
                } else {
                    self.purge_page_items_here(
                        header.page_key,
                        Some(header.label.clone()),
                        Some(header.page_version),
                    )
                    .await;
                    self.cancel_older_page_items_here(
                        header.page_key,
                        header.label.clone(),
                        header.page_version,
                    )
                    .await;
                }
                self.item_page_done(row, internet).await;
                if visit {
                    self.page_visit_row_gone(row.item_id).await;
                    self.page_ahead_spawn_contact(row.sender);
                }
            }
            Ok(ReceivedOutcome::Conflict { revision, .. }) => {
                self.pages_changed(revision);
                if visit {
                    self.page_visit_finished(row, &row_label).await;
                }
                self.item_page_done(row, internet).await;
                if visit {
                    self.page_visit_row_gone(row.item_id).await;
                    self.page_ahead_spawn_contact(row.sender);
                }
            }
            Ok(ReceivedOutcome::Identical { .. }) | Ok(ReceivedOutcome::Older { .. }) => {
                if visit {
                    self.page_visit_finished(row, &row_label).await;
                }
                self.item_page_done(row, internet).await;
                if visit {
                    self.page_visit_row_gone(row.item_id).await;
                    self.page_ahead_spawn_contact(row.sender);
                }
            }
            Err(PageStoreError::FromFuture) => {
                if visit {
                    self.page_visit_problem(row.sender, &row_label, "future")
                        .await;
                }
                self.item_page_fail(
                    row,
                    crate::items::IncomingFailReason::PageFuture,
                    Some(ItemRefuseReason::Bad),
                    internet,
                )
                .await;
            }
            Err(PageStoreError::SpaceFull) => {
                if visit {
                    self.page_visit_problem(row.sender, &row_label, "space_full")
                        .await;
                }
                self.item_page_fail(
                    row,
                    crate::items::IncomingFailReason::SpaceFull,
                    Some(ItemRefuseReason::Full),
                    internet,
                )
                .await;
            }
            Err(PageStoreError::Blocked) => {
                let now = self.page_now_ms();
                let _ = self
                    .items_call(move |store| {
                        store.fail_page_incoming(
                            item_id,
                            crate::items::IncomingFailReason::Broken,
                            now,
                        )
                    })
                    .await;
            }
            Err(_) => {
                if visit {
                    self.page_visit_problem(row.sender, &row_label, "damaged")
                        .await;
                }
                self.item_page_fail(
                    row,
                    crate::items::IncomingFailReason::Broken,
                    Some(ItemRefuseReason::Bad),
                    internet,
                )
                .await;
            }
        }
    }

    async fn purge_page_items_here(
        &self,
        key: PageKey,
        label: Option<PageLabel>,
        before_version: Option<u64>,
    ) {
        let now = self.page_now_ms();
        let _ = self
            .items_call(move |store| store.purge_page_items(key, label, before_version, now))
            .await;
    }

    async fn cancel_older_page_items_here(&self, key: PageKey, label: PageLabel, version: u64) {
        let now = self.page_now_ms();
        let _ = self
            .items_call(move |store| store.cancel_older_page_items(key, label, version, now))
            .await;
    }

    async fn item_page_done(&self, row: &IncomingRow, internet: bool) {
        let visit = row.meta.is_visit();
        let mut details = match row.group_id {
            Some(group) => item_chat::ChatRef::Group(group),
            None => item_chat::ChatRef::Contact(row.sender),
        }
        .json_fields();
        details["id"] = json!(row.item_id);
        details["kind"] = json!("page");
        details["author"] = json!(row.sender);
        self.items_rt.lock().unwrap().answer_routed(
            row.item_id,
            row.sender,
            row.group_id,
            ItemWantStatus::Done,
            None,
            internet,
        );
        if !visit {
            self.emit("item_received", details);
        }
        self.item_wake();
    }

    pub(super) async fn item_page_fail(
        &self,
        row: &IncomingRow,
        reason: crate::items::IncomingFailReason,
        refuse: Option<ItemRefuseReason>,
        internet: bool,
    ) {
        if row.meta.is_visit()
            && let Some(meta) = row.meta.page()
        {
            let problem = match reason {
                crate::items::IncomingFailReason::SpaceFull => "space_full",
                crate::items::IncomingFailReason::PageFuture => "future",
                _ => "damaged",
            };
            self.page_visit_problem(row.sender, &meta.label, problem)
                .await;
        }
        let item_id = row.item_id;
        let now = self.page_now_ms();
        let _ = self
            .items_call(move |store| store.fail_page_incoming(item_id, reason, now))
            .await;
        if let Some(refuse_reason) = refuse {
            self.items_rt.lock().unwrap().answer_routed(
                item_id,
                row.sender,
                row.group_id,
                ItemWantStatus::Refused,
                Some(refuse_reason),
                internet,
            );
        }
        self.item_wake();
    }
}

/// Small helper namespace so page handlers can name the item chat type without
/// duplicating it (re-exported from the item module for the item path).
pub(super) mod item_chat {
    pub(super) type ChatRef = crate::node::items::ChatRef;
}
