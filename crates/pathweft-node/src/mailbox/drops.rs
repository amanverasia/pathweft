//! Where each contact's mail is left when they cannot be reached directly (mapping M2).
//!
//! Each entry names a contact, the relay mailbox that contact gave us and the deposit label they
//! gave us for it. The node uses it by itself when a saved send cannot be delivered directly
//! (E-16 follow-up, 4 Dec 2026), so apps never see a relay address or a label. The owner
//! can give a manual target, or a pinned contact can send a signed update.

use super::MailboxRelay;
use crate::{sessions::Label, storage};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD as BASE64};
use pathweft_core::{NodeId, PublicKey, VerifiedContactMailbox};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const DROPS_VERSION: u8 = 3;
/// The same bound applies to both legacy and compact documents.
pub(super) const MAX_DROPS_FILE_BYTES: usize = 128 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DropTarget {
    pub contact: NodeId,
    pub relay: MailboxRelay,
    pub label: Uuid,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DropsFile {
    version: u8,
    owner: NodeId,
    drops: Vec<DropTarget>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    learned: BTreeMap<NodeId, Learned>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    suppressed: Vec<NodeId>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Learned {
    seq: u64,
    digest: String,
    id: Uuid,
    target: Option<(MailboxRelay, Uuid)>,
    secure_envelope: Option<Uuid>,
    #[serde(skip)]
    secure_label: Option<Label>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompactFile {
    version: u8,
    owner: NodeId,
    ordering_lost: bool,
    records: Vec<CompactContact>,
}

#[derive(Serialize, Deserialize)]
struct CompactContact(NodeId, Option<String>, Option<CompactLearned>, bool);

#[derive(Serialize, Deserialize)]
struct CompactLearned(u64, String, String, Option<String>, Option<String>);

// Base64 of the relay key, deposit UUID, and optional IP octets and big-endian port. IPv6 also stores its flow information.
// The remaining length distinguishes an absent address, IPv4 and IPv6.
fn encode_target(relay: MailboxRelay, label: Uuid) -> String {
    let mut data = Vec::new();
    data.extend_from_slice(&relay.public_key.to_bytes());
    data.extend_from_slice(label.as_bytes());
    match relay.address {
        None => {}
        Some(SocketAddr::V4(address)) => {
            data.extend_from_slice(&address.ip().octets());
            data.extend_from_slice(&address.port().to_be_bytes());
        }
        Some(SocketAddr::V6(address)) => {
            data.extend_from_slice(&address.ip().octets());
            data.extend_from_slice(&address.port().to_be_bytes());
            data.extend_from_slice(&address.flowinfo().to_be_bytes());
        }
    }
    BASE64.encode(data)
}

fn decode_target(encoded: &str) -> Result<(MailboxRelay, Uuid)> {
    let data = BASE64.decode(encoded)?;
    let (key, rest) = data
        .split_first_chunk::<64>()
        .context("missing relay key")?;
    let (label, address) = rest
        .split_first_chunk::<16>()
        .context("missing deposit label")?;
    let address = match address {
        [] => None,
        [a, b, c, d, high, low] => Some(SocketAddr::new(
            Ipv4Addr::new(*a, *b, *c, *d).into(),
            u16::from_be_bytes([*high, *low]),
        )),
        [ip @ .., high, low, a, b, c, d] if ip.len() == 16 => {
            Some(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(<[u8; 16]>::try_from(ip)?),
                u16::from_be_bytes([*high, *low]),
                u32::from_be_bytes([*a, *b, *c, *d]),
                0,
            )))
        }
        _ => anyhow::bail!("invalid saved mailbox address"),
    };
    Ok((
        MailboxRelay {
            public_key: PublicKey::from_bytes(key)?,
            address,
        },
        Uuid::from_bytes(*label),
    ))
}

impl CompactLearned {
    fn encode(record: &Learned) -> Result<Self> {
        let secure = if let Some(label) = record.secure_label {
            let mut bytes = label.ratchet_pub.to_vec();
            bytes.extend_from_slice(&label.n.to_be_bytes());
            Some(BASE64.encode(bytes))
        } else {
            // An older file knew the transport ID only. Preserve the secure receipt requirement.
            record.secure_envelope.map(|_| String::new())
        };
        Ok(Self(
            record.seq,
            BASE64.encode(hex::decode(&record.digest)?),
            BASE64.encode(record.id.as_bytes()),
            record
                .target
                .map(|(relay, label)| encode_target(relay, label)),
            secure,
        ))
    }

    fn decode(self) -> Result<Learned> {
        let id = Uuid::from_slice(&BASE64.decode(self.2)?)?;
        let (secure_label, secure_envelope) = match self.4.as_deref() {
            None => (None, None),
            Some("") => (None, Some(id)),
            Some(encoded) => {
                let bytes = BASE64.decode(encoded)?;
                let (key, number) = bytes
                    .split_first_chunk::<32>()
                    .context("missing ratchet key")?;
                (
                    Some(Label {
                        ratchet_pub: *key,
                        n: u32::from_be_bytes(number.try_into()?),
                    }),
                    None,
                )
            }
        };
        Ok(Learned {
            seq: self.0,
            digest: hex::encode(BASE64.decode(self.1)?),
            id,
            target: self.3.as_deref().map(decode_target).transpose()?,
            secure_envelope,
            secure_label,
        })
    }
}

/// The durable contact-to-(relay, label) list (`<control_socket>.mailbox-drops.json`).
pub(crate) struct DropStore {
    path: PathBuf,
    owner: NodeId,
    drops: Vec<DropTarget>,
    max_drops: usize,
    ordering_lost: bool,
    learned: BTreeMap<NodeId, Learned>,
    suppressed: Vec<NodeId>,
}

impl DropStore {
    pub fn open(control: &Path, owner: NodeId) -> Result<Self> {
        Self::open_with_limit(control, owner, crate::node::MAX_CONTACTS)
    }

    pub fn open_with_limit(control: &Path, owner: NodeId, max_drops: usize) -> Result<Self> {
        let path = storage::state_path(control, ".mailbox-drops.json")?;
        let tmp = storage::temporary_path(&path, owner);
        let not_found = |p: &Path| {
            matches!(
                std::fs::symlink_metadata(p),
                Err(ref err) if err.kind() == std::io::ErrorKind::NotFound
            )
        };
        let stored = if not_found(&path) && not_found(&tmp) {
            None
        } else {
            storage::read_private_json::<serde_json::Value>(&path, MAX_DROPS_FILE_BYTES)?
        };
        let mut ordering_lost = stored.is_none() && super::ordering_siblings_exist(control)?;
        let mut drops = Vec::new();
        let mut learned = BTreeMap::new();
        let mut suppressed = Vec::new();
        if let Some(raw) = stored {
            let file: DropsFile = if raw["version"].as_u64() == Some(u64::from(DROPS_VERSION)) {
                let file: CompactFile = serde_json::from_value(raw)?;
                ordering_lost = file.ordering_lost;
                let mut unpacked = DropsFile {
                    version: file.version,
                    owner: file.owner,
                    drops: vec![],
                    learned: BTreeMap::new(),
                    suppressed: vec![],
                };
                let mut seen = std::collections::BTreeSet::new();
                for CompactContact(contact, manual, record, paused) in file.records {
                    ensure!(seen.insert(contact), "duplicate mailbox drop-off contact");
                    if let Some(manual) = manual {
                        let (relay, label) = decode_target(&manual)?;
                        unpacked.drops.push(DropTarget {
                            contact,
                            relay,
                            label,
                        });
                    }
                    if let Some(record) = record {
                        unpacked.learned.insert(contact, record.decode()?);
                    }
                    if paused {
                        unpacked.suppressed.push(contact);
                    }
                }
                unpacked
            } else {
                let file: DropsFile = serde_json::from_value(raw)?;
                ensure!(
                    file.version == 2
                        || (file.version == 1
                            && file.learned.is_empty()
                            && file.suppressed.is_empty()),
                    "unsupported mailbox drop-off file version"
                );
                file
            };
            ensure!(file.owner == owner, "{}", storage::OLDER_IDENTITY);
            Self::check_capacity(max_drops, &file.drops, &file.learned, &file.suppressed)?;
            for (contact, record) in &file.learned {
                ensure!(
                    *contact != owner
                        && !record.id.is_nil()
                        && record.digest.len() == 64
                        && record.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                        && record.secure_envelope.is_none_or(|id| !id.is_nil()),
                    "invalid learned mailbox ordering record"
                );
                if let Some((relay, label)) = record.target {
                    Self::check(
                        &DropTarget {
                            contact: *contact,
                            relay,
                            label,
                        },
                        owner,
                    )?;
                    ensure!(
                        relay.public_key.node_id() != *contact,
                        "invalid learned mailbox relay"
                    );
                }
            }
            ensure!(
                !file.suppressed.contains(&owner),
                "cannot suppress own mailbox"
            );
            learned = file.learned;
            suppressed = file.suppressed;
            for target in file.drops {
                Self::check(&target, owner)?;
                ensure!(
                    !drops
                        .iter()
                        .any(|known: &DropTarget| known.contact == target.contact),
                    "duplicate mailbox drop-off contact"
                );
                drops.push(target);
            }
        }
        storage::discard_private_temporary(&path, owner, MAX_DROPS_FILE_BYTES)?;
        Ok(Self {
            path,
            owner,
            drops,
            max_drops,
            ordering_lost,
            learned,
            suppressed,
        })
    }

    fn check(target: &DropTarget, owner: NodeId) -> Result<()> {
        ensure!(
            target.contact != owner && !target.label.is_nil(),
            "invalid mailbox drop-off"
        );
        target.relay.validate(owner)
    }

    pub fn initialize(&mut self) -> Result<()> {
        if !self.path.try_exists()? {
            self.commit(
                self.drops.clone(),
                self.learned.clone(),
                self.suppressed.clone(),
            )?;
        }
        Ok(())
    }

    pub fn ordering_lost(&self) -> bool {
        self.ordering_lost
    }

    #[cfg(test)]
    pub fn accept(
        &mut self,
        contact: NodeId,
        update: VerifiedContactMailbox,
        secure_label: Option<Label>,
    ) -> Result<bool> {
        self.accept_if(contact, update, secure_label, || Some(()))
    }

    pub fn accept_if<G>(
        &mut self,
        contact: NodeId,
        update: VerifiedContactMailbox,
        secure_label: Option<Label>,
        commit_guard: impl FnOnce() -> Option<G>,
    ) -> Result<bool> {
        if self.ordering_lost {
            return Ok(false);
        }
        let digest = hex::encode(update.digest);
        if let Some(previous) = self.learned.get(&contact) {
            if update.seq < previous.seq
                || (update.seq == previous.seq && digest != previous.digest)
            {
                return Ok(false);
            }
            if update.seq == previous.seq
                && (secure_label.is_none() || previous.secure_label == secure_label)
            {
                return Ok(commit_guard().is_some());
            }
        }
        let mut learned = self.learned.clone();
        learned.insert(
            contact,
            Learned {
                seq: update.seq,
                digest,
                id: update.id,
                secure_envelope: None,
                secure_label,
                target: update.target.map(|(public_key, address, label)| {
                    (
                        MailboxRelay {
                            public_key,
                            address,
                        },
                        label,
                    )
                }),
            },
        );
        self.commit_if(
            self.drops.clone(),
            learned,
            self.suppressed.clone(),
            commit_guard,
        )
    }

    pub fn receipt(&self, contact: NodeId, id: Uuid) -> Option<bool> {
        self.learned
            .get(&contact)
            .filter(|record| record.id == id)
            .map(|record| record.secure_label.is_some() || record.secure_envelope.is_some())
    }

    pub fn duplicate(&self, contact: NodeId, label: &Label) -> Option<Uuid> {
        self.learned
            .get(&contact)
            .filter(|record| record.secure_label.as_ref() == Some(label))
            .map(|record| record.id)
    }

    /// Whether `contact` currently has a learned set target saved (even when a manual target or
    /// suppression stops it from being used).
    pub fn has_learned_target(&self, contact: &NodeId) -> bool {
        self.learned
            .get(contact)
            .is_some_and(|record| record.target.is_some())
    }

    pub fn source(&self, contact: &NodeId) -> &'static str {
        if self.drops.iter().any(|target| target.contact == *contact) {
            "manual"
        } else if self.suppressed.contains(contact) {
            "suppressed"
        } else if let Some(record) = self.learned.get(contact) {
            if record.target.is_some() {
                "learned"
            } else {
                "withdrawn"
            }
        } else {
            "unset"
        }
    }

    pub fn get(&self, contact: &NodeId) -> Option<DropTarget> {
        self.drops
            .iter()
            .find(|target| target.contact == *contact)
            .copied()
            .or_else(|| {
                if self.ordering_lost || self.suppressed.contains(contact) {
                    return None;
                }
                let (relay, label) = self.learned.get(contact)?.target?;
                Some(DropTarget {
                    contact: *contact,
                    relay,
                    label,
                })
            })
    }

    pub fn contacts(&self) -> Vec<NodeId> {
        self.drops
            .iter()
            .map(|target| target.contact)
            .chain(self.learned.keys().copied())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn list(&self) -> Vec<DropTarget> {
        self.drops.clone()
    }

    /// Set (or replace) where `contact`'s mail is left. Returns true when it replaced an entry.
    pub fn set(&mut self, target: DropTarget) -> Result<bool> {
        Self::check(&target, self.owner)?;
        let mut next = self.drops.clone();
        let replaced = match next
            .iter_mut()
            .find(|known| known.contact == target.contact)
        {
            Some(known) => {
                *known = target;
                true
            }
            None => {
                ensure!(next.len() < self.max_drops, "too many mailbox drop-offs");
                next.push(target);
                false
            }
        };
        let mut suppressed = self.suppressed.clone();
        suppressed.retain(|contact| *contact != target.contact);
        self.commit(next, self.learned.clone(), suppressed)?;
        Ok(replaced)
    }

    pub fn clear(&mut self, contact: &NodeId) -> Result<bool> {
        ensure!(*contact != self.owner, "cannot suppress own mailbox");
        if self.suppressed.contains(contact) {
            return Ok(false);
        }
        let next = self
            .drops
            .iter()
            .filter(|target| target.contact != *contact)
            .copied()
            .collect();
        let mut suppressed = self.suppressed.clone();
        suppressed.push(*contact);
        self.commit(next, self.learned.clone(), suppressed)?;
        Ok(true)
    }

    pub fn automatic(&mut self, contact: NodeId) -> Result<()> {
        let next = self
            .drops
            .iter()
            .filter(|target| target.contact != contact)
            .copied()
            .collect();
        let mut suppressed = self.suppressed.clone();
        suppressed.retain(|id| *id != contact);
        self.commit(next, self.learned.clone(), suppressed)
    }

    fn check_capacity(
        max: usize,
        drops: &[DropTarget],
        learned: &BTreeMap<NodeId, Learned>,
        suppressed: &[NodeId],
    ) -> Result<()> {
        let contacts: std::collections::BTreeSet<_> = drops
            .iter()
            .map(|target| target.contact)
            .chain(learned.keys().copied())
            .chain(suppressed.iter().copied())
            .collect();
        ensure!(contacts.len() <= max, "too many mailbox drop-offs");
        Ok(())
    }

    fn commit(
        &mut self,
        drops: Vec<DropTarget>,
        learned: BTreeMap<NodeId, Learned>,
        suppressed: Vec<NodeId>,
    ) -> Result<()> {
        self.commit_if(drops, learned, suppressed, || Some(()))?;
        Ok(())
    }

    fn commit_if<G>(
        &mut self,
        mut drops: Vec<DropTarget>,
        learned: BTreeMap<NodeId, Learned>,
        mut suppressed: Vec<NodeId>,
        commit_guard: impl FnOnce() -> Option<G>,
    ) -> Result<bool> {
        Self::check_capacity(self.max_drops, &drops, &learned, &suppressed)?;
        drops.sort_by_key(|target| target.contact);
        suppressed.sort();
        let mut records = BTreeMap::new();
        for target in &drops {
            records
                .entry(target.contact)
                .or_insert(CompactContact(target.contact, None, None, false))
                .1 = Some(encode_target(target.relay, target.label));
        }
        for (contact, record) in &learned {
            records
                .entry(*contact)
                .or_insert(CompactContact(*contact, None, None, false))
                .2 = Some(CompactLearned::encode(record)?);
        }
        for contact in &suppressed {
            records
                .entry(*contact)
                .or_insert(CompactContact(*contact, None, None, false))
                .3 = true;
        }
        let bytes = serde_json::to_vec(&CompactFile {
            version: DROPS_VERSION,
            owner: self.owner,
            ordering_lost: self.ordering_lost,
            records: records.into_values().collect(),
        })?;
        if !storage::write_private_state_if(
            &self.path,
            self.owner,
            &bytes,
            MAX_DROPS_FILE_BYTES,
            commit_guard,
        )? {
            return Ok(false);
        }
        self.drops = drops;
        self.learned = learned;
        self.suppressed = suppressed;
        Ok(true)
    }
}

/// Fail closed if the local interface list cannot be read.
pub(crate) fn automatic_address(ip: std::net::IpAddr) -> bool {
    let embedded = match ip {
        IpAddr::V6(v6) => {
            let octets = v6.octets();
            let segments = v6.segments();
            if segments[0] == 0x2002 {
                Some(Ipv4Addr::new(octets[2], octets[3], octets[4], octets[5]))
            } else if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                Some(Ipv4Addr::new(
                    octets[12], octets[13], octets[14], octets[15],
                ))
            } else {
                v6.to_ipv4()
            }
        }
        IpAddr::V4(_) => None,
    };
    if !nonlocal_unicast(ip) || embedded.is_some_and(|v4| !nonlocal_unicast(v4.into())) {
        return false;
    }
    interface_addresses().is_some_and(|addresses| {
        addresses.into_iter().all(|candidate| {
            candidate != ip && embedded.is_none_or(|v4| candidate.to_canonical() != IpAddr::V4(v4))
        })
    })
}

