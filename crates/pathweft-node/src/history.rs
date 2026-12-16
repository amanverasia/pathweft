//! Older personal messages (E-49). The saved inbox and outbox hold 64 entries each, and the owner's
//! own messages in them are the chat history. When those pile up, the oldest move here, so that
//! there is always room for new messages, group copies and new sessions. The inbox and the outbox
//! own one `History` each and change it under their own lock. One private file holds one contact.

use crate::storage;
use anyhow::{Context, Result, ensure};
use pathweft_core::NodeId;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::PathBuf,
};
use uuid::Uuid;

/// The newest rows kept per contact, the number of messages a group keeps.
pub(crate) const KEEP: usize = 256;
pub(crate) const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const VERSION: u8 = 1;

pub(crate) trait Row: Clone + Serialize + DeserializeOwned {
    fn id(&self) -> Uuid;
    /// What a loaded file must satisfy, before any text is opened.
    fn validate(&self, owner: NodeId, contact: NodeId) -> Result<()>;
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document<R> {
    version: u8,
    owner: NodeId,
    contact: NodeId,
    messages: Vec<R>,
}

pub(crate) struct History<R> {
    directory: PathBuf,
    owner: NodeId,
    contacts: BTreeMap<NodeId, Vec<R>>,
}

impl<R: Row> History<R> {
    pub fn open(directory: PathBuf, owner: NodeId) -> Result<Self> {
        storage::private_directory(&directory)?;
        let mut history = Self {
            directory,
            owner,
            contacts: BTreeMap::new(),
        };
        for entry in fs::read_dir(&history.directory)? {
            let name = entry?.file_name();
            let Some((contact, rest)) = name.to_str().and_then(|name| name.split_once(".json"))
            else {
                continue;
            };
            let Ok(contact) = contact.parse() else {
                continue;
            };
            let path = history.path(contact);
            // A crash can leave an unfinished copy beside the file, also before its first save.
            storage::discard_private_temporary(&path, owner, MAX_FILE_BYTES)?;
            if !rest.is_empty() {
                continue;
            }
            let document: Document<R> =
                storage::read_private_json(&path, MAX_FILE_BYTES)?.context("read saved history")?;
            ensure!(document.version == VERSION, "history version mismatch");
            ensure!(document.owner == owner, "{}", storage::OLDER_IDENTITY);
            ensure!(
                document.contact == contact && contact != owner && document.messages.len() <= KEEP,
                "invalid saved history"
            );
            for (index, row) in document.messages.iter().enumerate() {
                row.validate(owner, contact)?;
                ensure!(
                    !row.id().is_nil()
                        && !document.messages[..index]
                            .iter()
                            .any(|m| m.id() == row.id()),
                    "duplicate message id in saved history"
                );
            }
            history.contacts.insert(contact, document.messages);
        }
        Ok(history)
    }

    fn path(&self, contact: NodeId) -> PathBuf {
        self.directory.join(format!("{contact}.json"))
    }

    /// Every contact with older messages, and those messages, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = (NodeId, &[R])> {
        self.contacts
            .iter()
            .map(|(contact, rows)| (*contact, rows.as_slice()))
    }

    pub fn rows(&self, contact: NodeId) -> &[R] {
        self.contacts.get(&contact).map_or(&[], Vec::as_slice)
    }

    pub fn find(&self, contact: NodeId, id: Uuid) -> Option<&R> {
        self.rows(contact).iter().find(|row| row.id() == id)
    }

    /// Save the rows that are about to leave a store, oldest first for each contact. The oldest rows
    /// here may no longer fit: `dropping` is told about them while they are still saved. Returns the
    /// rows that are saved here now and can leave their store, also after an error.
    pub fn add(
        &mut self,
        rows: BTreeMap<NodeId, Vec<R>>,
        mut dropping: impl FnMut(NodeId, Vec<R>) -> Result<()>,
    ) -> (HashSet<(NodeId, Uuid)>, Result<()>) {
        let mut moved = HashSet::new();
        for (contact, rows) in rows {
            let ids: Vec<_> = rows.iter().map(|row| (contact, row.id())).collect();
            let added = self.with(contact, rows).and_then(|(rows, dropped)| {
                if !dropped.is_empty() {
                    dropping(contact, dropped)?;
                }
                self.save(contact, rows)
            });
            if added.is_err() {
                return (moved, added);
            }
            moved.extend(ids);
        }
        (moved, Ok(()))
    }

    /// The rows of `contact` together with these newer ones, and the oldest that no longer fit. A
    /// row that is already here is replaced.
    fn with(&self, contact: NodeId, rows: Vec<R>) -> Result<(Vec<R>, Vec<R>)> {
        let mut next = self.rows(contact).to_vec();
        next.retain(|old| !rows.iter().any(|new| new.id() == old.id()));
        next.extend(rows);
        let extra = next.len().saturating_sub(KEEP);
        let mut dropped: Vec<_> = next.drain(..extra).collect();
        // Rows of the largest size do not fit 256 times.
        while self.bytes(contact, &next)?.len() > MAX_FILE_BYTES {
            dropped.extend(next.drain(..next.len().div_ceil(8)));
        }
        Ok((next, dropped))
    }

