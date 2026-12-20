//! The endpoint is deliberately separate from received_on and from hop routing.
use super::*;
use crate::internet::retry::Probe;
use std::cell::RefCell;

// Scoped to one destination dispatch, including across task migrations. This
// capability is only consulted by the typed receipt and session-ack senders.
tokio::task_local! { static RETURN: RefCell<Vec<(Envelope,Option<Uuid>)>>; }
pub(super) fn internet_origin() -> bool {
    RETURN.try_with(|_| ()).is_ok()
}

impl Node {
    pub(crate) fn internet_state(&self) -> Arc<State> {
        self.state.clone()
    }
}

impl State {
    pub(crate) fn internet_identity(&self) -> Arc<Identity> {
        self.identity.clone()
    }
    pub(crate) fn internet_notifications(&self) -> tokio::sync::mpsc::Receiver<Uuid> {
        self.outbox.lock().unwrap().subscribe_internet()
    }
    pub(crate) fn internet_rows(&self) -> Vec<outbox::Entry> {
        self.outbox
            .lock()
            .unwrap()
            .internet_rows()
            .cloned()
            .collect()
    }
    pub(crate) fn attach_internet(
        self: &Arc<Self>,
        store: crate::internet::transport_store::TransportStore,
    ) {
        store.attach(self);
        *self.internet_store.lock().unwrap() = Some(store);
    }

