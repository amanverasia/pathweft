use super::MailboxRelay;
use super::store::RedeemedInfo;
use crate::storage;
use anyhow::{Context, Result, bail, ensure};
use pathweft_core::{Identity, NodeId};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const MAX_CLIENT_FILE_BYTES: usize = 64 * 1024;
/// Version 1 held only the account. Version 2 (E-14 follow-up, 4 Dec 2026) adds the deposit
/// label this node issued to each contact (`contact_labels`, mapping M1) and the labels still to
/// be removed at the relay (`pending_removals`). Version 1 files load and are written as version
/// 2 at their next change; a newer version is refused and the file is left untouched.
pub(crate) const CLIENT_VERSION: u8 = 2;
/// Most labels waiting for removal at the relay. A label is removed once the relay answers, so
/// this only fills while the relay stays unreachable. Never dropped to make room: a revoked
/// label must stay revoked (D-9).
pub(crate) const MAX_PENDING_REMOVALS: usize = 64;

/// The deposit label this node issued, on its own relay mailbox, for one contact (M1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactLabel {
    pub contact: NodeId,
    pub label: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClientDocument {
    pub version: u8,
    pub owner: NodeId,
    pub relay: MailboxRelay,
    pub identity: PathBuf,
    pub redeemed: bool,
    pub max_labels: u8,
    pub max_wait_ms: u64,
    pub labels: Vec<Uuid>,
    /// Version 2: one issued label per contact, sorted by contact.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contact_labels: Vec<ContactLabel>,
    /// Version 2: labels to remove at the relay (a blocked contact's label), oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_removals: Vec<Uuid>,
}

pub(crate) struct ClientStore {
    path: PathBuf,
    document: Option<ClientDocument>,
}

impl ClientStore {
    pub fn open(control: &Path, owner: NodeId) -> Result<Self> {
        let path = storage::state_path(control, ".mailbox-client.json")?;
        let tmp = storage::temporary_path(&path, owner);
        let not_found = |p: &Path| {
            matches!(
                std::fs::symlink_metadata(p),
                Err(ref err) if err.kind() == std::io::ErrorKind::NotFound
            )
        };
        if not_found(&path) && not_found(&tmp) {
            return Ok(Self {
                path,
                document: None,
            });
        }
        // The version is read first: a newer file has fields this build does not know, and must be
        // refused for its version, not for a parse error.
        let raw: Option<serde_json::Value> =
            storage::read_private_json(&path, MAX_CLIENT_FILE_BYTES)?;
        let document = match raw {
            None => None,
            Some(raw) => {
                let version = raw.get("version").and_then(serde_json::Value::as_u64);
                ensure!(
                    matches!(version, Some(1..=2)),
                    "mailbox client state version mismatch"
                );
                // Version 2 fields are refused by name in a version 1 file, even when empty: a
                // version 1 build rejects the unknown names (D-18 review).
                ensure!(
                    version == Some(2)
                        || (raw.get("contact_labels").is_none()
                            && raw.get("pending_removals").is_none()),
                    "mailbox client state version mismatch"
                );
                Some(serde_json::from_value::<ClientDocument>(raw)?)
            }
        };
        if let Some(doc) = &document {
            Self::validate(doc, owner)?;
        }
        storage::discard_private_temporary(&path, owner, MAX_CLIENT_FILE_BYTES)?;
        Ok(Self { path, document })
    }

