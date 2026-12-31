use crate::storage;
use anyhow::{Context, Result, ensure};
use constant_time_eq::constant_time_eq_32;
use pathweft_core::{
    AppChannel, NodeId,
    discovery::{Random, SodiumRandom},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io::Write, path::Path};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_APPS: usize = 16;
/// Owner-selected personal contacts in one desktop or Android app grant (D-17).
pub const MAX_CONTACTS_PER_APP: usize = 32;
const MAX_REGISTRY_BYTES: usize = 64 * 1024;
// At 67 bytes per JSON contact, this leaves 7,040 bytes in the 32 KiB control
// frame for all 16 row headers. Every old (16 × 16) registry still fits at once.
const LIST_CONTACTS_PER_PAGE: usize = 384;

/// The app protocol's major version (E-17, owner decision D-7). Within a major version a change
/// only adds; see docs/app-protocol.md.
pub const APP_PROTOCOL_VERSION: u32 = 1;
/// `preview` until groups (E-7) and wake (E-8) are built, then `stable`.
pub const APP_PROTOCOL_STATUS: &str = "preview";
/// The features every transport's node supports today, one per group of operations. The Android
/// provider adds `contacts` (a request the desktop socket does not have). The list is part of the
/// protocol: add a name here, in `docs/app-protocol.md` and in the Android provider together. It
/// says what the node knows, not what the owner allowed: an app learns from `group_status` whether
/// Groups is on for it (D-40).
pub const APP_FEATURES: &[&str] = &[
    "send",
    "queue",
    "outbox_cancel",
    "outbox_forget",
    "inbox",
    "groups",
];

/// The protocol fields `access_status` carries next to `status`.
fn protocol_fields() -> Value {
    json!({
        "protocol_version": APP_PROTOCOL_VERSION,
        "protocol_status": APP_PROTOCOL_STATUS,
        "features": APP_FEATURES,
    })
}

/// A random bearer pass. Its cleartext is returned only to the requesting client.
pub struct AppPass(Zeroizing<[u8; 32]>);

impl AppPass {
    fn generate() -> Self {
        let mut pass = Zeroizing::new([0; 32]);
        SodiumRandom.fill(pass.as_mut());
        Self(pass)
    }

    fn verifier(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"pathweft/desktop-app-pass/v1");
        digest.update(self.0.as_ref());
        digest.finalize().into()
    }

    pub fn load(path: &Path) -> Result<Self> {
        Self::load_optional(path)?.context("app pass file does not exist")
    }

    /// The saved pass, or `None` when the file does not exist.
    pub fn load_optional(path: &Path) -> Result<Option<Self>> {
        storage::read_private_json(path, 128)
    }

    pub fn write(&self, mut file: impl Write) -> Result<()> {
        let bytes = Zeroizing::new(serde_json::to_vec(self)?);
        file.write_all(&bytes)?;
        Ok(())
    }
}

impl Serialize for AppPass {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&Zeroizing::new(hex::encode(self.0.as_ref())))
    }
}

