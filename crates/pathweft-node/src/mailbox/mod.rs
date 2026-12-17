use crate::storage;
use anyhow::{Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use pathweft_core::{DEFAULT_HOPS, Envelope, Identity, PublicKey, seal_anonymous};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{collections::HashSet, net::SocketAddr, path::PathBuf, time::Duration};
use uuid::Uuid;

pub(crate) mod account;
pub(crate) mod advertisements;
pub(crate) mod client;
pub(crate) mod drops;
pub(crate) mod protocol;
pub(crate) mod routed;
pub(crate) mod store;

pub use client::{ContactLabel, stopped_contact_labels, stopped_queue_label_removal};
pub use drops::DropTarget;
pub use store::{
    DEFAULT_INVITE_LABELS, DEFAULT_INVITE_TTL_MS, MAX_INVITE_LABELS, MAX_INVITE_TTL_MS,
    MIN_INVITE_TTL_MS,
};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// A mailbox with no use for longer than this is removed, with its labels and copies (owner
/// decision D-10, E-22). Use is a pickup, an account request from the mailbox's own key, or
/// creating the account; a sender's deposit is not use.
pub const DEFAULT_IDLE_REMOVAL_MS: u64 = 90 * DAY_MS;
pub const MIN_IDLE_REMOVAL_MS: u64 = DAY_MS;
pub const MAX_IDLE_REMOVAL_MS: u64 = 3650 * DAY_MS;
/// After each relay start, no mailbox is removed as idle until the relay has run this long, so
/// clients get a chance to check in after the relay itself was off (owner decision D-14).
pub const IDLE_REMOVAL_START_GRACE_MS: u64 = 7 * DAY_MS;

pub const DEFAULT_WAIT_MS: u64 = 24 * 60 * 60 * 1000;
pub const MAX_WAIT_MS: u64 = 7 * DEFAULT_WAIT_MS;
const MAX_SEALED_BYTES: usize = 16 * 1024;
const DEPOSIT_DOMAIN: &str = "pathweft/mailbox/copy/v1";
const DIRECT_HOPS: u8 = 2;

pub(crate) fn direct_leg() -> u8 {
    1
}

pub(crate) fn is_direct_leg(hops: &u8) -> bool {
    *hops == direct_leg()
}

pub(crate) fn default_wait() -> u64 {
    DEFAULT_WAIT_MS
}

fn default_idle_removal() -> u64 {
    DEFAULT_IDLE_REMOVAL_MS
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxConfig {
    #[serde(default = "default_wait")]
    pub max_wait_ms: u64,
    #[serde(default)]
    pub trusted_wall_clock: bool,
    /// 0 turns idle removal off. Without a trusted clock only running time counts.
    #[serde(default = "default_idle_removal")]
    pub idle_removal_ms: u64,
}

impl MailboxConfig {
    pub(crate) fn validate(self) -> Result<()> {
        ensure!(
            (1000..=MAX_WAIT_MS).contains(&self.max_wait_ms),
            "mailbox maximum wait must be between one second and seven days"
        );
        ensure!(
            self.idle_removal_ms == 0
                || (MIN_IDLE_REMOVAL_MS..=MAX_IDLE_REMOVAL_MS).contains(&self.idle_removal_ms),
            "mailbox idle_removal_ms must be 0 (off) or between one day and 3650 days"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxRelay {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<SocketAddr>,
    pub public_key: PublicKey,
}

impl MailboxRelay {
    pub fn validate(self, owner: pathweft_core::NodeId) -> Result<()> {
        if let Some(address) = self.address {
            pathweft_core::validate_canonical_socket_addr(address)?;
        }
        ensure!(
            self.public_key.node_id() != owner,
            "mailbox relay must be another node"
        );
        Ok(())
    }
}

/// A provisioned discovery key used only to find and talk to the mailbox relay.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxRoute {
    pub relay_key: PublicKey,
    pub identity: PathBuf,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PickupConfig {
    pub relay: MailboxRelay,
    pub identity: PathBuf,
    pub labels: Vec<Uuid>,
}

impl PickupConfig {
    pub(crate) fn validate(&self, owner: pathweft_core::NodeId) -> Result<()> {
        self.relay.validate(owner)?;
        let labels: HashSet<_> = self.labels.iter().collect();
        ensure!(
            (1..=16).contains(&labels.len())
                && labels.len() == self.labels.len()
                && !self.labels.iter().any(Uuid::is_nil),
            "pickup requires 1..16 distinct non-nil labels"
        );
        Ok(())
    }

    pub(crate) fn load_identity(&self, owner: pathweft_core::NodeId) -> Result<Identity> {
        let identity = storage::load_identity(&self.identity)?;
        ensure!(
            identity.id() != owner && identity.public_key() != self.relay.public_key,
            "pickup requires a separate mailbox identity"
        );
        Ok(identity)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Copy {
    pub id: Uuid,
    pub hops_after_deposit: u8,
    #[serde(with = "encoded_bytes")]
    pub sealed: Vec<u8>,
}

impl Copy {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.is_nil()
                && (1..DEFAULT_HOPS).contains(&self.hops_after_deposit)
                && (48..=MAX_SEALED_BYTES).contains(&self.sealed.len()),
            "invalid mailbox copy"
        );
        Ok(())
    }

    pub fn open(
        &self,
        recipient: &Identity,
        label: Uuid,
        deposit_hops: u8,
        pickup_hops: u8,
    ) -> Result<Envelope> {
        self.validate()?;
        let raw = recipient.open_anonymous(&self.sealed)?;
        let (domain, sealed_label, id, mut packet): (String, Uuid, Uuid, Envelope) =
            serde_json::from_slice(&raw)?;
        ensure!(
            domain == DEPOSIT_DOMAIN
                && label == sealed_label
                && self.id == id
                && packet.remaining_hops == self.hops_after_deposit + 1,
            "mailbox copy does not match its sealed metadata"
        );
        ensure!(
            deposit_hops > 0 && pickup_hops > 0,
            "mailbox copy did not traverse both legs"
        );
        packet.remaining_hops = packet
            .remaining_hops
            .checked_sub(deposit_hops.saturating_add(pickup_hops))
            .ok_or_else(|| anyhow::anyhow!("mailbox hop budget exhausted"))?;
        Ok(packet)
    }
}

/// Fuzzing only: anyone can seal anything to a mailbox key, so after `open_anonymous` the bytes of
/// a copy are the depositor's choice. Runs `Copy::open` on them.
#[cfg(fuzzing)]
pub(crate) fn fuzz_copy(recipient: &Identity, label: Uuid, raw: &[u8]) {
    if let Ok(sealed) = seal_anonymous(recipient.public_key(), raw) {
        let copy = Copy {
            id: Uuid::from_u128(7),
            hops_after_deposit: 3,
            sealed,
        };
        let _ = copy.open(recipient, label, 1, 1);
    }
}

/// Fuzzing only: the plaintext of a real copy, as `fuzz_copy` expects it.
#[cfg(fuzzing)]
pub(crate) fn fuzz_copy_seed(sender: &Identity, recipient: PublicKey, label: Uuid) -> Vec<u8> {
    let mut packet = sender
        .seal(
            recipient,
            pathweft_core::Payload::Text {
                text: "hello".into(),
            },
        )
        .unwrap();
    packet.remaining_hops = 4;
    serde_json::to_vec(&(DEPOSIT_DOMAIN, label, Uuid::from_u128(7), packet)).unwrap()
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Deposit {
    pub relay: MailboxRelay,
    pub label: Uuid,
    pub copy: Copy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<DepositResult>,
}

impl Deposit {
    pub fn new(
        relay: MailboxRelay,
        label: Uuid,
        key: PublicKey,
        packet: &Envelope,
    ) -> Result<Self> {
        ensure!(!label.is_nil(), "mailbox label must not be nil");
        ensure!(
            packet.remaining_hops >= DIRECT_HOPS,
            "mailbox requires two available hops"
        );
        relay.validate(packet.source)?;
        let id = Uuid::new_v4();
        let sealed = seal_anonymous(
            key,
            &serde_json::to_vec(&(DEPOSIT_DOMAIN, label, id, packet))?,
        )?;
        let copy = Copy {
            id,
            hops_after_deposit: packet.remaining_hops - 1,
            sealed,
        };
        copy.validate()?;
        Ok(Self {
            relay,
            label,
            copy,
            result: None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DepositResult {
    Stored,
    Retired,
    Full,
}

pub(crate) fn pickup_delay(consecutive_failures: u32, page_received: bool) -> Duration {
    let ms = match consecutive_failures {
        0 if page_received => 250,
        0 => 2000,
        failures => (2000_u64 << failures.min(4)).min(30_000),
    };
    Duration::from_millis(ms)
}

mod encoded_bytes {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        STANDARD.decode(&encoded).map_err(de::Error::custom)
    }
}

/// Whether this identity keeps state that is not created before its two ordering files exist
/// (E-33 review). A running node writes the ordering files in `State::new` before it can create
/// any of these. A host that writes one while the node is stopped calls
/// [`stopped_prepare_ordering`] first (the Android bridge blocks a contact with the network off;
/// E-68). So a missing ordering file beside one of these was lost, or rolled back to a time
/// before it existed. One exception is known: a process killed after the first save of the drops
/// file and before that of the advertisements file, then a block while stopped (see
/// [`stopped_prepare_ordering`]).
fn ordering_siblings_exist(control: &std::path::Path) -> Result<bool> {
    for suffix in [
        ".sessions",
        ".outbox.json",
        ".mailbox-client.json",
        ".blocks.json",
    ] {
        if state_exists(&crate::storage::state_path(control, suffix)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn state_exists(path: &std::path::Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Call before writing node state while the node is stopped (E-68). If this identity has no
/// ordering file and none of the files `ordering_siblings_exist` looks for, its node never
/// started (or kept nothing at all, which looks the same). The two ordering files are then
/// created empty, as the node's first start would create them, so the state written next is not
/// taken for lost ordering state at that start. In every other case nothing is written and the
/// next start judges the files as it always did. Returns whether the files were created.
///
/// A leftover temporary copy of an ordering file comes from a first save cut off by a crash; the
/// stores ignore and delete it when they open, so it does not stop this (review of E-68). A
/// process killed after the first save of the drops file and before that of the advertisements
/// file leaves the drops file alone: then nothing is created here, and a block made next while
/// stopped makes the next start take the advertisements file for lost (manual-only for sending).
/// That needs a kill within milliseconds of the very first start or block, and it cannot be
/// told apart from a lost advertisements file, so it stays.
pub fn stopped_prepare_ordering(
    control: &std::path::Path,
    owner: pathweft_core::NodeId,
) -> Result<bool> {
    let drops_path = crate::storage::state_path(control, ".mailbox-drops.json")?;
    let advertisements_path = crate::storage::state_path(control, ".mailbox-advertisements.json")?;
    for path in [&drops_path, &advertisements_path] {
        if state_exists(path)? {
            return Ok(false);
        }
    }
    if ordering_siblings_exist(control)? {
        return Ok(false);
    }
    let created = (|| -> Result<()> {
        drops::DropStore::open(control, owner)?.initialize()?;
        advertisements::Advertisements::open(control, owner)?.initialize()
    })();
    if let Err(error) = created {
        // All or nothing when a save fails: with one file left, a retry would skip this and the
        // next start would take the other for lost. Neither existed before this call (both have
        // the same limit). A process killed between the two saves is the case described above.
        for path in [&advertisements_path, &drops_path] {
            let _ = crate::storage::remove_private_state(path, owner, drops::MAX_DROPS_FILE_BYTES);
        }
        return Err(error);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn new_control() -> (Dir, PathBuf) {
        let dir = Dir(std::env::temp_dir().join(format!("pw-ordering-{}", Uuid::new_v4())));
        storage::private_directory(&dir.0).unwrap();
        let control = dir.0.join("c.sock");
        (dir, control)
    }

    fn ordering_paths(control: &std::path::Path) -> [PathBuf; 2] {
        [".mailbox-drops.json", ".mailbox-advertisements.json"]
            .map(|suffix| storage::state_path(control, suffix).unwrap())
    }

    #[test]
    fn stopped_prepare_ordering_creates_both_files_only_where_no_node_ever_ran() {
        let owner = Identity::generate().unwrap().id();
        let (_dir, control) = new_control();
        assert!(stopped_prepare_ordering(&control, owner).unwrap());
        assert!(
            !drops::DropStore::open(&control, owner)
                .unwrap()
                .ordering_lost()
        );
        assert!(
            !advertisements::Advertisements::open(&control, owner)
                .unwrap()
                .ordering_lost()
        );
        let saved = ordering_paths(&control).map(|path| fs::read(path).unwrap());
        assert!(!stopped_prepare_ordering(&control, owner).unwrap());
        assert_eq!(
            ordering_paths(&control).map(|path| fs::read(path).unwrap()),
            saved
        );

        // A file that counts, or one ordering file: nothing is written, and the next start judges
        // what it finds as before.
        let [drops_path, advertisements_path] = ordering_paths(&control);
        let mut found = [
            ".sessions",
            ".outbox.json",
            ".mailbox-client.json",
            ".blocks.json",
        ]
        .map(|suffix| storage::state_path(&control, suffix).unwrap())
        .to_vec();
        found.extend([drops_path.clone(), advertisements_path.clone()]);
        for existing in found {
            let (dir, control) = new_control();
            let existing = dir.0.join(existing.file_name().unwrap());
            fs::write(&existing, b"{}").unwrap();
            assert!(
                !stopped_prepare_ordering(&control, owner).unwrap(),
                "{}",
                existing.display()
            );
            for path in ordering_paths(&control) {
                assert!(path == existing || !path.exists(), "{}", path.display());
            }
        }

        // A leftover temporary copy of an ordering file comes from a first save cut off by a
        // crash. It does not stop the files being created (review of E-68): the stores ignore
        // it when they open, and nothing is taken for lost.
        for leftover in [
            storage::temporary_path(&drops_path, owner),
            storage::temporary_path(&advertisements_path, owner),
        ] {
            let (dir, control) = new_control();
            let leftover = dir.0.join(leftover.file_name().unwrap());
            // Private, as the storage layer writes it.
            {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&leftover)
                    .unwrap();
                file.write_all(b"{\"version\":").unwrap();
            }
            assert!(
                stopped_prepare_ordering(&control, owner).unwrap(),
                "{}",
                leftover.display()
            );
            assert!(ordering_paths(&control).iter().all(|path| path.exists()));
            assert!(
                !drops::DropStore::open(&control, owner)
                    .unwrap()
                    .ordering_lost()
            );
            assert!(
                !advertisements::Advertisements::open(&control, owner)
                    .unwrap()
                    .ordering_lost()
            );
        }
    }

    #[test]
    fn stopped_prepare_ordering_leaves_no_file_when_one_cannot_be_saved() {
        let owner = Identity::generate().unwrap().id();
        let (_dir, control) = new_control();
        let [drops_path, advertisements_path] = ordering_paths(&control);
        // The second file is renamed into place, then its folder sync fails.
        storage::fail_after_rename::arm(&advertisements_path);
        let failed = stopped_prepare_ordering(&control, owner);
        storage::fail_after_rename::disarm(&advertisements_path);
        assert!(failed.is_err());
        assert!(!drops_path.exists() && !advertisements_path.exists());
        assert!(stopped_prepare_ordering(&control, owner).unwrap());
        assert!(drops_path.exists() && advertisements_path.exists());
    }
}
