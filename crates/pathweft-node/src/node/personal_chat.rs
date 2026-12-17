//! The owner's personal conversations: a view over the saved inbox and outbox with their history.
//! This is not an AppOperation: even the app with the matching package name must
//! never get access to the owner's personal texts through the exported provider.
use super::*;
use std::collections::BTreeMap;

const PAGE: usize = 32;
/// The newest incoming IDs given per conversation for the unread count.
const INCOMING_IDS: usize = 64;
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
        ensure!(deletion.version == 1, "chat deletion version mismatch");
        ensure!(deletion.owner == owner, "{}", storage::OLDER_IDENTITY);
        let (contact, messages) = (deletion.contact, &deletion.messages);
        let mut outbox = self.outbox.lock().unwrap();
        let sent = outbox.forget_texts(contact, messages)?;
        drop(outbox);
        let mut inbox = self.inbox.lock().unwrap();
        let received = inbox.forget_texts(contact, messages)?;
        drop(inbox);
        storage::remove_private_state(&path, owner, MAX_DELETION_BYTES)?;
        Ok(sent + received)
    }

    pub(super) fn move_finished_texts(&self) -> Result<()> {
        let contacts = self.contacts.read().unwrap().clone();
        let now = outbox::now_ms()?;
        let mut outbox = self.outbox.lock().unwrap();
        outbox.move_finished(&self.identity, &contacts, now)
    }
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
            version: 1,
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
        items.sort_by_key(|item| item.at);
        let open = |item: &Item| -> Result<Value> {
            let mut row = if let Some(status) = item.sent {
                let text =
                    state
                        .outbox
                        .lock()
                        .unwrap()
                        .personal_text(owner, pins[&item.peer], item.id)?;
                let mut row = json!({"author":owner.id(), "state":status, "message_id":item.id,
                       "received_at_ms":item.at, "text":text});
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
            Ok(row)
        };
        let result = if contact.is_some() {
            let end = items.len().saturating_sub(start);
            let first = end.saturating_sub(PAGE);
            let rows = items[first..end]
                .iter()
                .map(open)
                .collect::<Result<Vec<_>>>()?;
            json!({"messages":rows, "next_start":(first > 0).then(|| start + PAGE)})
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
        Ok(result)
    }
}