impl<'de> Deserialize<'de> for AppPass {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let encoded = Zeroizing::new(String::deserialize(deserializer)?);
        let mut bytes = Zeroizing::new([0; 32]);
        hex::decode_to_slice(encoded.as_bytes(), bytes.as_mut())
            .map_err(|_| de::Error::custom("invalid app pass"))?;
        Ok(Self(bytes))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum AppRequest {
    RequestAccess {
        channel: AppChannel,
    },
    /// The access status of `pass` (`none` without a pass or for an unknown one) with the
    /// protocol version and features (E-17). Needs no approval.
    AccessStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pass: Option<AppPass>,
    },
    Send {
        pass: AppPass,
        to: NodeId,
        message: String,
    },
    Queue {
        pass: AppPass,
        to: NodeId,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lifetime_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hops: Option<u8>,
    },
    Outbox {
        pass: AppPass,
    },
    /// Cancel one of the app's own unsent queued sends (D-16).
    OutboxCancel {
        pass: AppPass,
        message_id: Uuid,
    },
    /// Forget one of the app's own finished sends, giving its outbox place back (D-16).
    OutboxForget {
        pass: AppPass,
        message_id: Uuid,
    },
    /// The groups of the app's own signed channel (D-39, E-7 part 2c step 5). Read-only, paged,
    /// and answered only for an app whose grant the owner marked with the groups permission.
    GroupStatus {
        pass: AppPass,
        #[serde(default)]
        start: usize,
    },
    /// Sign the new group in the channel assigned to the pass.
    GroupCreate {
        pass: AppPass,
        name: String,
    },
    /// Invite a granted contact. Only their owner can accept the proposed add.
    GroupAdd {
        pass: AppPass,
        group: NodeId,
        contact: NodeId,
    },
    /// Always queue one group record. The pass, not the caller, supplies the channel.
    GroupSend {
        pass: AppPass,
        group: NodeId,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lifetime_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hops: Option<u8>,
    },
    GroupRetract {
        pass: AppPass,
        group: NodeId,
        target_msg_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lifetime_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hops: Option<u8>,
    },
    /// Read visible chat rows in one group belonging to this pass's signed channel.
    GroupMessages {
        pass: AppPass,
        group: NodeId,
        #[serde(default)]
        start: usize,
    },
    GroupMessageRead {
        pass: AppPass,
        group: NodeId,
        message_id: String,
    },
    /// Erase the local body and stop retries. Does not sign a retraction.
    GroupMessageForget {
        pass: AppPass,
        group: NodeId,
        message_id: String,
    },
    /// Delivery states only, without the owner's route or retry diagnostics.
    GroupOutbox {
        pass: AppPass,
        group: NodeId,
        #[serde(default)]
        start: usize,
    },
    GroupOutboxCancel {
        pass: AppPass,
        group: NodeId,
        message_id: String,
    },
    GroupOutboxForget {
        pass: AppPass,
        group: NodeId,
        message_id: String,
    },
    Inbox {
        pass: AppPass,
    },
    InboxRead {
        pass: AppPass,
        message_id: Uuid,
        /// The sender, needed only when two senders used this message id (S-21).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<NodeId>,
    },
    InboxForget {
        pass: AppPass,
        message_id: Uuid,
        /// The sender, needed only when two senders used this message id (S-21).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<NodeId>,
    },
}

/// Restricted operations for a caller authenticated by the platform host.
#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum AppOperation {
    Send {
        to: NodeId,
        message: String,
    },
    Queue {
        to: NodeId,
        message: String,
        #[serde(default)]
        lifetime_ms: Option<u64>,
        #[serde(default)]
        hops: Option<u8>,
    },
    /// Empty struct variant so `deny_unknown_fields` rejects extra fields in internally tagged JSON.
    Outbox {},
    OutboxCancel {
        message_id: Uuid,
    },
    OutboxForget {
        message_id: Uuid,
    },
    /// Group commands need an explicit grant from the platform host. The channel comes from
    /// that grant, never from a command. An add starts an invitation, not a membership write.
    GroupStatus {
        #[serde(default)]
        start: usize,
    },
    GroupCreate {
        name: String,
    },
    GroupAdd {
        group: NodeId,
        contact: NodeId,
    },
    GroupSend {
        group: NodeId,
        text: String,
        #[serde(default)]
        lifetime_ms: Option<u64>,
        #[serde(default)]
        hops: Option<u8>,
    },
    GroupRetract {
        group: NodeId,
        target_msg_id: String,
        #[serde(default)]
        lifetime_ms: Option<u64>,
        #[serde(default)]
        hops: Option<u8>,
    },
    GroupMessages {
        group: NodeId,
        #[serde(default)]
        start: usize,
        /// The person's own chat only (E-72): the `last_arrived` of an earlier page, so that the
        /// reply counts what arrived since above older rows (`earlier`). Refused for other apps.
        #[serde(default)]
        since: Option<String>,
    },
    GroupMessageRead {
        group: NodeId,
        message_id: String,
    },
    /// Erases the local text only. The delivery record and other members keep their copies.
    GroupMessageForget {
        group: NodeId,
        message_id: String,
    },
    GroupOutbox {
        group: NodeId,
        #[serde(default)]
        start: usize,
    },
    GroupOutboxCancel {
        group: NodeId,
        message_id: String,
    },
    GroupOutboxForget {
        group: NodeId,
        message_id: String,
    },
    /// One preview and the retained incoming IDs for the built-in conversation list.
    GroupActivity {
        group: NodeId,
    },
    Inbox,
    InboxRead {
        message_id: Uuid,
        /// The sender, needed only when two senders used this message id (S-21).
        #[serde(default)]
        source: Option<NodeId>,
    },
    InboxForget {
        message_id: Uuid,
        /// The sender, needed only when two senders used this message id (S-21).
        #[serde(default)]
        source: Option<NodeId>,
    },
}

