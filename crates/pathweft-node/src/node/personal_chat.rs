//! The owner's personal conversations: a view over the saved inbox and outbox with their history.
//! This is not an AppOperation: even the app with the matching package name must
//! never get access to the owner's personal texts through the exported provider.
use super::*;
use std::collections::BTreeMap;

const PAGE: usize = 32;
/// The most rows the owner's own search may take in one read (0.3.23): the owner's history per
/// conversation is bounded, so one read can cover a whole personal chat.
pub(crate) const TEXTS_PAGE: usize = 512;
/// The newest incoming IDs given per conversation for the unread count: every received row a
/// single chat can keep — [`crate::history::KEEP`] older rows plus the live inbox's capacity.
pub(crate) const INCOMING_IDS: usize = crate::history::KEEP + crate::inbox::CAPACITY;
/// Far more than the IDs of every message that one conversation can have.
const MAX_DELETION_BYTES: usize = 64 * 1024;

/// A conversation that is being deleted (E-49). It is saved before the first change, so that a
/// crash cannot leave a part of the conversation: the next start deletes the rest. It names the
/// messages, because newer ones may follow when a deletion fails and the node goes on.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Deletion {
    version: u8,
    owner: NodeId,
    contact: NodeId,
    messages: HashSet<Uuid>,
}

struct Item {
    peer: NodeId,
    id: Uuid,
    at: u64,
    sent: Option<DeliveryState>,
    /// D-56, the person's own texts: when and over what it first left, and when it was confirmed.
    left: Option<outbox::Left>,
    confirmed_ms: Option<u64>,
    /// Sent, and its lifetime ended without a receipt (`OwnText::gave_up`).
    gave_up: bool,
}

impl State {
    /// E-49: keep the person's older messages in files of their own. Without this, a chat stops
    /// when the saved inbox or outbox is full.
    pub(super) fn keep_history(&self, control: &Path) -> Result<()> {
        let (received, sent) = (
            Inbox::history_path_for(control)?,
            Outbox::history_path_for(control)?,
        );
        let mut inbox = self.inbox.lock().unwrap();
        inbox.keep_history(received, &self.identity)?;
        drop(inbox);
        self.outbox.lock().unwrap().keep_history(sent)?;
        self.finish_deletion()?;
        self.move_finished_texts()
    }

    fn deletion_path(&self) -> Result<PathBuf> {
        storage::state_path(&self.control_socket, ".chat-deletion.json")
    }

    /// Delete every message that the saved deletion names, if there is one. Returns how many.
    fn finish_deletion(&self) -> Result<usize> {
        let (path, owner) = (self.deletion_path()?, self.identity.id());
        storage::discard_private_temporary(&path, owner, MAX_DELETION_BYTES)?;
        let Some(deletion) = storage::read_private_json::<Deletion>(&path, MAX_DELETION_BYTES)?
        else {
            return Ok(0);
        };
        ensure!(
            deletion.version == storage::version::CHAT_DELETION,
            "chat deletion version mismatch"
        );
        ensure!(deletion.owner == owner, "{}", storage::OLDER_IDENTITY);
        let (contact, messages) = (deletion.contact, &deletion.messages);
        let mut outbox = self.outbox.lock().unwrap();
        let sent = outbox.forget_texts(contact, messages)?;
        drop(outbox);
        let mut inbox = self.inbox.lock().unwrap();
        let received = inbox.forget_texts(contact, messages)?;
        drop(inbox);
        // The chat's extras file (reply links, reactions, pending sends) goes with the chat,
        // inside the saved deletion: a crash before the record is removed finishes it at the
        // next start. This runs synchronously on the caller's thread, like the inbox and
        // outbox saves above (at startup that thread is the `spawn_blocking` one in node
        // startup; from `forget_personal_messages` it is the caller's own thread).
        // `forget_blocking` never follows a symlink and does not fail on a damaged,
        // oversized or wrongly-permissioned extras file, so extras can never stop this
        // deletion — or the node's start, when `finish_deletion` runs from `keep_history`.
        // It does say whether everything is actually gone: if not (a non-empty directory
        // in the file's place, say), the saved record stays so the next start tries again,
        // and this still returns `Ok` with the count — the messages above are gone either
        // way. A later personal deletion replaces that record only after this retry (see
        // `forget_personal_messages`, which finishes an earlier deletion first); that is
        // acceptable, and the leftover is reported without names or ids.
        // The chat's items go inside the saved deletion too (step P4). Blocking,
        // like the saves above.
        self.item_chat_removed(contact)?;
        let extras_gone = self
            .chat_extras
            .forget_blocking(crate::chat_extras::ChatId::personal(contact))?;
        if extras_gone {
            storage::remove_private_state(&path, owner, MAX_DELETION_BYTES)?;
        } else {
            self.emit("chat_extras_left_behind", json!({}));
        }
        Ok(sent + received)
    }