fn interface_addresses() -> Option<Vec<IpAddr>> {
    let mut interfaces = std::ptr::null_mut();
    // getifaddrs owns the linked list until freeifaddrs. Each address is read only
    // after checking its family and is never retained beyond that call.
    unsafe {
        if libc::getifaddrs(&mut interfaces) != 0 {
            return None;
        }
        let mut addresses = Vec::new();
        let mut cursor = interfaces;
        while let Some(interface) = cursor.as_ref() {
            if let Some(address) = interface.ifa_addr.as_ref() {
                let candidate = match i32::from(address.sa_family) {
                    libc::AF_INET => {
                        let address = &*interface.ifa_addr.cast::<libc::sockaddr_in>();
                        Some(Ipv4Addr::from(address.sin_addr.s_addr.to_ne_bytes()).into())
                    }
                    libc::AF_INET6 => {
                        let address = &*interface.ifa_addr.cast::<libc::sockaddr_in6>();
                        Some(Ipv6Addr::from(address.sin6_addr.s6_addr).into())
                    }
                    _ => None,
                };
                if let Some(candidate) = candidate {
                    addresses.push(candidate);
                }
            }
            cursor = interface.ifa_next;
        }
        libc::freeifaddrs(interfaces);
        Some(addresses)
    }
}