impl AppOperation {
    /// Does this operation need the owner's groups permission as well as an approved grant?
    pub(crate) fn needs_groups(&self) -> bool {
        match self {
            Self::GroupStatus { .. }
            | Self::GroupCreate { .. }
            | Self::GroupAdd { .. }
            | Self::GroupSend { .. }
            | Self::GroupRetract { .. }
            | Self::GroupMessages { .. }
            | Self::GroupMessageRead { .. }
            | Self::GroupMessageForget { .. }
            | Self::GroupOutbox { .. }
            | Self::GroupOutboxCancel { .. }
            | Self::GroupOutboxForget { .. }
            | Self::GroupActivity { .. } => true,
            Self::Send { .. }
            | Self::Queue { .. }
            | Self::Outbox {}
            | Self::OutboxCancel { .. }
            | Self::OutboxForget { .. }
            | Self::Inbox
            | Self::InboxRead { .. }
            | Self::InboxForget { .. } => false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: Uuid,
    channel: AppChannel,
    verifier: [u8; 32],
    // None is pending. An approved empty list gives the app no contacts.
    contacts: Option<Vec<NodeId>>,
    /// The groups permission (D-6, D-39): off unless the owner sets it. Left out of the file
    /// while off, so a registry that never used it keeps its exact earlier layout.
    #[serde(default, skip_serializing_if = "is_false")]
    groups: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    owner: NodeId,
    apps: Vec<Record>,
}

impl Document {
    fn validate(&self, owner: NodeId) -> Result<()> {
        ensure!(
            self.version == storage::version::APPS,
            "app registry version mismatch"
        );
        ensure!(self.owner == owner, "{}", storage::OLDER_IDENTITY);
        ensure!(self.apps.len() <= MAX_APPS, "app registry is full");
        let mut ids = HashSet::new();
        let mut verifiers = HashSet::new();
        let mut approved_channels = Vec::new();
        for app in &self.apps {
            ensure!(
                !app.id.is_nil() && ids.insert(app.id),
                "duplicate or invalid app request ID"
            );
            ensure!(verifiers.insert(app.verifier), "duplicate app verifier");
            if let Some(contacts) = &app.contacts {
                ensure!(
                    !approved_channels.contains(&&app.channel),
                    "channel already has an approved app"
                );
                approved_channels.push(&app.channel);
                let unique: HashSet<_> = contacts.iter().copied().collect();
                ensure!(
                    contacts.len() <= MAX_CONTACTS_PER_APP
                        && unique.len() == contacts.len()
                        && !unique.contains(&owner),
                    "app grant needs up to {MAX_CONTACTS_PER_APP} distinct contacts other than this node"
                );
            }
        }
        Ok(())
    }
}

pub(crate) struct Grant<'a> {
    pub channel: &'a AppChannel,
    pub contacts: &'a [NodeId],
    /// The owner has set the groups permission for this app.
    pub groups: bool,
}

pub(crate) struct Registry {
    path: std::path::PathBuf,
    document: Document,
    /// A continuation may not cross a write or a restart, even if the row count is unchanged.
    revision: Uuid,
    failed: bool,
}

impl Registry {
    pub fn open(control: &Path, owner: NodeId) -> Result<Self> {
        let path = storage::state_path(control, ".apps.json")?;
        let document = storage::read_private_json(&path, MAX_REGISTRY_BYTES)?.unwrap_or(Document {
            version: storage::version::APPS,
            owner,
            apps: Vec::new(),
        });
        document.validate(owner)?;
        storage::discard_private_temporary(&path, owner, MAX_REGISTRY_BYTES)?;
        Ok(Self {
            path,
            document,
            revision: Uuid::new_v4(),
            failed: false,
        })
    }