    pub(super) fn move_finished_texts(&self) -> Result<()> {
        let contacts = self.contacts.read().unwrap().clone();
        let now = outbox::now_ms()?;
        let mut outbox = self.outbox.lock().unwrap();
        outbox.move_finished(&self.identity, &contacts, now)
    }

    /// Step R4: the original a reply may name must be a message of this one chat: the owner's
    /// own sent text when `mine`, otherwise a received text from this contact. Anything else
    /// (another chat's message, a gone message, a nil id) is `reply_bad_target`.
    pub(super) fn check_reply_target(&self, contact: NodeId, reply: ReplyTarget) -> Result<()> {
        ensure!(!reply.to.is_nil(), "reply_bad_target");
        let found = if reply.mine {
            let outbox = self.outbox.lock().unwrap();
            outbox
                .personal_index()?
                .any(|row| row.contact == contact && row.id == reply.to)
        } else {
            let inbox = self.inbox.lock().unwrap();
            inbox
                .personal_index()?
                .any(|(peer, id, _)| peer == contact && id == reply.to)
        };
        ensure!(found, "reply_bad_target");
        Ok(())
    }

    /// Build the payload for an owner's personal text request (step R4): a reply candidate
    /// rides on the payload and the gate in `prepare_text`/`prepare_secure` decides whether it
    /// is sealed. An app-channel text never carries one.
    pub(super) fn owner_text_payload(
        &self,
        to: NodeId,
        message: String,
        channel: Option<AppChannel>,
        reply: Option<ReplyTarget>,
    ) -> Result<Payload> {
        let sent_at_ms = outbox::now_ms()?;
        match (channel, reply) {
            (Some(_), Some(_)) => bail!("a reply link is only for a personal text"),
            (None, Some(reply)) => {
                self.check_reply_target(to, reply)?;
                Ok(Payload::Text {
                    text: message,
                    reply: Some(pathweft_core::ReplyRef {
                        to: reply.to,
                        mine: reply.mine,
                    }),
                    sent_at_ms,
                })
            }
            (channel, None) => Ok(Payload::text(message, channel, sent_at_ms)),
        }
    }

    /// Save the sender's own reply link (step R4): this phone always keeps the link, even
    /// when the gate left it out of what was sealed for an older or unknown peer. The save
    /// itself runs on the extras store's blocking thread. A link that was `sealed` is waited
    /// for: without its mark on disk a crash would leave a text that an app gone back to an
    /// older version drops, never sealed again. A failed save costs only the mark.
    pub(super) async fn save_own_reply_link(
        &self,
        contact: NodeId,
        message_id: Uuid,
        reply: pathweft_core::ReplyRef,
        sealed: bool,
    ) {
        let chat = crate::chat_extras::ChatId::personal(contact);
        let _ = self.chat_extras.set_reply(
            chat,
            crate::chat_extras::LinkRow {
                message: crate::chat_extras::TargetId::personal(message_id),
                to: crate::chat_extras::TargetId::personal(reply.to),
                mine: reply.mine,
                own: true,
                sealed,
            },
        );
        let _ = if sealed {
            self.chat_extras.save_and_wait(chat).await
        } else {
            self.chat_extras.save(chat).await
        };
    }

