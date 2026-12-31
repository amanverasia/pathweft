//! Queueing a personal text longer than one ordinary message (0.3.23, E-98): the text is split
//! into ordinary messages of at most 512 bytes (see `crate::text_split`) and every part is saved
//! before any of them can leave. Room for all parts is checked first, so a refusal saves none;
//! the parts are then prepared under the contact's one lock and saved in a single outbox save,
//! so a crash halfway through leaves either every part saved (visible in the person's own chat
//! and sent in order) or none. Only the owner's personal texts come here; app texts keep the
//! 512-byte limit and are never split.
use super::*;
use crate::text_split;

impl State {
    /// Split `text` (already known to be over 512 bytes) and queue every part, or none.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn queue_long_text(
        &self,
        to: NodeId,
        text: String,
        ttl_ms: u64,
        hops: u8,
        target: Option<(MailboxRelay, Uuid)>,
        reply: Option<pathweft_core::ReplyRef>,
        sent_at_ms: u64,
    ) -> Result<(Value, Option<Value>)> {
        self.refuse_blocked(&to)?;
        let key = self
            .contact(&to)
            .context("recipient has no pinned contact key")?;
        if let Some((relay, _)) = &target {
            ensure!(
                relay.address.is_some() || self.mailbox_route_key == Some(relay.public_key),
                "pin a mailbox discovery route and its separate identity first"
            );
        }
        let parts = text_split::split_text(&text)?;
        let count = parts.len();
        let destination = Destination::Outbox { ttl_ms, target };
        // Everything foreseeable is checked before the ratchet advances: each part on its own
        // (its mailbox copy must seal and fit), then room for all of them together.
        let moved = self.move_finished_texts();
        let mut total_bytes = 0;
        for (index, part) in parts.iter().enumerate() {
            // A split reply carries its link on the first part only; the size check must
            // price that first part with the link in it.
            let payload = Payload::Text {
                text: part.clone(),
                reply: if index == 0 { reply } else { None },
                sent_at_ms,
            };
            let id = Uuid::new_v4();
            let inner =
                Inner::from_payload(id, &payload).context("payload has no secure message form")?;
            let inner_len = inner.to_bytes()?.len();
            self.precheck_secure(key, id, inner_len, &destination)?;
            total_bytes += self.worst_entry_bytes(key, id, inner_len, &destination)?;
        }
        let now = outbox::now_ms()?;
        {
            let outbox = self.outbox.lock().unwrap();
            outbox
                .check_room_parts(ttl_ms, total_bytes, to, now, count)
                .or_else(|error| moved.and(Err(error)))?;
        }
        // One lock for every part: the guard is held until all parts are saved, as for a single
        // queue (E-26), so no reset or promotion can slip between the parts.
        let (mut prepared, held) = self
            .prepare_parts(to, key, parts, &destination, reply, sent_at_ms)
            .await?;
        for done in &mut prepared {
            done.packet.remaining_hops = hops;
        }
        let deposits = match &destination {
            Destination::Outbox {
                target: Some((relay, label)),
                ..
            } => prepared
                .iter()
                .map(|done| Deposit::new(*relay, *label, key, &done.packet).map(Some))
                .collect::<Result<Vec<_>>>()?,
            _ => vec![None; count],
        };
        #[cfg(test)]
        self.pause_before_outbox_save().await;
        let first_started = prepared.first().and_then(|done| done.started);
        let first_link = prepared.first().map(|done| (done.packet.id, done.linked));
        let items: Vec<(Envelope, Option<Payload>)> = prepared
            .into_iter()
            .map(|done| (done.packet, done.inner))
            .collect();
        let mut summaries = {
            // Blocks before outbox, as in `queue_text_inner` (D-18).
            let blocks = self.blocks.lock().unwrap();
            if blocks.contains(&to) {
                return Err(anyhow::Error::new(ContactBlocked));
            }
            let mut outbox = self.outbox.lock().unwrap();
            // Others may have been saved since the first check.
            outbox.check_room_parts(ttl_ms, 0, to, now, count)?;
            outbox.enqueue_parts(&self.identity, items, ttl_ms, now, deposits)?
        };
        drop(held);
        // The sender's own link is keyed by the first part, which carries it (split reply).
        if let (Some(reply), Some((first_id, linked))) = (reply, first_link) {
            self.save_own_reply_link(to, first_id, reply, linked).await;
        }
        if let (Some(first_flight), Some(first)) = (first_started, summaries.first_mut()) {
            first["first_flight"] = json!(first_flight);
        }
        for summary in &summaries {
            self.emit("queued", summary.clone());
            // testing telemetry (D-118): count every part sent.
            self.check.telemetry.record_dm_sent();
        }
        self.outbox_wake.notify_one();
        let mut returned = summaries.last().cloned().unwrap_or(Value::Null);
        returned["parts"] = json!(count);
        returned["part_ids"] = json!(
            summaries
                .iter()
                .map(|summary| summary["message_id"].clone())
                .collect::<Vec<_>>()
        );
        Ok((returned, None))
    }

    /// Prepare every part in order. Returns the envelopes and the contact lock to hold until
    /// they are saved (`None` on the plain path, which needs no lock).
    async fn prepare_parts(
        &self,
        to: NodeId,
        key: PublicKey,
        parts: Vec<String>,
        destination: &Destination,
        reply: Option<pathweft_core::ReplyRef>,
        sent_at_ms: u64,
    ) -> Result<(Vec<PreparedText>, Option<ContactGuard>)> {
        self.refuse_blocked(&to)?;
        if let Some(sessions) = &self.sessions {
            let guard = sessions.lock(to).await?;
            // A block can finish while this send waits for the contact's lock (D-18).
            self.refuse_blocked(&to)?;
            if sessions.peer_speaks_locked(&guard)? {
                let mut prepared = Vec::with_capacity(parts.len());
                let mut held = Some(guard);
                for (index, part) in parts.into_iter().enumerate() {
                    let guard = held.take().context("a part lost the contact lock")?;
                    // Only the first part carries the reply candidate; the gate in
                    // `prepare_secure` decides under the lock whether it is sealed.
                    let done = self.prepare_secure(
                        sessions,
                        guard,
                        to,
                        key,
                        Payload::Text {
                            text: part,
                            reply: if index == 0 { reply } else { None },
                            sent_at_ms,
                        },
                        destination,
                    )?;
                    let PreparedText {
                        packet,
                        inner,
                        linked,
                        started,
                        unsent,
                        guard,
                    } = done;
                    held = guard;
                    prepared.push(PreparedText {
                        packet,
                        inner,
                        linked,
                        started,
                        unsent,
                        guard: None,
                    });
                }
                return Ok((prepared, held));
            }
        }
        let mut prepared = Vec::with_capacity(parts.len());
        for part in parts {
            prepared.push(PreparedText {
                packet: self.identity.seal(
                    key,
                    Payload::Text {
                        text: part,
                        reply: None,
                        sent_at_ms,
                    },
                )?,
                inner: None,
                linked: false,
                started: None,
                unsent: None,
                guard: None,
            });
        }
        Ok((prepared, None))
    }
}
