//! Durable per-node personal block list (PENDING E-14).

use crate::storage;
use anyhow::{Result, ensure};
use pathweft_core::NodeId;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

const BLOCKS_VERSION: u8 = storage::version::BLOCKS;
const MAX_BLOCKS_FILE_BYTES: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockListFile {
    version: u8,
    owner: NodeId,
    blocked: Vec<NodeId>,
}

/// Blocks verified to have no internet binding, kept in a file of its own so an older build,
/// which rejects unknown fields in the block list, still reads the block list (review E-82 M).
/// Missing, unreadable or stale entries only make unblock consult the internet store again.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalOnlyFile {
    owner: NodeId,
    local_only: Vec<NodeId>,
}

/// Persistent set of blocked contact node IDs stored beside the node's control socket.
pub struct BlockList {
    path: PathBuf,
    local_path: PathBuf,
    owner: NodeId,
    blocked: HashSet<NodeId>,
    local_only: HashSet<NodeId>,
    max_blocked: usize,
}

impl BlockList {
    /// Open or prepare the durable block list for `control` and `owner`.
    pub fn open(control: &Path, owner: NodeId) -> Result<Self> {
        Self::open_with_limit(control, owner, crate::node::MAX_CONTACTS)
    }

    pub(crate) fn open_with_limit(
        control: &Path,
        owner: NodeId,
        max_blocked: usize,
    ) -> Result<Self> {
        let path = storage::state_path(control, ".blocks.json")?;
        let local_path = storage::state_path(control, ".blocks-local.json")?;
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
                local_path,
                owner,
                blocked: HashSet::new(),
                local_only: HashSet::new(),
                max_blocked,
            });
        }
        let mut blocked = HashSet::new();
        if let Some(file) =
            storage::read_private_json::<BlockListFile>(&path, MAX_BLOCKS_FILE_BYTES)?
        {
            ensure!(
                file.version == BLOCKS_VERSION,
                "unsupported block list file version"
            );
            ensure!(file.owner == owner, "{}", storage::OLDER_IDENTITY);
            ensure!(
                file.blocked.len() <= max_blocked,
                "too many blocked contacts"
            );
            for contact in file.blocked {
                ensure!(contact != owner, "own id in block list");
                ensure!(blocked.insert(contact), "duplicate blocked contact");
            }
        }
        storage::discard_private_temporary(&path, owner, MAX_BLOCKS_FILE_BYTES)?;
        let _ = storage::discard_private_temporary(&local_path, owner, MAX_BLOCKS_FILE_BYTES);
        let local_only =
            storage::read_private_json::<LocalOnlyFile>(&local_path, MAX_BLOCKS_FILE_BYTES)
                .ok()
                .flatten()
                .filter(|file| file.owner == owner)
                .map(|file| {
                    file.local_only
                        .into_iter()
                        .filter(|id| blocked.contains(id))
                        .collect()
                })
                .unwrap_or_default();
        Ok(Self {
            path,
            local_path,
            owner,
            blocked,
            local_only,
            max_blocked,
        })
    }

    /// Only a successful store check after saving the block can establish this.
    /// Older or interrupted blocks must still reconcile before unblocking.
    pub fn is_local_only(&self, contact: NodeId) -> bool {
        self.local_only.contains(&contact)
    }

    pub fn mark_local_only(&mut self, contact: NodeId) -> Result<()> {
        if self.contains(&contact)
            && self.local_only.insert(contact)
            && let Err(e) = self.write_local()
        {
            self.local_only.remove(&contact);
            return Err(e);
        }
        Ok(())
    }

    /// The internet store knows `contact` after all: unblock must consult it again.
    pub fn clear_local_only(&mut self, contact: NodeId) -> Result<()> {
        if self.local_only.remove(&contact) {
            self.write_local()?;
        }
        Ok(())
    }

    fn write_local(&self) -> Result<()> {
        let mut local_only: Vec<NodeId> = self
            .local_only
            .iter()
            .copied()
            .filter(|id| self.blocked.contains(id))
            .collect();
        local_only.sort();
        let bytes = serde_json::to_vec(&LocalOnlyFile {
            owner: self.owner,
            local_only,
        })?;
        storage::write_private_state(&self.local_path, self.owner, &bytes, MAX_BLOCKS_FILE_BYTES)
    }

    /// Return true when `contact` is currently blocked.
    pub fn contains(&self, contact: &NodeId) -> bool {
        self.blocked.contains(contact)
    }

    /// Return all blocked node IDs sorted in ascending order.
    pub fn list(&self) -> Vec<NodeId> {
        let mut list: Vec<NodeId> = self.blocked.iter().copied().collect();
        list.sort();
        list
    }

    /// Persist `contact` in the block list; returns `true` if newly added, `false` if already present.
    pub fn block(&mut self, contact: NodeId) -> Result<bool> {
        ensure!(contact != self.owner, "cannot block your own identity");
        if self.blocked.contains(&contact) {
            return Ok(false);
        }
        ensure!(
            self.blocked.len() < self.max_blocked,
            "too many blocked contacts"
        );
        let mut next = self.blocked.clone();
        next.insert(contact);
        self.write_set(&next)?;
        self.blocked = next;
        Ok(true)
    }

    /// Remove `contact` from the block list; returns `true` if removed, `false` if absent.
    pub fn unblock(&mut self, contact: NodeId) -> Result<bool> {
        ensure!(contact != self.owner, "cannot unblock your own identity");
        if !self.blocked.contains(&contact) {
            return Ok(false);
        }
        let mut next = self.blocked.clone();
        next.remove(&contact);
        self.write_set(&next)?;
        self.blocked = next;
        // A stale entry left by a failed write is ignored on the next open (not blocked).
        if self.local_only.remove(&contact) {
            let _ = self.write_local();
        }
        Ok(true)
    }

    fn write_set(&self, next: &HashSet<NodeId>) -> Result<()> {
        let mut blocked: Vec<NodeId> = next.iter().copied().collect();
        blocked.sort();
        let bytes = serde_json::to_vec(&BlockListFile {
            version: BLOCKS_VERSION,
            owner: self.owner,
            blocked,
        })?;
        storage::write_private_state(&self.path, self.owner, &bytes, MAX_BLOCKS_FILE_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::Identity;
    use std::{fs, io::Write, os::unix::fs::PermissionsExt};
    use uuid::Uuid;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let path = PathBuf::from(format!("/tmp/pw-blocks-{}", Uuid::new_v4().simple()));
            storage::private_directory(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn round_trip_block_unblock_permissions_and_idempotency() {
        let dir = Dir::new();
        let control = dir.0.join("control.sock");
        let blocks_path = dir.0.join("control.sock.blocks.json");
        let owner = Identity::generate().unwrap().id();
        let a = Identity::generate().unwrap().id();
        let b = Identity::generate().unwrap().id();

        let mut list = BlockList::open(&control, owner).unwrap();
        assert!(!blocks_path.exists(), "open does not create an empty file");
        assert!(list.list().is_empty());

        assert!(list.block(b).unwrap());
        assert!(!list.block(b).unwrap(), "blocking twice is idempotent");
        assert!(list.block(a).unwrap());
        assert!(list.contains(&a));
        assert!(list.contains(&b));

        assert_eq!(
            fs::metadata(&blocks_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let mut expected = vec![a, b];
        expected.sort();
        assert_eq!(list.list(), expected);

        let mut reopened = BlockList::open(&control, owner).unwrap();
        assert_eq!(reopened.list(), expected);
        assert!(reopened.contains(&a));
        assert!(reopened.contains(&b));

        assert!(reopened.unblock(a).unwrap());
        assert!(!reopened.unblock(a).unwrap(), "unblocking absent is false");
        assert_eq!(reopened.list(), vec![b]);

        let final_open = BlockList::open(&control, owner).unwrap();
        assert_eq!(final_open.list(), vec![b]);
    }

    #[test]
    fn refuses_own_id_and_capacity_overflow() {
        let dir = Dir::new();
        let control = dir.0.join("control.sock");
        let owner = Identity::generate().unwrap().id();
        let a = Identity::generate().unwrap().id();
        let b = Identity::generate().unwrap().id();
        let c = Identity::generate().unwrap().id();

        let mut list = BlockList::open_with_limit(&control, owner, 2).unwrap();
        assert!(list.block(owner).is_err());
        assert!(list.unblock(owner).is_err());
        assert!(list.block(a).unwrap());
        assert!(list.block(b).unwrap());
        assert!(list.block(c).is_err());
        assert_eq!(list.list().len(), 2);

        // Unblocking frees a slot.
        assert!(list.unblock(a).unwrap());
        assert!(list.block(c).unwrap());
        assert!(!list.contains(&a));
        assert!(list.contains(&b));
        assert!(list.contains(&c));

        // Lower limit on load refuses oversized existing file without modifying it.
        let path = dir.0.join("control.sock.blocks.json");
        let raw = fs::read(&path).unwrap();
        assert!(BlockList::open_with_limit(&control, owner, 1).is_err());
        assert_eq!(fs::read(&path).unwrap(), raw);
    }

    #[test]
    fn rejects_corrupt_wrong_owner_version_duplicates_permissions_symlink_and_oversized() {
        let dir = Dir::new();
        let control = dir.0.join("control.sock");
        let path = dir.0.join("control.sock.blocks.json");
        let owner = Identity::generate().unwrap().id();
        let other = Identity::generate().unwrap().id();
        let peer = Identity::generate().unwrap().id();

        let write_raw = |bytes: &[u8]| {
            let _ = fs::remove_file(&path);
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            f.write_all(bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };

        // Corrupt JSON.
        write_raw(b"{not-json");
        assert!(BlockList::open(&control, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{not-json");

        // Another version is refused and preserved untouched.
        let other_version = serde_json::to_vec(&serde_json::json!({
            "version": 99,
            "owner": owner,
            "blocked": []
        }))
        .unwrap();
        write_raw(&other_version);
        assert!(BlockList::open(&control, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), other_version);

        // Wrong owner (must report older identity and preserve bytes).
        let wrong_owner = serde_json::to_vec(&serde_json::json!({
            "version": 2,
            "owner": other,
            "blocked": [peer]
        }))
        .unwrap();
        write_raw(&wrong_owner);
        let err = BlockList::open(&control, owner).err().unwrap().to_string();
        assert!(err.contains("belongs to an older identity"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), wrong_owner);

        // Duplicate entries.
        let dup = serde_json::to_vec(&serde_json::json!({
            "version": 2,
            "owner": owner,
            "blocked": [peer, peer]
        }))
        .unwrap();
        write_raw(&dup);
        assert!(BlockList::open(&control, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), dup);

        // Own ID in file.
        let self_in_file = serde_json::to_vec(&serde_json::json!({
            "version": 2,
            "owner": owner,
            "blocked": [owner]
        }))
        .unwrap();
        write_raw(&self_in_file);
        assert!(BlockList::open(&control, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), self_in_file);

        // Valid file with overly permissive mode 0644.
        let valid = serde_json::to_vec(&serde_json::json!({
            "version": 2,
            "owner": owner,
            "blocked": [peer]
        }))
        .unwrap();
        write_raw(&valid);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(BlockList::open(&control, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), valid);

        // Oversized file.
        let oversized = vec![b' '; MAX_BLOCKS_FILE_BYTES + 1];
        write_raw(&oversized);
        assert!(BlockList::open(&control, owner).is_err());
        assert_eq!(fs::read(&path).unwrap().len(), MAX_BLOCKS_FILE_BYTES + 1);

        // Symlink.
        let real = dir.0.join("real.json");
        fs::write(&real, &valid).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert!(BlockList::open(&control, owner).is_err());
        assert_eq!(fs::read(&real).unwrap(), valid);
    }

    #[test]
    fn local_only_lives_beside_the_block_list_and_is_lenient() {
        let dir = Dir::new();
        let control = dir.0.join("control.sock");
        let owner = Identity::generate().unwrap().id();
        let (a, b) = (
            Identity::generate().unwrap().id(),
            Identity::generate().unwrap().id(),
        );
        let mut list = BlockList::open(&control, owner).unwrap();
        list.block(a).unwrap();
        list.block(b).unwrap();
        list.mark_local_only(a).unwrap();
        // An older build rejects unknown fields: the block list keeps its old shape.
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.0.join("control.sock.blocks.json")).unwrap())
                .unwrap();
        assert_eq!(raw.as_object().unwrap().len(), 3);
        let reopened = BlockList::open(&control, owner).unwrap();
        assert!(reopened.is_local_only(a) && !reopened.is_local_only(b));

        let mut list = reopened;
        list.mark_local_only(b).unwrap();
        list.clear_local_only(b).unwrap();
        list.unblock(a).unwrap();
        let reopened = BlockList::open(&control, owner).unwrap();
        assert!(!reopened.is_local_only(a) && !reopened.is_local_only(b));

        // Unreadable or stale side file: the block list still opens, with no local-only entries.
        let local = dir.0.join("control.sock.blocks-local.json");
        fs::write(&local, b"not json").unwrap();
        let reopened = BlockList::open(&control, owner).unwrap();
        assert!(reopened.contains(&b) && !reopened.is_local_only(b));
        let stale = serde_json::to_vec(&LocalOnlyFile {
            owner,
            local_only: vec![a],
        })
        .unwrap();
        storage::write_private_state(&local, owner, &stale, MAX_BLOCKS_FILE_BYTES).unwrap();
        assert!(!BlockList::open(&control, owner).unwrap().is_local_only(a));
    }
}