    fn validate(doc: &ClientDocument, owner: NodeId) -> Result<()> {
        ensure!(
            (1..=CLIENT_VERSION).contains(&doc.version),
            "mailbox client state version mismatch"
        );
        ensure!(doc.owner == owner, "{}", storage::OLDER_IDENTITY);
        doc.relay.validate(owner)?;
        ensure!(
            doc.version >= 2 || (doc.contact_labels.is_empty() && doc.pending_removals.is_empty()),
            "mailbox client state version mismatch"
        );
        let mut contacts = HashSet::new();
        let mut labels = HashSet::new();
        for entry in &doc.contact_labels {
            ensure!(
                entry.contact != owner
                    && !entry.label.is_nil()
                    && contacts.insert(entry.contact)
                    && labels.insert(entry.label)
                    && doc.labels.contains(&entry.label),
                "invalid mailbox contact label"
            );
        }
        ensure!(
            doc.pending_removals.len() <= MAX_PENDING_REMOVALS,
            "too many pending mailbox label removals"
        );
        let mut pending = HashSet::new();
        for label in &doc.pending_removals {
            ensure!(
                !label.is_nil() && pending.insert(*label) && !labels.contains(label),
                "invalid pending mailbox label removal"
            );
        }
        ensure!(
            (1..=16).contains(&doc.max_labels)
                && doc.labels.len() <= doc.max_labels as usize
                && !doc.labels.iter().any(Uuid::is_nil),
            "invalid mailbox client state"
        );
        Ok(())
    }

    pub fn get(&self) -> Option<&ClientDocument> {
        self.document.as_ref()
    }

    pub fn load_identity(
        &self,
        owner: NodeId,
    ) -> Result<Option<(MailboxRelay, Identity, &ClientDocument)>> {
        let Some(doc) = &self.document else {
            return Ok(None);
        };
        let identity = storage::load_identity(&doc.identity)?;
        ensure!(
            identity.id() != owner && identity.public_key() != doc.relay.public_key,
            "pickup requires a separate mailbox identity"
        );
        Ok(Some((doc.relay, identity, doc)))
    }

    pub fn save_pending_redemption(
        &mut self,
        owner: NodeId,
        relay: MailboxRelay,
        identity_path: PathBuf,
        initial_labels: Vec<Uuid>,
    ) -> Result<()> {
        if let Some(existing) = &self.document
            && existing.redeemed
        {
            bail!("mailbox client already has a redeemed mailbox account");
        }
        let doc = ClientDocument {
            version: CLIENT_VERSION,
            owner,
            relay,
            identity: identity_path,
            redeemed: false,
            max_labels: 16,
            max_wait_ms: super::DEFAULT_WAIT_MS,
            labels: initial_labels,
            contact_labels: Vec::new(),
            pending_removals: Vec::new(),
        };
        self.write(doc)
    }

    fn write(&mut self, doc: ClientDocument) -> Result<()> {
        Self::validate(&doc, doc.owner)?;
        let bytes = serde_json::to_vec(&doc)?;
        storage::write_private_state(&self.path, doc.owner, &bytes, MAX_CLIENT_FILE_BYTES)?;
        self.document = Some(doc);
        Ok(())
    }

    /// The same document with `labels` as the relay's label list: a contact label or pending
    /// removal whose label the relay no longer holds is finished and drops out.
    fn with_labels(mut doc: ClientDocument, labels: Vec<Uuid>) -> ClientDocument {
        doc.contact_labels
            .retain(|entry| labels.contains(&entry.label));
        doc.pending_removals.retain(|label| labels.contains(label));
        doc.labels = labels;
        doc.version = CLIENT_VERSION;
        doc
    }

    pub fn save_active(
        &mut self,
        owner: NodeId,
        relay: MailboxRelay,
        identity_path: PathBuf,
        info: &RedeemedInfo,
    ) -> Result<()> {
        // The issued-label map and the pending removals belong to the same relay account: they
        // are carried over, not rebuilt. (A different relay starts with none.)
        let same_account = self
            .document
            .as_ref()
            .filter(|old| old.relay == relay && old.identity == identity_path);
        let doc = ClientDocument {
            version: CLIENT_VERSION,
            owner,
            relay,
            identity: identity_path,
            redeemed: true,
            max_labels: info.max_labels,
            max_wait_ms: info.max_wait_ms,
            labels: Vec::new(),
            contact_labels: same_account
                .map(|old| old.contact_labels.clone())
                .unwrap_or_default(),
            pending_removals: same_account
                .map(|old| old.pending_removals.clone())
                .unwrap_or_default(),
        };
        self.write(Self::with_labels(doc, info.labels.clone()))
    }

