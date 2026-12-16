//! Durable per-node personal block list (PENDING E-14).

use crate::storage;
use anyhow::{Result, ensure};
use pathweft_core::NodeId;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

const BLOCKS_VERSION: u8 = 1;
const MAX_BLOCKS_FILE_BYTES: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockListFile {
    version: u8,
    owner: NodeId,
    blocked: Vec<NodeId>,
}

/// Persistent set of blocked contact node IDs stored beside the node's control socket.
pub struct BlockList {
    path: PathBuf,
    owner: NodeId,
    blocked: HashSet<NodeId>,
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
                owner,
                blocked: HashSet::new(),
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
        Ok(Self {
            path,
            owner,
            blocked,
            max_blocked,
        })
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

        // Wrong version.
        let bad_version = serde_json::to_vec(&serde_json::json!({
            "version": 2,
            "owner": owner,
            "blocked": []
        }))
        .unwrap();
        write_raw(&bad_version);
        assert!(BlockList::open(&control, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), bad_version);

        // Wrong owner (must report older identity and preserve bytes).
        let wrong_owner = serde_json::to_vec(&serde_json::json!({
            "version": 1,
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
            "version": 1,
            "owner": owner,
            "blocked": [peer, peer]
        }))
        .unwrap();
        write_raw(&dup);
        assert!(BlockList::open(&control, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), dup);

        // Own ID in file.
        let self_in_file = serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "owner": owner,
            "blocked": [owner]
        }))
        .unwrap();
        write_raw(&self_in_file);
        assert!(BlockList::open(&control, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), self_in_file);

        // Valid file with overly permissive mode 0644.
        let valid = serde_json::to_vec(&serde_json::json!({
            "version": 1,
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
}