    /// Save a received reply's link, only after the inbox took its text as new (step R4): a
    /// repeat of an old message adds nothing, and a text under the id of one of the sent
    /// messages gets no link. A crash in between loses the quote, never the text.
    pub(super) async fn save_received_reply_link(
        &self,
        contact: NodeId,
        message_id: Uuid,
        reply: pathweft_core::ReplyRef,
    ) {
        if self.own_sent_contains(contact, message_id) {
            return;
        }
        let chat = crate::chat_extras::ChatId::personal(contact);
        let _ = self.chat_extras.set_reply(
            chat,
            crate::chat_extras::LinkRow {
                message: crate::chat_extras::TargetId::personal(message_id),
                to: crate::chat_extras::TargetId::personal(reply.to),
                mine: reply.mine,
                own: false,
                sealed: false,
            },
        );
        let _ = self.chat_extras.save_and_wait(chat).await;
    }

    /// The start of a quoted original as this phone holds it: its own sent texts from the
    /// outbox, the peer's texts from the inbox. `None` when the original is not here any more.
    fn original_text(&self, peer: NodeId, id: Uuid, author_own: bool) -> Option<String> {
        if author_own {
            let key = self.contact(&peer)?;
            self.outbox
                .lock()
                .unwrap()
                .personal_text(&self.identity, key, id)
                .ok()
        } else {
            let row = self
                .inbox
                .lock()
                .unwrap()
                .read(id, Some(peer), &self.identity, Scope::Owner(None))
                .ok()?;
            row.get("text")?.as_str().map(str::to_owned)
        }
    }

    /// Add this message's `reply` and `reactions` to its row (step R4/R5 contract): both are
    /// looked up at read time from this phone's own extras store, so a quote whose original
    /// arrives later fixes itself. Blocked contacts never reach a row (the caller excludes
    /// them), so their extras stay hidden.
    pub(super) fn enrich_personal_row(&self, peer: NodeId, id: Uuid, sent: bool, row: &mut Value) {
        let chat = crate::chat_extras::ChatId::personal(peer);
        let target = crate::chat_extras::TargetId::personal(id);
        // A received text under the id of a sent message is only shown: the quote and the
        // reactions kept under that id belong to the sent one.
        let data = self.chat_extras.data(chat);
        // The owner's change still resting before it is sent: shown at once, as waiting.
        let intent = self.reaction_intent(peer, id);
        // (Looked up only for a message something is kept for: a whole chat can be read at once.)
        let kept = data.links.iter().any(|link| link.message == target)
            || data.reactions.iter().any(|row| row.target == target)
            || data.pending.iter().any(|row| row.target == target)
            || intent.is_some();
        if !kept || (!sent && self.own_sent_contains(peer, id)) {
            return;
        }
        if let Some(link) = data
            .links
            .iter()
            .find(|link| link.message == target && link.own == sent)
            && let crate::chat_extras::TargetId::Personal(to) = link.to
        {
            // The original is the owner's own exactly when the replier and this row agree on
            // whose text the original was (`mine` from the replier's side).
            let author_own = link.mine == sent;
            let text = self.original_text(peer, to, author_own);
            let mut reply = json!({
                "to": to,
                "mine": link.mine,
                "author_own": author_own,
                "state": if text.is_some() { "present" } else { "missing" },
            });
            if let Some(text) = text {
                reply["text"] = json!(truncate_preview(&text));
            }
            row["reply"] = reply;
        }
        let waiting = data.pending.iter().any(|pending| pending.target == target);
        let reactions = self.chat_extras.reactions_for(chat, target);
        if waiting || intent.is_some() || !reactions.is_empty() {
            let saved = data
                .reactions
                .iter()
                .find(|reaction| {
                    reaction.target == target && reaction.reactor == self.identity.id()
                })
                .map_or(0, |reaction| reaction.emoji);
            let own = intent.unwrap_or(saved);
            let peer_emoji = reactions
                .iter()
                .find(|reaction| reaction.reactor == peer)
                .map_or(0, |reaction| reaction.emoji);
            row["reactions"] =
                json!({"own": own, "peer": peer_emoji, "own_waiting": waiting || intent.is_some()});
        }
    }
}

/// The start of the original a quote shows: at most 200 bytes, cut at a character boundary.
fn truncate_preview(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.len() + ch.len_utf8() > 200 {
            break;
        }
        out.push(ch);
    }
    out
}