    /// Forget the mailbox account (PENDING S-25): delete the client state durably.
    pub fn clear(&mut self, owner: NodeId) -> Result<()> {
        storage::remove_private_state(&self.path, owner, MAX_CLIENT_FILE_BYTES)?;
        self.document = None;
        Ok(())
    }

    pub fn update_labels(&mut self, labels: Vec<Uuid>) -> Result<()> {
        let doc = self
            .document
            .clone()
            .context("no redeemed mailbox account configured")?;
        let mut labels = labels;
        labels.sort();
        self.write(Self::with_labels(doc, labels))
    }

    /// Record the label issued to `contact` (mapping M1). The label must be one of the account's
    /// labels, must not be waiting for removal (a revoked label is never reused, D-9) and must not
    /// belong to another contact. A contact has one label: a second one replaces the first only
    /// by removing it first.
    pub fn set_contact_label(&mut self, contact: NodeId, label: Uuid) -> Result<()> {
        self.check_contact_label(contact, label)?;
        let mut doc = self
            .document
            .clone()
            .context("no redeemed mailbox account configured")?;
        if !doc.contact_labels.iter().any(|entry| entry.label == label) {
            doc.contact_labels.push(ContactLabel { contact, label });
            doc.contact_labels.sort_by_key(|entry| entry.contact);
        }
        doc.version = CLIENT_VERSION;
        self.write(doc)
    }

    /// The checks `set_contact_label` makes, without writing: asked before the relay is told to
    /// issue a label, so a refusal never leaves a label at the relay that the map cannot hold.
    pub fn check_contact_label(&self, contact: NodeId, label: Uuid) -> Result<()> {
        let doc = self
            .document
            .as_ref()
            .filter(|doc| doc.redeemed)
            .context("no redeemed mailbox account configured")?;
        ensure!(
            !doc.pending_removals.contains(&label),
            "that label was revoked and is never reused"
        );
        ensure!(
            doc.contact_labels
                .iter()
                .all(|entry| entry.contact != contact || entry.label == label),
            "this contact already has a label"
        );
        ensure!(
            doc.contact_labels
                .iter()
                .all(|entry| entry.label != label || entry.contact == contact),
            "this label belongs to another contact"
        );
        Ok(())
    }

    /// Move `contact`'s issued label from the map to the pending removals, in one durable write.
    /// Returns the label, or `None` when the contact had none. Fails, changing nothing, when
    /// `MAX_PENDING_REMOVALS` labels already wait.
    pub fn queue_label_removal(&mut self, contact: NodeId) -> Result<Option<Uuid>> {
        let Some(mut doc) = self.document.clone().filter(|doc| doc.redeemed) else {
            return Ok(None);
        };
        let Some(position) = doc
            .contact_labels
            .iter()
            .position(|entry| entry.contact == contact)
        else {
            return Ok(None);
        };
        let label = doc.contact_labels.remove(position).label;
        ensure!(
            doc.pending_removals.len() < MAX_PENDING_REMOVALS,
            "too many mailbox labels are waiting to be removed at the relay"
        );
        doc.pending_removals.push(label);
        doc.version = CLIENT_VERSION;
        self.write(doc)?;
        Ok(Some(label))
    }

    /// The relay confirmed the removal (or the account is gone): drop `label` from the pending
    /// list and from the account's label list.
    pub fn finish_label_removal(&mut self, label: Uuid) -> Result<()> {
        let Some(mut doc) = self.document.clone() else {
            return Ok(());
        };
        let before = (doc.pending_removals.len(), doc.labels.len());
        doc.pending_removals.retain(|pending| *pending != label);
        doc.labels.retain(|item| *item != label);
        if before == (doc.pending_removals.len(), doc.labels.len()) {
            return Ok(());
        }
        doc.version = CLIENT_VERSION;
        self.write(doc)
    }