    /// Change the rows of one contact. They change here only after the file did, so a failed change
    /// can simply be tried again.
    pub fn change<T>(
        &mut self,
        contact: NodeId,
        change: impl FnOnce(&mut Vec<R>) -> Result<T>,
    ) -> Result<T> {
        let mut next = self.rows(contact).to_vec();
        let result = change(&mut next)?;
        self.save(contact, next)?;
        Ok(result)
    }

    /// Remove every row that `gone` names. Returns how many there were.
    pub fn remove(&mut self, gone: impl Fn(NodeId, Uuid) -> bool) -> Result<usize> {
        let contacts: Vec<_> = self.contacts.keys().copied().collect();
        let mut removed = 0;
        for contact in contacts {
            let named = |row: &R| gone(contact, row.id());
            let count = self.rows(contact).iter().filter(|row| named(row)).count();
            if count > 0 {
                self.change(contact, |rows| {
                    rows.retain(|row| !named(row));
                    Ok(())
                })?;
                removed += count;
            }
        }
        Ok(removed)
    }

    fn bytes(&self, contact: NodeId, rows: &[R]) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&Document {
            version: VERSION,
            owner: self.owner,
            contact,
            messages: rows.to_vec(),
        })?)
    }

    fn save(&mut self, contact: NodeId, rows: Vec<R>) -> Result<()> {
        let path = self.path(contact);
        if rows.is_empty() {
            storage::remove_private_state(&path, self.owner, MAX_FILE_BYTES)?;
            self.contacts.remove(&contact);
            return Ok(());
        }
        let bytes = self.bytes(contact, &rows)?;
        storage::write_private_state(&path, self.owner, &bytes, MAX_FILE_BYTES)?;
        self.contacts.insert(contact, rows);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::Identity;

    #[derive(Clone, Serialize, Deserialize)]
    struct Large(Uuid, String);

    impl Row for Large {
        fn id(&self) -> Uuid {
            self.0
        }
        fn validate(&self, _: NodeId, _: NodeId) -> Result<()> {
            ensure!(self.1.len() > 1, "a broken row");
            Ok(())
        }
    }

    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn folder() -> Folder {
        Folder(std::env::temp_dir().join(format!("pw-history-{}", Uuid::new_v4())))
    }

    #[test]
    fn rows_of_any_size_fit_because_the_oldest_give_way() {
        let (owner, contact) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let (folder, contact) = (folder(), contact.id());
        let mut history = History::open(folder.0.clone(), owner.id()).unwrap();
        // Far larger than a message can be.
        let large = |_| Large(Uuid::new_v4(), "x".repeat(20_000));
        let mut newest = Vec::new();
        for _ in 0..10 {
            newest = (0..32).map(large).collect::<Vec<_>>();
            let rows = BTreeMap::from([(contact, newest.clone())]);
            history.add(rows, |_, _| Ok(())).1.unwrap();
            let file = folder.0.join(format!("{contact}.json"));
            assert!(fs::metadata(file).unwrap().len() <= MAX_FILE_BYTES as u64);
        }
        let reopened = History::<Large>::open(folder.0.clone(), owner.id()).unwrap();
        let rows = reopened.rows(contact);
        assert!(rows.len() >= 64 && rows.len() < KEEP);
        let ids = |rows: &[Large]| rows.iter().map(Row::id).collect::<Vec<_>>();
        assert_eq!(ids(&rows[rows.len() - 32..]), ids(&newest));
    }

    #[test]
    fn files_that_are_not_this_history_are_refused_and_unfinished_ones_removed() {
        let (owner, contact) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let folder = folder();
        let open = |owner: &Identity| History::<Large>::open(folder.0.clone(), owner.id());
        let mut history = open(&owner).unwrap();
        let row = Large(Uuid::new_v4(), "text".into());
        let rows = BTreeMap::from([(contact.id(), vec![row.clone()])]);
        history.add(rows, |_, _| Ok(())).1.unwrap();
        let file = folder.0.join(format!("{}.json", contact.id()));
        let unfinished = storage::temporary_path(&file, owner.id());
        fs::copy(&file, &unfinished).unwrap();
        assert_eq!(open(&owner).unwrap().rows(contact.id()).len(), 1);
        assert!(!unfinished.exists());
        assert!(open(&contact).is_err(), "another identity's history");

        let saved = fs::read_to_string(&file).unwrap();
        let twice = serde_json::to_string(&row).unwrap();
        for broken in [
            saved.replace("\"version\":1", "\"version\":2"),
            saved.replace(&twice, &format!("{twice},{twice}")),
            saved.replace("\"text\"", "\"x\""),
            saved.replace(&contact.id().to_string(), &owner.id().to_string()),
        ] {
            assert_ne!(broken, saved);
            fs::write(&file, broken).unwrap();
            assert!(open(&owner).is_err());
        }
        fs::write(&file, saved).unwrap();
        open(&owner).unwrap();
    }
}
