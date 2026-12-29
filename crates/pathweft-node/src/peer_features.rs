//! What the other phone can do, remembered on disk (step T3 of docs/large-items-design.md).
//!
//! The capability probe (contact path and group-only path in `node/groupmsg.rs`) already learns
//! a version from each peer. This store keeps that answer per pinned contact and per
//! (group, group-only member) in one small private file. The saved values are read back
//! after a restart by the features that ask what a phone can do; they deliberately do not
//! fill the live probe state (see `seed_peer_features` in `node/groupmsg.rs`: filling it
//! suppressed the fresh probe whose wake drives session recovery). The version is a plain
//! number saved exactly as the peer answered it (never higher
//! than what this node announced, which the probe already caps) and a saved value never goes
//! down for one identity. The version this node announces stays 2 here; a later step raises it,
//! and the next job reads these numbers for its own feature.
//!
//! The API is deliberately general: get the saved version of a contact or of a group-only pair,
//! raise it when the peer answers higher, forget a pair when its scope ends. Saving runs on a
//! blocking thread (design section 5: slow saves stay off the async workers), never inline.
//! A missing, damaged, oversized or newer file simply starts empty: it must never stop the node.

use crate::storage;
use anyhow::Result;
use pathweft_core::NodeId;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// The most contact rows kept on disk.
pub(crate) const MAX_CONTACT_ROWS: usize = 256;
/// The most (group, member) rows kept on disk.
pub(crate) const MAX_SCOPED_ROWS: usize = 1024;
/// The file size cap: it holds every row the store allows (256 contacts and 1,024 scoped
/// pairs at about 170 KiB in the worst case).
pub(crate) const MAX_BYTES: usize = 256 * 1024;
/// The on-disk format version. A newer file is ignored (the store starts empty), never fatal.
const FILE_VERSION: u8 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u8,
    owner: NodeId,
    contacts: BTreeMap<NodeId, u8>,
    scoped: Vec<ScopedRow>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedRow {
    group: NodeId,
    peer: NodeId,
    version: u8,
}

#[derive(Default)]
struct Doc {
    contacts: BTreeMap<NodeId, u8>,
    scoped: BTreeMap<(NodeId, NodeId), u8>,
}