    pub(super) async fn internet_revoke(&self, id: NodeId, block: Option<bool>) -> Result<()> {
        let store = self.internet_store.lock().unwrap().clone();
        if let Some(store) = store {
            if block.is_none() && self.blocks.lock().unwrap().is_local_only(id) {
                return Ok(());
            }
            let known = store.contact_change(id, block).await?;
            if block == Some(true) {
                let mut blocks = self.blocks.lock().unwrap();
                if known {
                    blocks.clear_local_only(id)?;
                } else {
                    blocks.mark_local_only(id)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn remove_internet_pin(&self, id: NodeId) {
        let mut temporary = self.internet_only.lock().unwrap();
        if temporary.remove(&id) {
            let key = self.contacts.write().unwrap().remove(&id);
            if let (Some(key), Some(rt)) = (key, &self.discovery)
                && !self.mailbox_route_contacts.read().unwrap().contains(&id)
                && self.mailbox_route_key != Some(key)
            {
                rt.engine.lock().unwrap().remove_contact(key);
            }
        }
    }

    pub(crate) fn internet_blocked(&self, id: NodeId) -> bool {
        self.is_blocked(&id)
    }

    pub(crate) fn permits_internet(&self, key: PublicKey) -> bool {
        let contacts = self.contacts.read().unwrap();
        !self.public_relay
            && !self.is_identity_conflict(key, &contacts)
            && (contacts.contains_key(&key.node_id()) || contacts.len() < MAX_CONTACTS)
    }

    fn is_identity_conflict(&self, key: PublicKey, contacts: &HashMap<NodeId, PublicKey>) -> bool {
        let own = self.identity.public_key();
        key == own
            || contacts.values().chain([&own]).any(|p| {
                *p != key
                    && (p.enc_bytes() == key.enc_bytes() || p.sign_bytes() == key.sign_bytes())
            })
    }

    // Serialized with explicit adds. Only remove pins installed by this service.
    pub(crate) fn replace_internet_pins(&self, keys: Vec<PublicKey>) {
        let mut temporary = self.internet_only.lock().unwrap();
        let ids: HashSet<_> = keys.iter().map(|p| p.node_id()).collect();
        // Route maintenance may repeat. Skip the write lock when nothing changes.
        {
            let contacts = self.contacts.read().unwrap();
            if temporary.iter().all(|id| ids.contains(id))
                && keys
                    .iter()
                    .all(|k| contacts.get(&k.node_id()).is_some_and(|p| p == k))
            {
                return;
            }
        }
        let mut contacts = self.contacts.write().unwrap();
        let mut removed = Vec::new();
        temporary.retain(|id| {
            if ids.contains(id) {
                return true;
            }
            if let Some(key) = contacts.remove(id) {
                removed.push(key);
            }
            false
        });
        let mut added = Vec::new();
        for key in keys {
            let id = key.node_id();
            if !self.public_relay
                && !contacts.contains_key(&id)
                && contacts.len() < MAX_CONTACTS
                && !self.is_identity_conflict(key, &contacts)
            {
                contacts.insert(id, key);
                temporary.insert(id);
                added.push(key);
            }
        }
        drop(contacts);
        if let Some(rt) = &self.discovery {
            for key in removed {
                if !self
                    .mailbox_route_contacts
                    .read()
                    .unwrap()
                    .contains(&key.node_id())
                    && self.mailbox_route_key != Some(key)
                {
                    rt.engine.lock().unwrap().remove_contact(key);
                }
            }
            for &key in &added {
                if !self.is_blocked(&key.node_id()) {
                    rt.engine.lock().unwrap().add_contact(key);
                }
            }
        }
        if !added.is_empty() {
            self.hello_wake.notify_one();
        }
    }

    pub(crate) fn internet_peer(&self, id: NodeId) -> Option<PublicKey> {
        self.contact(&id)
            .filter(|_| !self.is_blocked(&id) && !self.is_scoped_sender(&id))
    }
    pub(crate) fn internet_eligible(&self, packet: &Envelope, now: u64) -> bool {
        // Release the router lock before taking the discovery engine lock.
        let routed = self
            .router
            .lock()
            .unwrap()
            .next_hop(&packet.destination)
            .is_some();
        let route = routed
            || self
                .discovery
                .as_ref()
                .is_some_and(|rt| rt.engine.lock().unwrap().has_route(packet.destination));
        self.outbox.lock().unwrap().internet_rows().any(|e| {
            e.packet.id == packet.id
                && e.internet_due(now, route)
                && (self.discovery.is_none() || e.internet_attempted())
        })
    }
    pub(super) fn internet_receipt_target(&self, source: NodeId, id: Uuid) -> bool {
        self.outbox
            .lock()
            .unwrap()
            .internet_rows()
            .any(|e| e.message_id() == id && e.packet.destination == source)
    }
    pub(super) fn internet_known(&self, source: NodeId, id: Uuid) -> Result<bool> {
        Ok(self
            .inbox
            .lock()
            .unwrap()
            .personal_index()?
            .any(|(peer, msg, _)| peer == source && msg == id))
    }
    pub(super) async fn endpoint_reply(
        &self,
        packet: Envelope,
        receipt_for: Option<Uuid>,
    ) -> Result<bool> {
        if internet_origin() {
            RETURN.with(|v| v.borrow_mut().push((packet, receipt_for)));
            Ok(true)
        } else {
            self.originate(packet, None).await
        }
    }

    pub(crate) async fn internet_probe(
        &self,
        row: &outbox::Entry,
        probe: Probe,
        now: u64,
    ) -> Result<Vec<Envelope>> {
        let peer = row.packet.destination;
        let key = self.internet_peer(peer).context("inactive")?;
        let mut packets = Vec::new();
        // The peer consumes a Secure request only once. Subsequent queries
        // follow the local recovery policy and ask for the stored receipt.
        if probe == Probe::QueryAndRedeliver {
            packets.push(self.identity.seal(
                key,
                Payload::ReceiptRequest {
                    message_id: row.message_id(),
                },
            )?);
        } else if let Some(query) = self
            .build_query(peer, key, row.message_id(), now, None, true)
            .await?
        {
            packets.push(query);
            // Count the send so a minted Secure query goes once and later
            // probes ask for the stored receipt, as on the local path.
            self.outbox
                .lock()
                .unwrap()
                .query_attempt(row.message_id(), now, None)?;
        }
        if probe == Probe::QueryAndRedeliver
            && let Some(retry) = redelivery_packet(&self.identity, key, row.packet.clone(), false)
        {
            packets.push(retry);
        }
        Ok(packets)
    }

    pub(crate) async fn receive_internet(
        &self,
        packet: Envelope,
    ) -> Result<Vec<(Envelope, Option<Uuid>)>> {
        RETURN
            .scope(RefCell::new(Vec::new()), async {
                self.internet_destination(packet).await?;
                Ok(RETURN.with(|v| v.take()))
            })
            .await
    }
    async fn internet_destination(&self, mut packet: Envelope) -> Result<()> {
        if packet.destination != self.identity.id() {
            return Ok(());
        }
        let source = packet.source;
        let Some(key) = self.internet_peer(source) else {
            return Ok(());
        };
        let Ok(mut body) = self.identity.open_authenticated(key, &packet) else {
            return Ok(());
        };
        let mut retry = None;
        if let Payload::Redelivery { packet: original } = body {
            if original.source != source
                || original.destination != packet.destination
                || original.id == packet.id
            {
                return Ok(());
            }
            retry = Some(packet.id);
            packet = original;
            let Ok(inner) = self.identity.open_authenticated(key, &packet) else {
                return Ok(());
            };
            body = inner;
        }
        match body {
            Payload::Text { .. } => self.accept_text(key, &packet, retry).await,
            Payload::Hello { id, hk_public } => {
                self.accept_hello(key, &packet, retry, id, hk_public).await
            }
            Payload::Secure { .. } => {
                self.accept_secure_link(key, &packet, &body, retry, None)
                    .await
            }
            Payload::SessionReset {
                failed_ratchet_pub,
                reason,
                hello_floor,
            } => {
                self.accept_reset(key, &packet, retry, failed_ratchet_pub, reason, hello_floor)
                    .await
            }
            Payload::Receipt { message_id }
                if retry.is_none() && self.internet_receipt_target(source, message_id) =>
            {
                self.accept_receipt(message_id, source, packet.id)
            }
            Payload::ReceiptRequest { message_id } if retry.is_none() => {
                let mut known = self.internet_known(source, message_id)?;
                if !known && let Some(sessions) = &self.sessions {
                    known = sessions.hello_accepted_envelope(source, message_id).await?;
                }
                if known {
                    self.answer_receipt(key, source, message_id, None).await?
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}
