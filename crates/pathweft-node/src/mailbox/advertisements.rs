use crate::storage;
use anyhow::{Context, Result, ensure};
use pathweft_core::NodeId;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use uuid::Uuid;

use super::MailboxRelay;

const VERSION: u8 = storage::version::MAILBOX_ADVERTISEMENTS;
const MAX_BYTES: usize = super::drops::MAX_DROPS_FILE_BYTES;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Waiting,
    Confirmed,
    Unconfirmed,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Advertisement {
    pub id: Uuid,
    pub seq: u64,
    pub target: Option<(MailboxRelay, Uuid)>,
    pub status: Status,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    owner: NodeId,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ordering_lost: bool,
    records: BTreeMap<NodeId, Advertisement>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending: BTreeMap<NodeId, (MailboxRelay, Uuid)>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    manual_only: std::collections::BTreeSet<NodeId>,
}

pub(crate) struct Advertisements {
    path: PathBuf,
    document: Document,
}

impl Advertisements {
    pub fn open(control: &Path, owner: NodeId) -> Result<Self> {
        let path = storage::state_path(control, ".mailbox-advertisements.json")?;
        let temporary = storage::temporary_path(&path, owner);
        let missing = |path: &Path| matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound);
        let stored = if missing(&path) && missing(&temporary) {
            None
        } else {
            storage::read_private_json::<Document>(&path, MAX_BYTES)?
        };
        let ordering_lost = stored.is_none() && super::ordering_siblings_exist(control)?;
        let document = stored.unwrap_or(Document {
            version: VERSION,
            ordering_lost,
            owner,
            records: BTreeMap::new(),
            pending: BTreeMap::new(),
            manual_only: std::collections::BTreeSet::new(),
        });
        ensure!(
            document.version == VERSION && document.owner == owner,
            "invalid mailbox advertisement file version or identity"
        );
        ensure!(
            document.records.len() <= crate::node::MAX_CONTACTS,
            "too many mailbox advertisements"
        );
        for (contact, record) in &document.records {
            ensure!(
                *contact != owner && !record.id.is_nil() && record.seq != 0,
                "invalid mailbox advertisement"
            );
            if let Some((relay, label)) = record.target {
                relay.validate(owner)?;
                ensure!(
                    !label.is_nil() && relay.public_key.node_id() != *contact,
                    "invalid mailbox advertisement target"
                );
            }
        }
        storage::discard_private_temporary(&path, owner, MAX_BYTES)?;
        Ok(Self { path, document })
    }

    pub fn manual_only(&self, contact: NodeId) -> bool {
        self.document.ordering_lost || self.contact_manual_only(contact)
    }

    pub fn contact_manual_only(&self, contact: NodeId) -> bool {
        self.document.manual_only.contains(&contact)
    }

    pub fn require_manual(&mut self, contact: NodeId) -> Result<()> {
        let mut next = self.document.clone();
        next.manual_only.insert(contact);
        self.commit(next)
    }

    pub fn pending(&self) -> BTreeMap<NodeId, (MailboxRelay, Uuid)> {
        self.document.pending.clone()
    }

    pub fn begin_issue(&mut self, contact: NodeId, relay: MailboxRelay, label: Uuid) -> Result<()> {
        let mut next = self.document.clone();
        ensure!(
            next.pending
                .get(&contact)
                .is_none_or(|pending| pending.0 != relay || pending.1 == label),
            "confirm the previous label with the relay first"
        );
        next.pending.insert(contact, (relay, label));
        self.commit(next)
    }

    pub fn forget_pending(&mut self) -> Result<()> {
        if self.document.pending.is_empty() {
            return Ok(());
        }
        let mut next = self.document.clone();
        next.pending.clear();
        self.commit(next)
    }

    pub fn initialize(&mut self) -> Result<()> {
        if !self.path.try_exists()? {
            self.commit(self.document.clone())?;
        }
        Ok(())
    }

    pub fn ordering_lost(&self) -> bool {
        self.document.ordering_lost
    }

    pub fn finish_issue(&mut self, contact: NodeId, label: Uuid) -> Result<()> {
        if self
            .document
            .pending
            .get(&contact)
            .is_some_and(|pending| pending.1 == label)
        {
            let mut next = self.document.clone();
            next.pending.remove(&contact);
            self.commit(next)?;
        }
        Ok(())
    }

    pub fn get(&self, contact: NodeId) -> Option<Advertisement> {
        self.document.records.get(&contact).copied()
    }

    pub fn contacts(&self) -> Vec<NodeId> {
        self.document.records.keys().copied().collect()
    }

    pub fn set(&mut self, contact: NodeId, target: Option<(MailboxRelay, Uuid)>) -> Result<()> {
        if self.document.ordering_lost {
            return Ok(());
        }
        let old = self.get(contact);
        if old.and_then(|record| record.target) == target {
            return Ok(());
        }
        let seq = old
            .map_or(0, |record| record.seq)
            .checked_add(1)
            .context("mailbox sequence exhausted")?;
        self.write(
            contact,
            Advertisement {
                id: Uuid::new_v4(),
                seq,
                target,
                status: Status::Waiting,
            },
        )
    }

    pub fn status(&mut self, contact: NodeId, id: Uuid, status: Status) -> Result<()> {
        if let Some(mut record) = self.get(contact).filter(|entry| entry.id == id) {
            record.status = status;
            self.write(contact, record)?;
        }
        Ok(())
    }

    fn write(&mut self, contact: NodeId, record: Advertisement) -> Result<()> {
        let mut next = self.document.clone();
        next.records.insert(contact, record);
        self.commit(next)
    }

    fn commit(&mut self, next: Document) -> Result<()> {
        ensure!(
            next.records
                .keys()
                .chain(next.pending.keys())
                .chain(next.manual_only.iter())
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                <= crate::node::MAX_CONTACTS,
            "too many mailbox advertisements"
        );
        let bytes = serde_json::to_vec(&next)?;
        storage::write_private_state(&self.path, next.owner, &bytes, MAX_BYTES)?;
        self.document = next;
        Ok(())
    }
}