pub(crate) struct PeerFeatures {
    path: PathBuf,
    owner: NodeId,
    doc: Mutex<Doc>,
    /// Serialises the blocking saves so two never write the temporary file at once.
    save_lock: Mutex<()>,
    /// Bumped at every scheduled save; a save whose number a newer save has passed is skipped.
    scheduled: AtomicU64,
    written: Mutex<u64>,
    /// The last save's handle, so tests can wait for the blocking thread to finish.
    last_save: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl PeerFeatures {
    /// Open the store beside the control socket. Never fails: anything unreadable, damaged,
    /// oversized, from another owner or from a newer version starts empty.
    pub(crate) fn open(control: &Path, owner: NodeId) -> Arc<Self> {
        let path = storage::state_path(control, ".peer-features.json")
            .unwrap_or_else(|_| control.with_extension("peer-features.json"));
        let doc = match storage::read_private_json::<Stored>(&path, MAX_BYTES) {
            Ok(Some(stored)) if stored.version == FILE_VERSION && stored.owner == owner => Doc {
                contacts: stored
                    .contacts
                    .into_iter()
                    .filter(|(_, version)| *version > 0)
                    .take(MAX_CONTACT_ROWS)
                    .collect(),
                scoped: stored
                    .scoped
                    .into_iter()
                    .filter(|row| row.version > 0)
                    .take(MAX_SCOPED_ROWS)
                    .map(|row| ((row.group, row.peer), row.version))
                    .collect(),
            },
            _ => Doc::default(),
        };
        Arc::new(Self {
            path,
            owner,
            doc: Mutex::new(doc),
            save_lock: Mutex::new(()),
            scheduled: AtomicU64::new(0),
            written: Mutex::new(0),
            last_save: Mutex::new(None),
        })
    }

    /// The saved version for a pinned contact (`0` when nothing was learned). Read by the
    /// next feature step; tests use it today.
    #[allow(dead_code)]
    pub(crate) fn contact_version(&self, peer: NodeId) -> u8 {
        self.doc
            .lock()
            .unwrap()
            .contacts
            .get(&peer)
            .copied()
            .unwrap_or(0)
    }

    /// The saved version for one group-only member (`0` when nothing was learned).
    #[allow(dead_code)]
    pub(crate) fn scoped_version(&self, group: NodeId, peer: NodeId) -> u8 {
        self.doc
            .lock()
            .unwrap()
            .scoped
            .get(&(group, peer))
            .copied()
            .unwrap_or(0)
    }

    /// Raise a contact's saved version to what it answered. Returns true when the saved value
    /// rose (and a save was scheduled); a lower or equal answer changes nothing.
    pub(crate) fn raise_contact(self: &Arc<Self>, peer: NodeId, version: u8) -> bool {
        if version == 0 {
            return false;
        }
        let mut doc = self.doc.lock().unwrap();
        let current = doc.contacts.get(&peer).copied().unwrap_or(0);
        if version <= current {
            return false;
        }
        if current == 0 && doc.contacts.len() >= MAX_CONTACT_ROWS {
            return false;
        }
        doc.contacts.insert(peer, version);
        drop(doc);
        self.schedule_save();
        true
    }

    /// Set a contact's saved version to exactly `version` (step R2 downgrade path only: a
    /// fresh challenge-bound probe answer negotiated lower than what was saved, because the
    /// peer went back to an older app). Returns true when the saved value changed.
    pub(crate) fn set_contact(self: &Arc<Self>, peer: NodeId, version: u8) -> bool {
        let mut doc = self.doc.lock().unwrap();
        let current = doc.contacts.get(&peer).copied().unwrap_or(0);
        if version == current {
            return false;
        }
        if current == 0 && version != 0 && doc.contacts.len() >= MAX_CONTACT_ROWS {
            return false;
        }
        if version == 0 {
            doc.contacts.remove(&peer);
        } else {
            doc.contacts.insert(peer, version);
        }
        drop(doc);
        self.schedule_save();
        true
    }

    /// Raise one group-only pair's saved version. Same rule as `raise_contact`.
    pub(crate) fn raise_scoped(self: &Arc<Self>, group: NodeId, peer: NodeId, version: u8) -> bool {
        if version == 0 {
            return false;
        }
        let mut doc = self.doc.lock().unwrap();
        let current = doc.scoped.get(&(group, peer)).copied().unwrap_or(0);
        if version <= current {
            return false;
        }
        if current == 0 && doc.scoped.len() >= MAX_SCOPED_ROWS {
            return false;
        }
        doc.scoped.insert((group, peer), version);
        drop(doc);
        self.schedule_save();
        true
    }

    /// Forget one contact (it was deleted, or it was blocked).
    pub(crate) fn forget_contact(self: &Arc<Self>, peer: NodeId) {
        let mut doc = self.doc.lock().unwrap();
        if doc.contacts.remove(&peer).is_some() {
            drop(doc);
            self.schedule_save();
        }
    }

    /// Keep only the contacts `keep` accepts (the contact list shrank; review L2). Frees row
    /// space so a full store cannot keep a new contact out forever.
    pub(crate) fn retain_contacts(self: &Arc<Self>, keep: impl Fn(NodeId) -> bool) {
        let mut doc = self.doc.lock().unwrap();
        let before = doc.contacts.len();
        doc.contacts.retain(|peer, _| keep(*peer));
        let changed = doc.contacts.len() != before;
        drop(doc);
        if changed {
            self.schedule_save();
        }
    }

    /// Forget one group-only pair (its scope ended).
    pub(crate) fn forget_scoped(self: &Arc<Self>, group: NodeId, peer: NodeId) {
        let mut doc = self.doc.lock().unwrap();
        if doc.scoped.remove(&(group, peer)).is_some() {
            drop(doc);
            self.schedule_save();
        }
    }

    /// Keep only the group-only pairs `keep` accepts (their scopes still exist).
    pub(crate) fn retain_scoped(self: &Arc<Self>, keep: impl Fn(NodeId, NodeId) -> bool) {
        let mut doc = self.doc.lock().unwrap();
        let before = doc.scoped.len();
        doc.scoped.retain(|(group, peer), _| keep(*group, *peer));
        let changed = doc.scoped.len() != before;
        drop(doc);
        if changed {
            self.schedule_save();
        }
    }

    /// Save now, on the caller's thread. Production always goes through `schedule_save` (a
    /// blocking thread); tests call this directly.
    pub(crate) fn save_now(&self) -> Result<()> {
        let stored = {
            let doc = self.doc.lock().unwrap();
            Stored {
                version: FILE_VERSION,
                owner: self.owner,
                contacts: doc.contacts.clone(),
                scoped: doc
                    .scoped
                    .iter()
                    .map(|((group, peer), version)| ScopedRow {
                        group: *group,
                        peer: *peer,
                        version: *version,
                    })
                    .collect(),
            }
        };
        let bytes = serde_json::to_vec(&stored)?;
        // A save that is itself too large must never delete the good file already there:
        // the memory copy stays authoritative and the next, smaller save writes again.
        anyhow::ensure!(
            bytes.len() <= MAX_BYTES,
            "peer features exceed the size limit"
        );
        match storage::write_private_state(&self.path, self.owner, &bytes, MAX_BYTES) {
            Ok(()) => Ok(()),
            Err(_) => {
                // An oversized or otherwise unwritable file left behind would block every
                // later save. It is this store's own file in the node's private folder, and
                // the memory copy stays authoritative, so clear it and try once more.
                let _ = std::fs::remove_file(&self.path);
                storage::write_private_state(&self.path, self.owner, &bytes, MAX_BYTES)
            }
        }
    }

    /// Write the current snapshot on a blocking thread (design section 5), never on an async
    /// worker. With no runtime running there is no blocking pool to use, so nothing is
    /// scheduled; `save_now` remains for tests. A failed save is dropped: the memory copy stays
    /// authoritative and the next rise saves again.
    fn schedule_save(self: &Arc<Self>) {
        let this = Arc::clone(self);
        let generation = self.scheduled.fetch_add(1, Ordering::SeqCst) + 1;
        let task = move || {
            let _guard = this.save_lock.lock().unwrap();
            {
                let mut written = this.written.lock().unwrap();
                if generation < *written {
                    return;
                }
                *written = generation;
            }
            let _ = this.save_now();
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            // Keep only the newest handle; a dropped older handle does not cancel its task.
            *self.last_save.lock().unwrap() = Some(handle.spawn_blocking(task));
        }
    }

    /// Tests only: wait for the last scheduled blocking save to finish.
    #[cfg(test)]
    pub(crate) async fn wait_saved(&self) {
        let handle = self.last_save.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::Identity;
    use std::os::unix::fs::DirBuilderExt;

    fn temp_store() -> (PathBuf, NodeId, Arc<PeerFeatures>) {
        let dir = std::env::temp_dir().join(format!("pw-peerfeat-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)
            .unwrap();
        let control = dir.join("control.sock");
        let owner = Identity::generate().unwrap().id();
        let store = PeerFeatures::open(&control, owner);
        (dir, owner, store)
    }

    #[test]
    fn versions_rise_never_fall_and_survive_a_reopen() {
        let (dir, owner, store) = temp_store();
        let peer = Identity::generate().unwrap().id();
        let group = Identity::generate().unwrap().id();
        assert_eq!(store.contact_version(peer), 0);
        assert!(store.raise_contact(peer, 2));
        assert!(
            !store.raise_contact(peer, 2),
            "the same answer again changes nothing"
        );
        assert!(
            !store.raise_contact(peer, 1),
            "a lower answer never lowers the saved value"
        );
        assert!(!store.raise_contact(peer, 0));
        assert!(store.raise_scoped(group, peer, 2));
        store.save_now().unwrap();
        let control = dir.join("control.sock");
        let reopened = PeerFeatures::open(&control, owner);
        assert_eq!(reopened.contact_version(peer), 2);
        assert_eq!(reopened.scoped_version(group, peer), 2);
        // A higher answer still raises after the restart, and is saved exactly as answered.
        assert!(reopened.raise_contact(peer, 3));
        assert_eq!(reopened.contact_version(peer), 3);
        reopened.save_now().unwrap();
        let again = PeerFeatures::open(&control, owner);
        assert_eq!(again.contact_version(peer), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_damaged_newer_or_foreign_file_starts_empty_and_never_stops_the_store() {
        let (dir, owner, store) = temp_store();
        let peer = Identity::generate().unwrap().id();
        let control = dir.join("control.sock");
        let path = storage::state_path(&control, ".peer-features.json").unwrap();
        // Damaged bytes.
        std::fs::write(&path, b"not json").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(PeerFeatures::open(&control, owner).contact_version(peer), 0);
        // A newer format version.
        let newer = Stored {
            version: FILE_VERSION + 1,
            owner,
            contacts: BTreeMap::from([(peer, 2)]),
            scoped: vec![],
        };
        storage::write_private_state(
            &path,
            owner,
            &serde_json::to_vec(&newer).unwrap(),
            MAX_BYTES,
        )
        .unwrap();
        assert_eq!(PeerFeatures::open(&control, owner).contact_version(peer), 0);
        // Another owner's file.
        let foreign = Stored {
            version: FILE_VERSION,
            owner: Identity::generate().unwrap().id(),
            contacts: BTreeMap::from([(peer, 2)]),
            scoped: vec![],
        };
        storage::write_private_state(
            &path,
            owner,
            &serde_json::to_vec(&foreign).unwrap(),
            MAX_BYTES,
        )
        .unwrap();
        assert_eq!(PeerFeatures::open(&control, owner).contact_version(peer), 0);
        // Oversized: refused by the reader's cap, still empty rather than an error.
        std::fs::write(&path, vec![b'x'; MAX_BYTES + 1]).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(PeerFeatures::open(&control, owner).contact_version(peer), 0);
        // The store itself still works and overwrites the mess.
        assert!(store.raise_contact(peer, 2));
        store.save_now().unwrap();
        assert_eq!(PeerFeatures::open(&control, owner).contact_version(peer), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn forget_and_retain_scoped_rows() {
        let (dir, owner, store) = temp_store();
        let group_a = Identity::generate().unwrap().id();
        let group_b = Identity::generate().unwrap().id();
        let peer = Identity::generate().unwrap().id();
        assert!(store.raise_scoped(group_a, peer, 2));
        assert!(store.raise_scoped(group_b, peer, 2));
        store.retain_scoped(|group, _| group == group_a);
        assert_eq!(store.scoped_version(group_a, peer), 2);
        assert_eq!(store.scoped_version(group_b, peer), 0);
        store.forget_scoped(group_a, peer);
        assert_eq!(store.scoped_version(group_a, peer), 0);
        store.save_now().unwrap();
        let control = dir.join("control.sock");
        assert_eq!(
            PeerFeatures::open(&control, owner).scoped_version(group_a, peer),
            0
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn forget_contact_removes_only_that_contact() {
        let (dir, owner, store) = temp_store();
        let peer = Identity::generate().unwrap().id();
        assert!(store.raise_contact(peer, 2));
        store.forget_contact(peer);
        assert_eq!(store.contact_version(peer), 0);
        store.save_now().unwrap();
        let control = dir.join("control.sock");
        assert_eq!(PeerFeatures::open(&control, owner).contact_version(peer), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_cap_holds_every_allowed_row() {
        let (dir, owner, store) = temp_store();
        let contacts: Vec<NodeId> = (0..MAX_CONTACT_ROWS)
            .map(|_| Identity::generate().unwrap().id())
            .collect();
        for peer in &contacts {
            assert!(store.raise_contact(*peer, 255));
        }
        let group = Identity::generate().unwrap().id();
        let scoped: Vec<NodeId> = (0..MAX_SCOPED_ROWS)
            .map(|_| Identity::generate().unwrap().id())
            .collect();
        for peer in &scoped {
            assert!(store.raise_scoped(group, *peer, 255));
        }
        store.save_now().unwrap();
        let control = dir.join("control.sock");
        let path = storage::state_path(&control, ".peer-features.json").unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() <= MAX_BYTES as u64);
        let reopened = PeerFeatures::open(&control, owner);
        for peer in &contacts {
            assert_eq!(
                reopened.contact_version(*peer),
                store.contact_version(*peer),
                "every allowed contact row survives the save"
            );
            assert!(reopened.contact_version(*peer) > 0);
        }
        for peer in &scoped {
            assert_eq!(
                reopened.scoped_version(group, *peer),
                store.scoped_version(group, *peer),
                "every allowed scoped row survives the save"
            );
            assert!(reopened.scoped_version(group, *peer) > 0);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_too_large_save_never_deletes_the_good_file() {
        let (dir, owner, store) = temp_store();
        let peer = Identity::generate().unwrap().id();
        assert!(store.raise_contact(peer, 2));
        store.save_now().unwrap();
        // Stuff the memory copy far past the cap, past what `raise_*` would ever allow.
        {
            let mut doc = store.doc.lock().unwrap();
            for _ in 0..5_000 {
                doc.scoped.insert(
                    (
                        Identity::generate().unwrap().id(),
                        Identity::generate().unwrap().id(),
                    ),
                    255,
                );
            }
        }
        assert!(store.save_now().is_err());
        let control = dir.join("control.sock");
        assert_eq!(
            PeerFeatures::open(&control, owner).contact_version(peer),
            2,
            "the good file is still there, untouched"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