    fn available(&self) -> Result<()> {
        ensure!(
            !self.failed,
            "app registry storage failed; restart before accepting app requests"
        );
        Ok(())
    }

    fn commit(&mut self, next: Document) -> Result<()> {
        self.available()?;
        next.validate(self.document.owner)?;
        let bytes = serde_json::to_vec(&next)?;
        // A failed write also changes the owner's view (storage_error).
        self.revision = Uuid::new_v4();
        if let Err(error) = storage::write_private_state(
            &self.path,
            self.document.owner,
            &bytes,
            MAX_REGISTRY_BYTES,
        ) {
            self.failed = true;
            return Err(
                error.context("app registry storage failed; restart to check persisted grants")
            );
        }
        self.document = next;
        Ok(())
    }

    pub fn request(&mut self, channel: AppChannel) -> Result<Value> {
        self.available()?;
        ensure!(self.document.apps.len() < MAX_APPS, "app registry is full");
        let pass = AppPass::generate();
        let id = Uuid::new_v4();
        let mut next = self.document.clone();
        next.apps.push(Record {
            id,
            channel,
            verifier: pass.verifier(),
            contacts: None,
            groups: false,
        });
        self.commit(next)?;
        Ok(json!({"request_id": id, "pass": pass}))
    }

    /// `none` (no pass, or one the registry does not know), `pending` or `approved`, with the
    /// protocol fields. A failed registry answers with an error, like every other app request.
    pub fn access_status(&self, pass: Option<&AppPass>) -> Result<Value> {
        self.available()?;
        let verifier = pass.map(AppPass::verifier);
        let status = match verifier.and_then(|verifier| {
            self.document
                .apps
                .iter()
                .find(|app| constant_time_eq_32(&app.verifier, &verifier))
        }) {
            None => "none",
            Some(app) if app.contacts.is_none() => "pending",
            Some(_) => "approved",
        };
        let mut result = json!({"status": status});
        for (key, value) in protocol_fields().as_object().cloned().unwrap_or_default() {
            result[key] = value;
        }
        Ok(result)
    }

    /// How many app entries (approved or still waiting) the saved registry of `owner` holds.
    /// Read only: it removes nothing and takes no lock, so a node can ask before it starts. A
    /// registry saved by another identity holds no grant of this one.
    pub fn saved_grant_count(control: &Path, owner: NodeId) -> Result<usize> {
        let path = storage::state_path(control, ".apps.json")?;
        let document: Option<Document> = storage::read_private_json(&path, MAX_REGISTRY_BYTES)?;
        Ok(document
            .filter(|document| document.owner == owner)
            .map_or(0, |document| document.apps.len()))
    }

    pub fn list(&self, start: usize, revision: Option<Uuid>) -> Result<Value> {
        ensure!(
            start == 0 || revision == Some(self.revision),
            "app approvals changed; run apps list again"
        );
        // `groups` appears only while the permission is on, so the rows of an app without it are
        // exactly what they were before D-39.
        let mut contacts = 0;
        let apps: Vec<_> = self
            .document
            .apps
            .iter()
            .skip(start)
            .take_while(|app| {
                contacts += app.contacts.as_ref().map_or(0, Vec::len);
                contacts <= LIST_CONTACTS_PER_PAGE
            })
            .map(|app| {
                let mut row = json!({
                    "request_id": app.id, "channel": app.channel,
                    "approved": app.contacts.is_some(), "contacts": app.contacts,
                });
                if app.groups {
                    row["groups"] = json!(true);
                }
                row
            })
            .collect();
        let next = start + apps.len();
        let mut page = json!({"apps": apps, "storage_error": self.failed});
        if next < self.document.apps.len() {
            page["next_start"] = json!(next);
            page["revision"] = json!(self.revision);
        }
        Ok(page)
    }