/// Opens one page of rows. On a big (search) page only, a row deleted or expired between the index and
/// opening it is skipped, so one gone text cannot fail a whole chat; a storage error still fails the page,
/// and on a screen page any failure does. Callers compute `next_start` from the index, so skipping keeps
/// it right.
fn collect_rows<'a>(
    items: &'a [Item],
    open: impl Fn(&'a Item) -> Result<Value>,
    big_page: bool,
) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for item in items {
        match open(item) {
            Ok(row) => rows.push(row),
            Err(error) if big_page && row_is_gone(&error) => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(rows)
}

/// Whether opening a row failed because the row is gone (deleted or expired while the page was read),
/// as opposed to a storage failure, which must still fail the read.
fn row_is_gone(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    text.contains("unknown retained message")
        || text.contains("unknown personal message")
        || text.contains("unknown message")
}

impl Node {
    /// Delete the whole conversation with `contact` from this device. Messages that still wait are
    /// not sent any more. The other person keeps their copy.
    pub fn forget_personal_messages(&self, contact: NodeId) -> Result<Value> {
        let state = &self.state;
        let _one_at_a_time = state.chat_deletion.lock().unwrap();
        // An earlier one that failed goes first, because only one can be saved.
        state.finish_deletion()?;
        let mut messages = HashSet::new();
        {
            let inbox = state.inbox.lock().unwrap();
            let received = inbox.personal_index()?;
            messages.extend(received.filter(|row| row.0 == contact).map(|row| row.1));
        }
        {
            let outbox = state.outbox.lock().unwrap();
            let sent = outbox.personal_index()?;
            messages.extend(sent.filter(|row| row.contact == contact).map(|row| row.id));
        }
        let owner = state.identity.id();
        let deletion = serde_json::to_vec(&Deletion {
            version: storage::version::CHAT_DELETION,
            owner,
            contact,
            messages,
        })?;
        let path = state.deletion_path()?;
        storage::write_private_state(&path, owner, &deletion, MAX_DELETION_BYTES)?;
        Ok(json!({"deleted": state.finish_deletion()?}))
    }

    /// With no contact, open at most the last text per thread and return incoming
    /// IDs for local unread counts. With a contact, open only the requested page.
    pub fn personal_messages(&self, contact: Option<NodeId>, start: usize) -> Result<Value> {
        self.personal_page(contact, start, PAGE, false)
    }

    /// One page of one personal conversation, up to [`TEXTS_PAGE`] rows: the owner's own search
    /// reads a whole chat in one or two calls instead of one call per screen page (0.3.23). Owner
    /// only, like [`Node::personal_messages`]; no app operation reaches it.
    pub fn personal_messages_page(
        &self,
        contact: NodeId,
        start: usize,
        limit: usize,
    ) -> Result<Value> {
        self.personal_page(Some(contact), start, limit.clamp(1, TEXTS_PAGE), true)
    }

    fn personal_page(
        &self,
        contact: Option<NodeId>,
        start: usize,
        limit: usize,
        big_page: bool,
    ) -> Result<Value> {
        let state = &self.state;
        let owner = &state.identity;
        let mut pins = state.contacts.read().unwrap().clone();
        let blocked = state.blocks.lock().unwrap().list();
        pins.retain(|id, _| !blocked.contains(id) && *id != owner.id());
        if let Some(peer) = contact {
            ensure!(pins.contains_key(&peer), "Contact unavailable");
        }
        let include =
            |peer: &NodeId| pins.contains_key(peer) && contact.is_none_or(|id| id == *peer);
        // Never take the inbox and outbox locks together.
        let mut items = Vec::new();
        {
            let inbox = state.inbox.lock().unwrap();
            for (peer, id, at) in inbox.personal_index()? {
                if include(&peer) {
                    items.push(Item {
                        peer,
                        id,
                        at,
                        sent: None,
                        left: None,
                        confirmed_ms: None,
                        gave_up: false,
                    });
                }
            }
        }
        {
            let now = crate::outbox::now_ms()?;
            let outbox = state.outbox.lock().unwrap();
            for sent in outbox.personal_index()? {
                if include(&sent.contact) {
                    items.push(Item {
                        peer: sent.contact,
                        id: sent.id,
                        at: sent.created_at_ms,
                        sent: Some(sent.state),
                        left: sent.left,
                        confirmed_ms: sent.confirmed_ms,
                        gave_up: sent.gave_up(now),
                    });
                }
            }
        }
        // Stable, so equal times keep the merged order (received, then sent as saved); the
        // parts of one text are a millisecond apart as saved, so they never tie.
        items.sort_by_key(|item| item.at);
        let open = |item: &Item| -> Result<Value> {
            let mut row = if let Some(status) = item.sent {
                let (text, sent_at) = state.outbox.lock().unwrap().personal_text_at(
                    owner,
                    pins[&item.peer],
                    item.id,
                )?;
                let mut row = json!({"author":owner.id(), "state":status, "message_id":item.id,
                       "received_at_ms":item.at, "text":text});
                if let Some(sent) = storage::visible_sent_at_ms(sent_at, item.at) {
                    row["sent_at_ms"] = json!(sent);
                }
                if let Some(left) = item.left {
                    row["left"] = json!(left);
                }
                if let Some(at) = item.confirmed_ms {
                    row["confirmed_ms"] = json!(at);
                }
                // D-56: sent, its lifetime ended without a receipt, and nothing sends it again.
                if item.gave_up {
                    row["gave_up"] = json!(true);
                }
                row
            } else {
                let mut received = state.inbox.lock().unwrap().read(
                    item.id,
                    Some(item.peer),
                    owner,
                    Scope::Owner(None),
                )?;
                received["author"] = json!(item.peer);
                received
            };
            row["kind"] = json!("message");
            state.enrich_personal_row(item.peer, item.id, item.sent.is_some(), &mut row);
            Ok(row)
        };
        let result = if contact.is_some() {
            let end = items.len().saturating_sub(start);
            let first = end.saturating_sub(limit);
            let rows = collect_rows(&items[first..end], open, big_page)?;
            let mut page =
                json!({"messages":rows, "next_start":(first > 0).then(|| start + limit)});
            // D-141: the newest page carries the retained incoming IDs of this exact snapshot so
            // seeing the newest message marks only what was already here, never a later arrival.
            if start == 0 && !big_page {
                let incoming: Vec<Uuid> = items
                    .iter()
                    .filter(|item| item.sent.is_none())
                    .map(|item| item.id)
                    .collect();
                let newest = &incoming[incoming.len().saturating_sub(INCOMING_IDS)..];
                page["incoming"] = json!(newest);
            }
            page
        } else {
            let mut threads = BTreeMap::new();
            for item in &items {
                let (last, incoming) = threads.entry(item.peer).or_insert((item, Vec::new()));
                *last = item;
                if item.sent.is_none() {
                    incoming.push(item.id);
                }
            }
            let mut rows = Vec::new();
            for (peer, (last, incoming)) in threads {
                let newest = &incoming[incoming.len().saturating_sub(INCOMING_IDS)..];
                rows.push(json!({"contact":peer, "last":open(last)?, "incoming":newest}));
            }
            json!({"conversations":rows, "contacts":pins.keys().collect::<Vec<_>>()})
        };
        ensure!(
            state.blocks.lock().unwrap().list() == blocked,
            "Contacts changed; refresh the inbox"
        );
        let mut result = result;
        if let Some(peer) = contact
            && let Some(note) = state.format_note(peer)
        {
            result["format"] = json!(note);
        }
        Ok(result)
    }

    /// The page of one chat that holds `message_id` (step R4, for jumping to a quoted
    /// original): like `personal_messages` with this contact, plus `start`, the value to pass
    /// back as that request's `start` for the same page. `mine` names whose text the target
    /// is. A message this phone no longer holds is `message_gone`.
    pub fn personal_message_page(
        &self,
        contact: NodeId,
        message_id: Uuid,
        mine: bool,
    ) -> Result<Value> {
        let state = &self.state;
        let owner = &state.identity;
        let pins = state.contacts.read().unwrap().clone();
        let blocked = state.blocks.lock().unwrap().list();
        ensure!(
            pins.contains_key(&contact) && !blocked.contains(&contact),
            "Contact unavailable"
        );
        let mut items = Vec::new();
        {
            let inbox = state.inbox.lock().unwrap();
            for (peer, id, at) in inbox.personal_index()? {
                if peer == contact {
                    items.push(Item {
                        peer,
                        id,
                        at,
                        sent: None,
                        left: None,
                        confirmed_ms: None,
                        gave_up: false,
                    });
                }
            }
        }
        {
            let now = crate::outbox::now_ms()?;
            let outbox = state.outbox.lock().unwrap();
            for sent in outbox.personal_index()? {
                if sent.contact == contact {
                    items.push(Item {
                        peer: sent.contact,
                        id: sent.id,
                        at: sent.created_at_ms,
                        sent: Some(sent.state),
                        left: sent.left,
                        confirmed_ms: sent.confirmed_ms,
                        gave_up: sent.gave_up(now),
                    });
                }
            }
        }
        items.sort_by_key(|item| item.at);
        let Some(index) = items
            .iter()
            .position(|item| item.id == message_id && item.sent.is_some() == mine)
        else {
            bail!("message_gone");
        };
        let start = items.len() - 1 - index;
        let end = items.len() - start;
        let first = end.saturating_sub(PAGE);
        let key = pins[&contact];
        let mut rows = Vec::new();
        for item in &items[first..end] {
            let mut row = if let Some(status) = item.sent {
                let (text, sent_at) = state
                    .outbox
                    .lock()
                    .unwrap()
                    .personal_text_at(owner, key, item.id)?;
                let mut row = json!({"author":owner.id(), "state":status, "message_id":item.id,
                       "received_at_ms":item.at, "text":text});
                if let Some(sent) = storage::visible_sent_at_ms(sent_at, item.at) {
                    row["sent_at_ms"] = json!(sent);
                }
                if let Some(left) = item.left {
                    row["left"] = json!(left);
                }
                if let Some(at) = item.confirmed_ms {
                    row["confirmed_ms"] = json!(at);
                }
                if item.gave_up {
                    row["gave_up"] = json!(true);
                }
                row
            } else {
                let mut received = state.inbox.lock().unwrap().read(
                    item.id,
                    Some(contact),
                    owner,
                    Scope::Owner(None),
                )?;
                received["author"] = json!(contact);
                received
            };
            row["kind"] = json!("message");
            state.enrich_personal_row(contact, item.id, item.sent.is_some(), &mut row);
            rows.push(row);
        }
        let mut result = json!({
            "contact": contact,
            "messages": rows,
            "next_start": (first > 0).then(|| start + PAGE),
            "start": start,
        });
        if let Some(note) = state.format_note(contact) {
            result["format"] = json!(note);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(at: u64) -> Item {
        Item {
            peer: Identity::generate().unwrap().id(),
            id: Uuid::new_v4(),
            at,
            sent: None,
            left: None,
            confirmed_ms: None,
            gave_up: false,
        }
    }

    #[test]
    fn a_big_page_skips_a_gone_row_but_a_screen_page_and_a_storage_error_fail() {
        let items = [item(1), item(2), item(3)];
        let gone = items[1].id;
        let open = |entry: &Item| -> Result<Value> {
            if entry.id == gone {
                Err(anyhow::anyhow!("unknown retained message"))
            } else {
                Ok(json!({"message_id": entry.id}))
            }
        };
        let rows = collect_rows(&items, open, true).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(collect_rows(&items, open, false).is_err());
        let storage = |entry: &Item| -> Result<Value> {
            if entry.id == gone {
                Err(anyhow::anyhow!(
                    "inbox storage failed; restart before reading retained messages"
                ))
            } else {
                Ok(json!({"message_id": entry.id}))
            }
        };
        assert!(collect_rows(&items, storage, true).is_err());
        assert!(row_is_gone(&anyhow::anyhow!("unknown personal message")));
        assert!(row_is_gone(&anyhow::anyhow!("unknown message")));
        assert!(!row_is_gone(&anyhow::anyhow!(
            "failed to open the sealed text"
        )));
    }
}