    /// Move every blocked contact's still-mapped label to the pending removals (start-up repair:
    /// a block made while the node was stopped, or a crash between the two files).
    pub fn queue_removals_for(&mut self, blocked: &[NodeId]) -> Result<usize> {
        let mut moved = 0;
        for contact in blocked {
            if self.queue_label_removal(*contact)?.is_some() {
                moved += 1;
            }
        }
        Ok(moved)
    }
}

/// The issued-label map and the pending removals read straight from the node's state file, for a
/// host whose node is stopped (the Android bridge). Empty when there is no account.
pub fn stopped_contact_labels(control: &Path, owner: NodeId) -> Result<serde_json::Value> {
    let store = ClientStore::open(control, owner)?;
    let (labels, pending) = store
        .get()
        .filter(|doc| doc.redeemed)
        .map(|doc| (doc.contact_labels.clone(), doc.pending_removals.clone()))
        .unwrap_or_default();
    Ok(serde_json::json!({"contact_labels": labels, "pending_removals": pending}))
}

/// Revoke `contact`'s issued label while the node is stopped: it moves to the pending removals,
/// and the node removes it at the relay after its next start. Returns the label, if there was one.
pub fn stopped_queue_label_removal(
    control: &Path,
    owner: NodeId,
    contact: NodeId,
) -> Result<Option<Uuid>> {
    ClientStore::open(control, owner)?.queue_label_removal(contact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Directory(PathBuf);
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn client_store_persists_pending_and_active_redemption_with_owner_check() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-mcli-{}", Uuid::new_v4())));
        storage::private_directory(&dir.0).unwrap();
        let control = dir.0.join("c.sock");
        let owner = Identity::generate().unwrap().id();
        let relay_key = Identity::generate().unwrap().public_key();
        let relay = MailboxRelay {
            address: Some("192.168.1.20:39001".parse().unwrap()),
            public_key: relay_key,
        };
        let key_path = dir.0.join("mailbox.key");
        let pickup_id = Identity::generate().unwrap();
        storage::save_identity(&key_path, &pickup_id).unwrap();

        let l1 = Uuid::new_v4();
        let mut store = ClientStore::open(&control, owner).unwrap();
        store
            .save_pending_redemption(owner, relay, key_path.clone(), vec![l1])
            .unwrap();
        assert!(!store.get().unwrap().redeemed);

        store
            .save_active(
                owner,
                relay,
                key_path.clone(),
                &RedeemedInfo {
                    max_labels: 8,
                    max_wait_ms: 60_000,
                    labels: vec![l1],
                },
            )
            .unwrap();

        let reopened = ClientStore::open(&control, owner).unwrap();
        let (_, loaded_id, doc) = reopened.load_identity(owner).unwrap().unwrap();
        assert!(doc.redeemed);
        assert_eq!(loaded_id.id(), pickup_id.id());

        let other_owner = Identity::generate().unwrap().id();
        assert!(ClientStore::open(&control, other_owner).is_err());
    }

    struct Fixture {
        _dir: Directory,
        control: PathBuf,
        file: PathBuf,
        owner: NodeId,
        relay: MailboxRelay,
        key_path: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = Directory(std::env::temp_dir().join(format!("pw-mcli-{}", Uuid::new_v4())));
        storage::private_directory(&dir.0).unwrap();
        let control = dir.0.join("c.sock");
        let file = storage::state_path(&control, ".mailbox-client.json").unwrap();
        let owner = Identity::generate().unwrap().id();
        let relay = MailboxRelay {
            address: Some("192.168.1.20:39001".parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        };
        let key_path = dir.0.join("mailbox.key");
        storage::save_identity(&key_path, &Identity::generate().unwrap()).unwrap();
        Fixture {
            _dir: dir,
            control,
            file,
            owner,
            relay,
            key_path,
        }
    }

    fn info(labels: &[Uuid]) -> RedeemedInfo {
        RedeemedInfo {
            max_labels: 8,
            max_wait_ms: 60_000,
            labels: labels.to_vec(),
        }
    }

    fn active(f: &Fixture, labels: &[Uuid]) -> ClientStore {
        let mut store = ClientStore::open(&f.control, f.owner).unwrap();
        store
            .save_active(f.owner, f.relay, f.key_path.clone(), &info(labels))
            .unwrap();
        store
    }

    #[test]
    fn version_one_files_load_and_upgrade_and_newer_or_malformed_ones_are_refused_untouched() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        let label = Uuid::new_v4();
        // A version 1 file, exactly as the earlier build wrote it.
        let v1 = serde_json::json!({
            "version": 1, "owner": f.owner, "relay": f.relay, "identity": f.key_path,
            "redeemed": true, "max_labels": 8, "max_wait_ms": 60_000, "labels": [label]
        });
        let write = |value: &serde_json::Value| {
            let _ = fs::remove_file(&f.file);
            fs::write(&f.file, serde_json::to_vec(value).unwrap()).unwrap();
            fs::set_permissions(&f.file, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(&v1);
        let mut store = ClientStore::open(&f.control, f.owner).unwrap();
        let doc = store.get().unwrap();
        assert!(doc.contact_labels.is_empty() && doc.pending_removals.is_empty());
        // The file is rewritten as version 2 at the next change.
        let contact = Identity::generate().unwrap().id();
        store.set_contact_label(contact, label).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&f.file).unwrap()).unwrap();
        assert_eq!(saved["version"], 2);
        assert_eq!(
            saved["contact_labels"][0]["label"],
            serde_json::json!(label)
        );
        // A newer version, a version 1 file that already holds version 2 fields, and an
        // unknown version are refused, and the file stays as it was.
        let mut newer = saved.clone();
        newer["version"] = serde_json::json!(3);
        newer["future_field"] = serde_json::json!(true);
        let mut disguised = v1.clone();
        disguised["contact_labels"] = saved["contact_labels"].clone();
        for bad in [newer, disguised, serde_json::json!({"version": 0})] {
            write(&bad);
            let before = fs::read(&f.file).unwrap();
            let error = ClientStore::open(&f.control, f.owner).err().unwrap();
            assert!(!error.to_string().is_empty());
            assert_eq!(fs::read(&f.file).unwrap(), before);
        }
        // Version 2 reads back what was written.
        write(&saved);
        let reopened = ClientStore::open(&f.control, f.owner).unwrap();
        assert_eq!(reopened.get().unwrap().contact_labels.len(), 1);
    }

    #[test]
    fn a_version_one_file_with_an_empty_version_two_field_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        let v1 = serde_json::json!({
            "version": 1, "owner": f.owner, "relay": f.relay, "identity": f.key_path,
            "redeemed": true, "max_labels": 8, "max_wait_ms": 60_000, "labels": [Uuid::new_v4()]
        });
        for field in ["contact_labels", "pending_removals"] {
            let mut file = v1.clone();
            file[field] = serde_json::json!([]);
            let _ = fs::remove_file(&f.file);
            fs::write(&f.file, serde_json::to_vec(&file).unwrap()).unwrap();
            fs::set_permissions(&f.file, fs::Permissions::from_mode(0o600)).unwrap();
            let before = fs::read(&f.file).unwrap();
            let error = ClientStore::open(&f.control, f.owner).err().unwrap();
            assert!(error.to_string().contains("version mismatch"), "{error}");
            assert_eq!(fs::read(&f.file).unwrap(), before, "left untouched");
            // The same empty field is fine in a version 2 file.
            file["version"] = serde_json::json!(2);
            fs::write(&f.file, serde_json::to_vec(&file).unwrap()).unwrap();
            ClientStore::open(&f.control, f.owner).unwrap();
        }
    }

    #[test]
    fn the_map_and_pending_removals_survive_every_rewrite_of_the_account_document() {
        let f = fixture();
        let (l1, l2, l3) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (c1, c2) = (
            Identity::generate().unwrap().id(),
            Identity::generate().unwrap().id(),
        );
        let mut store = active(&f, &[l1, l2, l3]);
        store.set_contact_label(c1, l1).unwrap();
        store.set_contact_label(c2, l2).unwrap();
        // One label per contact, one contact per label, and a label must be the account's.
        assert!(store.set_contact_label(c1, l3).is_err());
        assert!(
            store
                .set_contact_label(Identity::generate().unwrap().id(), l1)
                .is_err()
        );
        assert!(store.set_contact_label(c1, Uuid::new_v4()).is_err());
        assert_eq!(store.queue_label_removal(c2).unwrap(), Some(l2));
        assert_eq!(store.queue_label_removal(c2).unwrap(), None);
        // A revoked label is never reused.
        assert!(store.set_contact_label(c2, l2).is_err());
        let expected = |store: &ClientStore| {
            let doc = store.get().unwrap();
            (doc.contact_labels.clone(), doc.pending_removals.clone())
        };
        let before = expected(&store);
        // A sync (`save_active` with the relay's list), a label change and a reopen keep both.
        store
            .save_active(f.owner, f.relay, f.key_path.clone(), &info(&[l1, l2, l3]))
            .unwrap();
        assert_eq!(expected(&store), before);
        store.update_labels(vec![l3, l2, l1]).unwrap();
        assert_eq!(expected(&store), before);
        assert_eq!(
            expected(&ClientStore::open(&f.control, f.owner).unwrap()),
            before
        );
        // A label the relay no longer holds finishes its entry: the map entry and the pending
        // removal both drop.
        store
            .save_active(f.owner, f.relay, f.key_path.clone(), &info(&[l3]))
            .unwrap();
        let doc = store.get().unwrap();
        assert!(doc.contact_labels.is_empty() && doc.pending_removals.is_empty());
        // A different relay starts with an empty map.
        let mut store = active(&f, &[l1]);
        store.set_contact_label(c1, l1).unwrap();
        let other = MailboxRelay {
            address: None,
            public_key: Identity::generate().unwrap().public_key(),
        };
        store
            .save_active(f.owner, other, f.key_path.clone(), &info(&[l1]))
            .unwrap();
        assert!(store.get().unwrap().contact_labels.is_empty());
    }

    #[test]
    fn finishing_a_removal_and_the_pending_cap_and_the_start_up_repair() {
        let f = fixture();
        let labels: Vec<Uuid> = (0..8).map(|_| Uuid::new_v4()).collect();
        let contacts: Vec<NodeId> = (0..8).map(|_| Identity::generate().unwrap().id()).collect();
        let mut store = active(&f, &labels);
        for (contact, label) in contacts.iter().zip(&labels) {
            store.set_contact_label(*contact, *label).unwrap();
        }
        // The start-up repair moves every blocked contact's label at once.
        assert_eq!(store.queue_removals_for(&contacts[..3]).unwrap(), 3);
        assert_eq!(store.queue_removals_for(&contacts[..3]).unwrap(), 0);
        assert_eq!(store.get().unwrap().pending_removals, labels[..3].to_vec());
        // The label list keeps a pending label until the relay confirms.
        assert!(store.get().unwrap().labels.contains(&labels[0]));
        store.finish_label_removal(labels[0]).unwrap();
        let doc = store.get().unwrap();
        assert!(!doc.labels.contains(&labels[0]));
        assert_eq!(doc.pending_removals, labels[1..3].to_vec());
        // A full pending list refuses a new removal and changes nothing.
        let mut doc = store.get().unwrap().clone();
        doc.pending_removals = (0..MAX_PENDING_REMOVALS).map(|_| Uuid::new_v4()).collect();
        store.write(doc).unwrap();
        let before = store.get().unwrap().clone();
        assert!(store.queue_label_removal(contacts[5]).is_err());
        assert_eq!(store.get().unwrap(), &before);
    }
}