    pub fn approve(&mut self, id: Uuid, contacts: Vec<NodeId>) -> Result<Value> {
        let mut next = self.document.clone();
        let app = next
            .apps
            .iter_mut()
            .find(|app| app.id == id)
            .context("unknown app request")?;
        app.contacts = Some(contacts);
        self.commit(next)?;
        Ok(json!({"request_id": id, "approved": true}))
    }

    /// Set or clear the groups permission of an approved app (D-39). A pending request has no
    /// grant to put it on. The permission is checked again on every `group_status` request, so
    /// clearing it stops the replies at once. Approving the app again leaves it as it is.
    pub fn set_groups(&mut self, id: Uuid, enabled: bool) -> Result<Value> {
        let mut next = self.document.clone();
        let app = next
            .apps
            .iter_mut()
            .find(|app| app.id == id && app.contacts.is_some())
            .context("unknown or unapproved app request")?;
        app.groups = enabled;
        self.commit(next)?;
        Ok(json!({"request_id": id, "groups": enabled}))
    }

    /// The channel of request `id` when that request is approved (a pending one has no access to
    /// take away). Used to cancel an app's waiting outbox entries when its access is revoked.
    pub fn approved_channel(&self, id: Uuid) -> Option<AppChannel> {
        self.document
            .apps
            .iter()
            .find(|app| app.id == id && app.contacts.is_some())
            .map(|app| app.channel.clone())
    }

    /// Whether `channel` belongs to an approved app.
    pub fn is_approved(&self, channel: &AppChannel) -> bool {
        self.document
            .apps
            .iter()
            .any(|app| app.contacts.is_some() && &app.channel == channel)
    }

    pub fn revoke(&mut self, id: Uuid) -> Result<Value> {
        let mut next = self.document.clone();
        let index = next
            .apps
            .iter()
            .position(|app| app.id == id)
            .context("unknown app request")?;
        next.apps.remove(index);
        self.commit(next)?;
        Ok(json!({"request_id": id, "revoked": true}))
    }

    pub(crate) fn groups_grant(&self, pass: &AppPass) -> Result<Grant<'_>> {
        let grant = self.authenticate(pass)?;
        ensure!(grant.groups, crate::APP_NO_GROUPS_PERMISSION);
        Ok(grant)
    }