fn nonlocal_unicast(ip: IpAddr) -> bool {
    if ip.is_loopback() || ip.is_multicast() || ip.is_unspecified() {
        return false;
    }
    match ip {
        IpAddr::V4(ip) => !ip.is_link_local() && !ip.is_broadcast(),
        IpAddr::V6(ip) => !ip.is_unicast_link_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::Identity;
    use std::{fs, os::unix::fs::PermissionsExt};

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn target(contact: NodeId) -> DropTarget {
        DropTarget {
            contact,
            relay: MailboxRelay {
                address: Some("127.0.0.1:39001".parse().unwrap()),
                public_key: Identity::generate().unwrap().public_key(),
            },
            label: Uuid::new_v4(),
        }
    }

    #[test]
    fn drop_offs_persist_replace_clear_and_refuse_bad_input_or_files() {
        let dir = Dir(PathBuf::from(format!(
            "/tmp/pw-drops-{}",
            Uuid::new_v4().simple()
        )));
        storage::private_directory(&dir.0).unwrap();
        let control = dir.0.join("c.sock");
        let file = dir.0.join("c.sock.mailbox-drops.json");
        let owner = Identity::generate().unwrap().id();
        let (a, b) = (
            Identity::generate().unwrap().id(),
            Identity::generate().unwrap().id(),
        );
        let mut store = DropStore::open(&control, owner).unwrap();
        assert!(!file.exists(), "opening does not create a file");
        let first = target(a);
        assert!(!store.set(first).unwrap());
        assert!(!store.set(target(b)).unwrap());
        let newer = target(a);
        assert!(store.set(newer).unwrap(), "setting again replaces");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(store.get(&a), Some(newer));
        assert!(store.set(target(owner)).is_err(), "not for yourself");
        let mut nil = target(a);
        nil.label = Uuid::nil();
        assert!(store.set(nil).is_err());
        let reopened = DropStore::open(&control, owner).unwrap();
        assert_eq!(reopened.list().len(), 2);
        assert_eq!(reopened.get(&a), Some(newer));
        let mut store = reopened;
        assert!(store.clear(&a).unwrap());
        assert!(!store.clear(&a).unwrap());
        assert_eq!(store.get(&a), None);
        // The limit, and a smaller limit on load refuses the file without changing it.
        let mut small = DropStore::open_with_limit(&control, owner, 2).unwrap();
        assert!(
            small
                .set(target(Identity::generate().unwrap().id()))
                .is_err()
        );
        let raw = fs::read(&file).unwrap();
        assert!(DropStore::open_with_limit(&control, owner, 1).is_err());
        assert_eq!(fs::read(&file).unwrap(), raw);
        // Another identity, a newer version and corrupt text are refused, untouched.
        assert!(DropStore::open(&control, a).is_err());
        let mut doc: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        doc["version"] = serde_json::json!(4);
        fs::write(&file, serde_json::to_vec(&doc).unwrap()).unwrap();
        assert!(DropStore::open(&control, owner).is_err());
        fs::write(&file, b"{not json").unwrap();
        assert!(DropStore::open(&control, owner).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"{not json");
    }

    #[test]
    fn contact_mailbox_ordering_survives_restart_override_and_write_failure() {
        use pathweft_core::ContactMailbox;

        let dir = Dir(std::env::temp_dir().join(format!("pw-drops-{}", Uuid::new_v4())));
        storage::private_directory(&dir.0).unwrap();
        let control = dir.0.join("control");
        let owner = Identity::generate().unwrap().id();
        let issuer = Identity::generate().unwrap();
        let other = Identity::generate().unwrap();
        let old = target(issuer.id());
        let newest = target(issuer.id());
        let signed = |id, seq, target: Option<DropTarget>| {
            ContactMailbox::signed(
                &issuer,
                owner,
                id,
                seq,
                target.map(|target| (target.relay.public_key, target.relay.address, target.label)),
            )
            .unwrap()
            .verify(issuer.public_key(), owner)
            .unwrap()
        };
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let mut store = DropStore::open_with_limit(&control, owner, 1).unwrap();
        assert!(
            store
                .accept(issuer.id(), signed(first, 1, Some(old)), None)
                .unwrap()
        );
        store.set(old).unwrap();
        assert!(
            store
                .accept(issuer.id(), signed(second, 2, Some(newest)), None)
                .unwrap()
        );
        assert_eq!(store.get(&issuer.id()), Some(old));
        store.clear(&issuer.id()).unwrap();

        let mut store = DropStore::open_with_limit(&control, owner, 1).unwrap();
        assert_eq!(store.source(&issuer.id()), "suppressed");
        assert!(
            !store
                .accept(issuer.id(), signed(first, 1, Some(old)), None)
                .unwrap()
        );
        assert!(
            !store
                .accept(issuer.id(), signed(second, 2, Some(old)), None)
                .unwrap()
        );
        assert!(
            store
                .accept(issuer.id(), signed(second, 2, Some(newest)), None)
                .unwrap()
        );
        store.automatic(issuer.id()).unwrap();
        assert_eq!(store.get(&issuer.id()), Some(newest));
        let extra = ContactMailbox::signed(&other, owner, Uuid::new_v4(), 1, None).unwrap();
        assert!(
            store
                .accept(
                    other.id(),
                    extra.verify(other.public_key(), owner).unwrap(),
                    None
                )
                .is_err()
        );

        let tmp = storage::temporary_path(&store.path, owner);
        fs::create_dir(&tmp).unwrap();
        let clear = Uuid::new_v4();
        assert!(
            store
                .accept(issuer.id(), signed(clear, 3, None), None)
                .is_err()
        );
        assert_eq!(store.get(&issuer.id()), Some(newest));
        fs::remove_dir(tmp).unwrap();
        assert!(
            store
                .accept(issuer.id(), signed(clear, 3, None), None)
                .unwrap()
        );
        assert_eq!(store.source(&issuer.id()), "withdrawn");
        assert!(store.get(&issuer.id()).is_none());
    }

    #[test]
    fn contact_mailbox_full_store_fits_both_targets_and_retains_old_state_on_overflow() {
        let dir = Dir(std::env::temp_dir().join(format!("pw-drops-{}", Uuid::new_v4())));
        storage::private_directory(&dir.0).unwrap();
        let control = dir.0.join("c.sock");
        let owner = Identity::generate().unwrap().id();
        let mut store = DropStore::open(&control, owner).unwrap();
        let address = SocketAddr::new(Ipv6Addr::from([0xab; 16]).into(), u16::MAX);
        assert_eq!(address.to_string().len(), 47);
        for _ in 0..crate::node::MAX_CONTACTS {
            let issuer = Identity::generate().unwrap();
            let mut manual = target(issuer.id());
            manual.relay.address = Some(address);
            store.set(manual).unwrap();
            let update = VerifiedContactMailbox {
                id: Uuid::new_v4(),
                seq: u64::MAX,
                digest: [0xab; 32],
                target: Some((manual.relay.public_key, Some(address), Uuid::new_v4())),
            };
            assert!(
                store
                    .accept(
                        issuer.id(),
                        update,
                        Some(Label {
                            ratchet_pub: [0xab; 32],
                            n: u32::MAX,
                        })
                    )
                    .unwrap()
            );
        }
        let raw = fs::read(&store.path).unwrap();
        assert!(raw.len() <= MAX_DROPS_FILE_BYTES);
        let reopened = DropStore::open(&control, owner).unwrap();
        assert_eq!(reopened.list(), store.list());
        assert_eq!(reopened.learned.len(), crate::node::MAX_CONTACTS);
        assert!(
            store
                .set(target(Identity::generate().unwrap().id()))
                .is_err()
        );
        assert_eq!(fs::read(&store.path).unwrap(), raw);
    }

    #[test]
    fn contact_mailbox_automatic_address_checks_translated_and_direct_local_addresses() {
        let local = Ipv4Addr::LOCALHOST;
        let tail = local.to_ipv6_compatible().segments();
        for ip in [
            IpAddr::V4(local),
            IpAddr::V4(Ipv4Addr::new(169, 254, 1, 1)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
            IpAddr::V6(local.to_ipv6_mapped()),
            IpAddr::V6(local.to_ipv6_compatible()),
            IpAddr::V6(Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, tail[6], tail[7])),
            IpAddr::V6(Ipv6Addr::new(0x2002, tail[6], tail[7], 0, 0, 0, 0, 1)),
        ] {
            assert!(!automatic_address(ip), "{ip}");
        }
        for own in interface_addresses()
            .unwrap()
            .into_iter()
            .filter(|ip| nonlocal_unicast(*ip))
        {
            assert!(!automatic_address(own));
            if let IpAddr::V4(own) = own {
                let tail = own.to_ipv6_compatible().segments();
                assert!(!automatic_address(
                    Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, tail[6], tail[7]).into()
                ));
                assert!(!automatic_address(
                    Ipv6Addr::new(0x2002, tail[6], tail[7], 0, 0, 0, 0, 1).into()
                ));
            }
        }
        assert!(automatic_address(Ipv4Addr::new(192, 168, 253, 253).into()));
    }

    #[test]
    fn contact_mailbox_legacy_drop_files_and_guarded_commit() {
        let dir = Dir(std::env::temp_dir().join(format!("pw-drops-{}", Uuid::new_v4())));
        storage::private_directory(&dir.0).unwrap();
        let control = dir.0.join("c.sock");
        let owner = Identity::generate().unwrap().id();
        let peer = Identity::generate().unwrap().id();
        let saved = target(peer);
        let path = storage::state_path(&control, ".mailbox-drops.json").unwrap();
        let mut legacy = DropsFile {
            version: 1,
            owner,
            drops: vec![saved],
            learned: BTreeMap::new(),
            suppressed: Vec::new(),
        };
        let write_legacy = |file: &DropsFile| {
            storage::write_private_state(
                &path,
                owner,
                &serde_json::to_vec(file).unwrap(),
                MAX_DROPS_FILE_BYTES,
            )
            .unwrap()
        };
        write_legacy(&legacy);
        assert_eq!(
            DropStore::open(&control, owner).unwrap().get(&peer),
            Some(saved)
        );
        let secure_id = Uuid::new_v4();
        legacy.version = 2;
        legacy.learned.insert(
            peer,
            Learned {
                id: secure_id,
                seq: 1,
                digest: hex::encode([1; 32]),
                target: None,
                secure_envelope: Some(Uuid::new_v4()),
                secure_label: None,
            },
        );
        write_legacy(&legacy);
        let before = fs::read(&path).unwrap();
        let mut store = DropStore::open(&control, owner).unwrap();
        let id = Uuid::new_v4();
        assert!(
            !store
                .accept_if(
                    peer,
                    VerifiedContactMailbox {
                        id,
                        seq: 2,
                        digest: [2; 32],
                        target: None,
                    },
                    None,
                    || None::<()>
                )
                .unwrap()
        );
        assert_eq!(store.receipt(peer, secure_id), Some(true));
        assert_eq!(store.receipt(peer, id), None);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!storage::temporary_path(&path, owner).exists());
        store.automatic(peer).unwrap();
        assert_eq!(
            DropStore::open(&control, owner)
                .unwrap()
                .receipt(peer, secure_id),
            Some(true)
        );
    }

    #[test]
    fn two_hundred_fifty_six_drop_offs_fit_the_file_limit() {
        let dir = Dir(PathBuf::from(format!(
            "/tmp/pw-drops-{}",
            Uuid::new_v4().simple()
        )));
        storage::private_directory(&dir.0).unwrap();
        let control = dir.0.join("c.sock");
        let owner = Identity::generate().unwrap().id();
        let mut store = DropStore::open(&control, owner).unwrap();
        for _ in 0..crate::node::MAX_CONTACTS {
            store
                .set(target(Identity::generate().unwrap().id()))
                .unwrap();
        }
        assert_eq!(
            DropStore::open(&control, owner).unwrap().list().len(),
            crate::node::MAX_CONTACTS
        );
    }
}