    pub fn authenticate(&self, pass: &AppPass) -> Result<Grant<'_>> {
        self.available()?;
        let verifier = pass.verifier();
        self.document
            .apps
            .iter()
            .find_map(|app| {
                let matched = constant_time_eq_32(&app.verifier, &verifier);
                app.contacts
                    .as_deref()
                    .filter(|_| matched)
                    .map(|contacts| Grant {
                        channel: &app.channel,
                        contacts,
                        groups: app.groups,
                    })
            })
            .context("app pass is invalid or access is not approved")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_grants_fit_on_disk_and_in_paged_owner_replies() {
        let directory = std::env::temp_dir().join(format!("pw-apps-{}", Uuid::new_v4()));
        storage::private_directory(&directory).unwrap();
        let control = directory.join("control.sock");
        let owner = pathweft_core::Identity::generate().unwrap().id();
        let contacts: Vec<NodeId> = (1..=32)
            .map(|i| format!("{i:064x}").parse().unwrap())
            .collect();
        // Longest channels, three-digit verifier bytes and all optional fields present.
        let mut registry = Registry::open(&control, owner).unwrap();
        let mut doc = registry.document.clone();
        for i in 0..16 {
            doc.apps.push(Record {
                id: Uuid::new_v4(),
                channel: format!("org.a{i:059}").parse().unwrap(),
                verifier: [200 + i; 32],
                contacts: Some(contacts[..16].to_vec()),
                groups: true,
            });
        }
        registry.commit(doc).unwrap();
        let mut registry = Registry::open(&control, owner).unwrap();
        let old = registry.list(0, None).unwrap();
        assert_eq!(old["apps"].as_array().unwrap().len(), 16);
        assert!(old.get("next_start").is_none());
        assert!(old.get("revision").is_none());
        let mut full = registry.document.clone();
        for app in &mut full.apps {
            app.contacts = Some(contacts.clone());
        }
        registry.commit(full).unwrap();
        let mut registry = Registry::open(&control, owner).unwrap();
        let bytes = std::fs::metadata(&registry.path).unwrap().len();
        assert!(bytes <= 64 * 1024);
        let mut start = 0;
        let mut revision = None;
        let mut sizes = Vec::new();
        loop {
            let page = registry.list(start, revision).unwrap();
            let rows = page["apps"].as_array().unwrap();
            assert!(!rows.is_empty());
            for row in rows {
                assert_eq!(row["request_id"], json!(registry.document.apps[start].id));
                assert_eq!(row["contacts"], json!(contacts));
                assert_eq!(row["groups"], true);
                start += 1;
            }
            let next = page["next_start"].as_u64();
            if next.is_some() {
                revision = Some(serde_json::from_value(page["revision"].clone()).unwrap());
            }
            let frame = serde_json::to_vec(&crate::Response::success(page)).unwrap();
            assert!(frame.len() <= crate::wire::MAX_FRAME_BYTES);
            sizes.push(frame.len());
            let Some(next) = next else { break };
            assert_eq!(next, start as u64);
        }
        assert_eq!(start, 16);
        assert_eq!(
            registry.list(usize::MAX, revision).unwrap()["apps"],
            json!([])
        );
        eprintln!("full registry: {bytes} bytes, owner replies: {sizes:?}");

        // Interleave a revoke of the first row between two owner requests. Continuing
        // with the old offset would now silently skip the first app of the second page.
        let first = registry.list(0, None).unwrap();
        let next = first["next_start"].as_u64().unwrap() as usize;
        let shifted = registry.document.apps[next].id;
        assert!(registry.list(next, None).is_err());
        assert!(
            Registry::open(&control, owner)
                .unwrap()
                .list(next, revision)
                .is_err()
        );
        registry.revoke(registry.document.apps[0].id).unwrap();
        assert!(registry.list(next, revision).is_err());
        let fresh = registry.list(0, None).unwrap();
        assert_eq!(fresh["apps"][next - 1]["request_id"], json!(shifted));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn registry_of_another_or_older_identity_is_refused_and_not_modified() {
        use pathweft_core::Identity;
        let directory = std::env::temp_dir().join(format!("pw-apps-{}", Uuid::new_v4()));
        storage::private_directory(&directory).unwrap();
        let control = directory.join("control.sock");
        let owner = Identity::generate().unwrap().id();
        let mut registry = Registry::open(&control, owner).unwrap();
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        registry.request(channel).unwrap();
        let path = storage::state_path(&control, ".apps.json").unwrap();
        let before = std::fs::read(&path).unwrap();
        let other = Identity::generate().unwrap().id();
        let error = Registry::open(&control, other).err().unwrap();
        assert!(
            error.to_string().contains("belongs to an older identity"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(directory);
    }

    /// The feature table in docs/app-protocol.md is the list the node reports (E-17).
    #[test]
    fn documented_feature_table_matches_the_features_the_node_reports() {
        let document = include_str!("../../../docs/app-protocol.md");
        let section = document
            .split("\n## Features\n")
            .nth(1)
            .expect("features section")
            .split("\n## ")
            .next()
            .unwrap();
        let (mut desktop, mut android) = (Vec::new(), Vec::new());
        for row in section.lines().filter(|line| line.starts_with("| `")) {
            let cells: Vec<_> = row.split('|').map(str::trim).collect();
            let name = cells[1].trim_matches('`').to_owned();
            assert!(["yes", "no"].contains(&cells[2]) && ["yes", "no"].contains(&cells[3]));
            if cells[2] == "yes" {
                desktop.push(name.clone());
            }
            if cells[3] == "yes" {
                android.push(name);
            }
        }
        assert_eq!(desktop, APP_FEATURES);
        let mut with_contacts: Vec<String> = APP_FEATURES.iter().map(|f| f.to_string()).collect();
        with_contacts.push("contacts".into());
        assert_eq!(android, with_contacts);
        for name in APP_FEATURES {
            assert!(
                name.starts_with(|c: char| c.is_ascii_lowercase())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            );
        }
        assert_eq!(APP_PROTOCOL_VERSION, 1);
        assert_eq!(APP_PROTOCOL_STATUS, "preview");
        assert!(document.contains("# App protocol (version 1, preview)"));
    }

    #[test]
    fn registry_access_status_is_none_pending_or_approved() {
        use pathweft_core::Identity;
        let directory = std::env::temp_dir().join(format!("pw-apps-{}", Uuid::new_v4()));
        storage::private_directory(&directory).unwrap();
        let control = directory.join("control.sock");
        let owner = Identity::generate().unwrap().id();
        let contact = Identity::generate().unwrap().id();
        let mut registry = Registry::open(&control, owner).unwrap();
        let mut issued = registry
            .request("org.example.chat".parse().unwrap())
            .unwrap();
        let pass: AppPass = serde_json::from_value(issued["pass"].take()).unwrap();
        let request_id: Uuid = serde_json::from_value(issued["request_id"].take()).unwrap();
        let other = AppPass::generate();
        let status = |registry: &Registry, pass: Option<&AppPass>| {
            let result = registry.access_status(pass).unwrap();
            assert_eq!(result["protocol_version"], 1);
            assert_eq!(result["protocol_status"], "preview");
            assert_eq!(result["features"], json!(APP_FEATURES));
            result["status"].as_str().unwrap().to_owned()
        };
        assert_eq!(status(&registry, None), "none");
        assert_eq!(status(&registry, Some(&other)), "none");
        assert_eq!(status(&registry, Some(&pass)), "pending");
        registry.approve(request_id, vec![contact]).unwrap();
        assert_eq!(status(&registry, Some(&pass)), "approved");
        assert_eq!(status(&registry, Some(&other)), "none");
        registry.revoke(request_id).unwrap();
        assert_eq!(status(&registry, Some(&pass)), "none");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn the_groups_permission_is_off_by_default_owner_set_saved_and_kept_by_re_approval() {
        use pathweft_core::Identity;
        let directory = std::env::temp_dir().join(format!("pw-apps-{}", Uuid::new_v4()));
        storage::private_directory(&directory).unwrap();
        let control = directory.join("control.sock");
        let owner = Identity::generate().unwrap().id();
        let contact = Identity::generate().unwrap().id();
        let mut registry = Registry::open(&control, owner).unwrap();
        let mut issued = registry
            .request("org.example.chat".parse().unwrap())
            .unwrap();
        let pass: AppPass = serde_json::from_value(issued["pass"].take()).unwrap();
        let id: Uuid = serde_json::from_value(issued["request_id"].take()).unwrap();
        // A request the owner has not approved cannot hold the permission, and an unknown one
        // is refused.
        assert!(registry.set_groups(id, true).is_err());
        assert!(registry.set_groups(Uuid::new_v4(), true).is_err());
        registry.approve(id, vec![contact]).unwrap();
        assert!(!registry.authenticate(&pass).unwrap().groups);
        // While it is off the file has no `groups` key at all, so older files stay identical.
        let path = storage::state_path(&control, ".apps.json").unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("groups"));
        registry.set_groups(id, true).unwrap();
        assert!(registry.authenticate(&pass).unwrap().groups);
        assert_eq!(registry.list(0, None).unwrap()["apps"][0]["groups"], true);
        // Approving again with new contacts leaves the permission as the owner set it.
        registry.approve(id, vec![contact]).unwrap();
        assert!(registry.authenticate(&pass).unwrap().groups);
        // It is saved: a new registry on the same file still has it.
        let reopened = Registry::open(&control, owner).unwrap();
        assert!(reopened.authenticate(&pass).unwrap().groups);
        drop(reopened);
        registry.set_groups(id, false).unwrap();
        assert!(!registry.authenticate(&pass).unwrap().groups);
        assert!(
            registry.list(0, None).unwrap()["apps"][0]
                .get("groups")
                .is_none()
        );
        assert!(!std::fs::read_to_string(&path).unwrap().contains("groups"));
        registry.set_groups(id, true).unwrap();
        // Revoking removes the app and the permission together.
        registry.revoke(id).unwrap();
        assert!(registry.authenticate(&pass).is_err());
        assert!(registry.set_groups(id, true).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }
}
