use super::{
    Copy, DepositResult, MAX_IDLE_REMOVAL_MS, MAX_WAIT_MS, MailboxConfig, direct_leg, is_direct_leg,
};
use crate::{outbox, storage};
use anyhow::{Context, Result, bail, ensure};
use pathweft_core::{
    NodeId, PublicKey, invite_secret_hash, random_invite_id, random_invite_secret,
    valid_invite_note,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    hint::black_box,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_LABELS: usize = 128;
/// Waiting (live) copies on the whole relay.
const MAX_LIVE: usize = 128;
const MAX_LABEL_LIVE: usize = 8;
/// One mailbox (all labels of one pickup key) holds at most a quarter of the relay's waiting
/// places, so it cannot fill the relay for everyone (owner decision D-9 Q1, E-20).
const MAX_MAILBOX_LIVE: usize = MAX_LIVE / 4;
/// Delivered or expired copies are kept only as markers that recognise a late repeat. They do
/// not count against the deposit limits (E-20). A label keeps at most this many; past that its
/// own marker that expires soonest is dropped first.
const MAX_LABEL_MARKERS: usize = 32;
/// Markers on the whole relay; past that the soonest-expiring marker of the mailbox holding the
/// most markers is dropped, so one busy mailbox only ever drops its own.
const MAX_MARKERS: usize = 1024;
const MAX_RECORDS: usize = MAX_LIVE + MAX_MARKERS;

pub(crate) const MAX_INVITES: usize = 64;
pub(crate) const MAX_MAILBOXES: usize = 64;
pub const DEFAULT_INVITE_LABELS: u8 = 16;
pub const MAX_INVITE_LABELS: u8 = 16;
pub const DEFAULT_INVITE_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
pub const MIN_INVITE_TTL_MS: u64 = 60_000;
pub const MAX_INVITE_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// A mailbox's last use is written to the file only when it has moved by at least this much, so
/// a polling client does not cause a file write on every pickup (E-22). Idle time is therefore
/// known to within an hour, far below the shortest removal period (one day).
const USE_WRITE_STEP_MS: u64 = 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AccountError {
    InviteInvalid,
    AlreadyRegistered,
    LabelLimit,
    RelayFull,
    LabelConflict,
    MailboxUnknown,
    InvalidRequest,
    Storage(String),
}

impl fmt::Display for AccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InviteInvalid => f.write_str("invite could not be redeemed"),
            Self::AlreadyRegistered => f.write_str("mailbox key is already registered"),
            Self::LabelLimit => f.write_str("mailbox label limit reached"),
            Self::RelayFull => f.write_str("relay storage or account quota is full"),
            Self::LabelConflict => f.write_str("mailbox label is registered to another key"),
            Self::MailboxUnknown => f.write_str("mailbox account is not registered"),
            Self::InvalidRequest => f.write_str("invalid mailbox account request"),
            Self::Storage(message) => write!(f, "mailbox storage error: {message}"),
        }
    }
}

impl std::error::Error for AccountError {}

impl AccountError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InviteInvalid => "invite_invalid",
            Self::AlreadyRegistered => "already_registered",
            Self::LabelLimit => "label_limit",
            Self::RelayFull => "relay_full",
            Self::LabelConflict => "label_conflict",
            Self::MailboxUnknown => "mailbox_unknown",
            Self::InvalidRequest => "invalid_request",
            Self::Storage(_) => "storage_error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MailboxAccount {
    max_labels: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invite_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    /// Store time of the last use (E-22). Missing in files from before E-22; set at open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_use_ms: Option<u64>,
    /// Idle time from earlier runs whose time base was not kept (a relay without a trusted clock,
    /// or a clock that went back). Downtime is never added.
    #[serde(default, skip_serializing_if = "is_zero")]
    idle_carried_ms: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl MailboxAccount {
    fn idle_ms(&self, now: u64) -> u64 {
        self.idle_carried_ms
            .saturating_add(now.saturating_sub(self.last_use_ms.unwrap_or(now)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InviteRecord {
    id: String,
    secret_hash: [u8; 32],
    max_labels: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    label: Uuid,
    id: Uuid,
    digest: [u8; 32],
    #[serde(default = "direct_leg", skip_serializing_if = "is_direct_leg")]
    deposit_hops: u8,
    hold_until_ms: u64,
    forget_at_ms: u64,
    copy: Option<Copy>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    owner: NodeId,
    written_at_ms: u64,
    trusted_wall_clock: bool,
    mailboxes: HashMap<PublicKey, MailboxAccount>,
    invites: Vec<InviteRecord>,
    labels: HashMap<Uuid, PublicKey>,
    records: Vec<Record>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentV1 {
    version: u8,
    owner: NodeId,
    written_at_ms: u64,
    trusted_wall_clock: bool,
    labels: HashMap<Uuid, PublicKey>,
    records: Vec<Record>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InviteCreated {
    pub id: String,
    pub max_labels: u8,
    pub max_wait_ms: Option<u64>,
    pub expires_at_ms: Option<u64>,
    pub no_expiry: bool,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct InviteSummary {
    pub id: String,
    pub note: Option<String>,
    pub max_labels: u8,
    pub max_wait_ms: Option<u64>,
    pub remaining_ms: Option<u64>,
    pub no_expiry: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct AccountSummary {
    pub public_key: PublicKey,
    pub node_id: NodeId,
    pub label_count: usize,
    pub max_labels: u8,
    pub max_wait_ms: Option<u64>,
    pub stored_copies: usize,
    pub invite_id: Option<String>,
    pub note: Option<String>,
    /// Time since the mailbox was last used (running time only on a relay without a trusted
    /// clock), to within an hour.
    pub idle_ms: u64,
    /// Time left before idle removal; None when idle removal is off.
    pub removes_in_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct RevokedAccount {
    pub public_key: PublicKey,
    pub node_id: NodeId,
    pub labels_removed: usize,
    pub records_removed: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IdleRemoved {
    pub account: RevokedAccount,
    pub idle_ms: u64,
}

#[derive(Clone, Debug)]
pub(crate) enum AccountSelector {
    PublicKey(PublicKey),
    InviteId(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RedeemedInfo {
    pub max_labels: u8,
    pub max_wait_ms: u64,
    pub labels: Vec<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LabelAddedInfo {
    pub label: Uuid,
    pub count: usize,
    pub max_labels: u8,
}

pub(crate) struct Store {
    path: PathBuf,
    document: Document,
    settings: MailboxConfig,
    clock_anchor: (Instant, u64),
    failed: bool,
    idle_removed: u64,
    /// No idle removal before this point in running time (D-14). Kept in memory only, on the
    /// monotonic clock, so neither a restart's file nor a wall clock jump can shorten it.
    idle_grace_until: Instant,
}

fn digest(copy: &Copy) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update([copy.hops_after_deposit]);
    hash.update(&copy.sealed);
    hash.finalize().into()
}

fn is_lower_hex_16(text: &str) -> bool {
    text.len() == 16
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn decode_private_doc<T: DeserializeOwned>(value: Value) -> Result<T> {
    match serde_json::from_value(value) {
        Ok(doc) => Ok(doc),
        Err(error) if error.to_string().contains("public keys are now 128 hex") => {
            bail!("{}", storage::OLDER_IDENTITY)
        }
        Err(error) => {
            Err(anyhow::Error::new(error)
                .context("invalid private state; preserve it for recovery"))
        }
    }
}

fn effective_account_wait(account: &MailboxAccount, relay_max_wait_ms: u64) -> u64 {
    account
        .max_wait_ms
        .map_or(relay_max_wait_ms, |w| w.min(relay_max_wait_ms))
}

/// Keeps markers (records whose copy is gone) within their bounds. Called on every commit, so
/// every path that turns a copy into a marker (acknowledgment, hold expiry, a clockless
/// restart) is covered. A dropped marker only means a late repeat of that copy could be stored
/// once more (the recipient's inbox recognises the duplicate) and could get a fresh hold.
fn trim_markers(document: &mut Document) {
    let soonest = |r: &Record| (r.forget_at_ms, r.label, r.id);
    let mut per_label = HashMap::<Uuid, usize>::new();
    for record in document.records.iter().filter(|r| r.copy.is_none()) {
        *per_label.entry(record.label).or_default() += 1;
    }
    for (label, count) in per_label {
        if count <= MAX_LABEL_MARKERS {
            continue;
        }
        let mut markers: Vec<_> = document
            .records
            .iter()
            .filter(|r| r.label == label && r.copy.is_none())
            .map(soonest)
            .collect();
        markers.sort_unstable();
        let drop: HashSet<_> = markers[..count - MAX_LABEL_MARKERS]
            .iter()
            .copied()
            .collect();
        document
            .records
            .retain(|r| r.copy.is_some() || !drop.contains(&soonest(r)));
    }
    loop {
        let mut per_mailbox = HashMap::<PublicKey, usize>::new();
        let mut total = 0;
        for record in document.records.iter().filter(|r| r.copy.is_none()) {
            total += 1;
            if let Some(key) = document.labels.get(&record.label) {
                *per_mailbox.entry(*key).or_default() += 1;
            }
        }
        if total <= MAX_MARKERS {
            break;
        }
        let busiest = per_mailbox
            .into_iter()
            .max_by_key(|&(key, count)| (count, std::cmp::Reverse(key)))
            .map(|(key, _)| key);
        let Some(index) = document
            .records
            .iter()
            .enumerate()
            .filter(|(_, r)| r.copy.is_none() && document.labels.get(&r.label).copied() == busiest)
            .min_by_key(|(_, r)| soonest(r))
            .map(|(index, _)| index)
        else {
            break;
        };
        document.records.remove(index);
    }
}

/// Removes one mailbox with its labels and every record on them; returns (labels, records).
fn remove_account(document: &mut Document, key: PublicKey) -> (usize, usize) {
    document.mailboxes.remove(&key);
    let removed_labels: HashSet<Uuid> = document
        .labels
        .iter()
        .filter_map(|(&label, &owner)| (owner == key).then_some(label))
        .collect();
    document
        .labels
        .retain(|label, _| !removed_labels.contains(label));
    let records_before = document.records.len();
    document
        .records
        .retain(|record| !removed_labels.contains(&record.label));
    (
        removed_labels.len(),
        records_before - document.records.len(),
    )
}

fn label_counts(labels: &HashMap<Uuid, PublicKey>) -> HashMap<PublicKey, usize> {
    let mut counts = HashMap::new();
    for &key in labels.values() {
        *counts.entry(key).or_insert(0) += 1;
    }
    counts
}

impl Store {
    pub fn open(control: &Path, owner: NodeId, settings: MailboxConfig) -> Result<Self> {
        let path = storage::state_path(control, ".mailbox.json")?;
        let now = if settings.trusted_wall_clock {
            outbox::now_ms()?
        } else {
            0
        };
        Self::open_at(path, owner, settings, now)
    }

    fn open_at(path: PathBuf, owner: NodeId, settings: MailboxConfig, now: u64) -> Result<Self> {
        let raw: Option<Value> = storage::read_private_json(&path, MAX_FILE_BYTES)?;
        let (document, migrated) = match raw {
            None => (
                Document {
                    version: 2,
                    owner,
                    written_at_ms: now,
                    trusted_wall_clock: settings.trusted_wall_clock,
                    mailboxes: HashMap::new(),
                    invites: Vec::new(),
                    labels: HashMap::new(),
                    records: Vec::new(),
                },
                false,
            ),
            Some(value) => match value.get("version").and_then(Value::as_u64) {
                Some(2) => (decode_private_doc::<Document>(value)?, false),
                Some(1) => {
                    let v1: DocumentV1 = decode_private_doc(value)?;
                    ensure!(v1.version == 1, "mailbox state version mismatch");
                    ensure!(v1.owner == owner, "{}", storage::OLDER_IDENTITY);
                    let counts = label_counts(&v1.labels);
                    let mailboxes = counts
                        .into_iter()
                        .map(|(key, count)| {
                            (
                                key,
                                MailboxAccount {
                                    max_labels: count
                                        .clamp(DEFAULT_INVITE_LABELS as usize, MAX_LABELS)
                                        as u8,
                                    max_wait_ms: None,
                                    invite_id: None,
                                    note: None,
                                    last_use_ms: None,
                                    idle_carried_ms: 0,
                                },
                            )
                        })
                        .collect();
                    (
                        Document {
                            version: 2,
                            owner: v1.owner,
                            written_at_ms: v1.written_at_ms,
                            trusted_wall_clock: v1.trusted_wall_clock,
                            mailboxes,
                            invites: Vec::new(),
                            labels: v1.labels,
                            records: v1.records,
                        },
                        true,
                    )
                }
                _ => bail!("mailbox state version mismatch"),
            },
        };
        Self::validate(&document, owner)?;
        storage::discard_private_temporary(&path, owner, MAX_FILE_BYTES)?;
        let mut store = Self {
            path,
            document,
            settings,
            clock_anchor: (Instant::now(), now),
            failed: false,
            idle_removed: 0,
            idle_grace_until: Instant::now()
                + Duration::from_millis(crate::IDLE_REMOVAL_START_GRACE_MS),
        };
        let untrusted_or_rollback = !settings.trusted_wall_clock
            || !store.document.trusted_wall_clock
            || now < store.document.written_at_ms;
        if untrusted_or_rollback {
            let has_records = !store.document.records.is_empty();
            let has_timed_invites = store
                .document
                .invites
                .iter()
                .any(|inv| inv.expires_at_ms.is_some());
            let has_mailboxes = !store.document.mailboxes.is_empty();
            if migrated || has_records || has_timed_invites || has_mailboxes {
                // With unknown downtime assume the full local hold elapsed and
                // expire all timed unused invites; preserve --no-expiry invites.
                // Idle time is the opposite: downtime is assumed to be zero, so the idle time
                // so far is carried over and counting restarts from now (E-22).
                let mut next = store.document.clone();
                let written = next.written_at_ms;
                for account in next.mailboxes.values_mut() {
                    account.idle_carried_ms = account.idle_ms(written).min(MAX_IDLE_REMOVAL_MS);
                    account.last_use_ms = Some(now);
                }
                for record in &mut next.records {
                    record.copy = None;
                    record.hold_until_ms = now;
                    record.forget_at_ms =
                        now.saturating_add(record.forget_at_ms.saturating_sub(next.written_at_ms));
                }
                next.records.retain(|r| r.forget_at_ms > now);
                next.invites.retain(|inv| inv.expires_at_ms.is_none());
                store.commit(next, now)?;
            }
        } else {
            let committed = store.reap_at_report_changed(now)?;
            if migrated && !committed {
                let next = store.document.clone();
                store.commit(next, now)?;
            }
        }
        if store
            .document
            .mailboxes
            .values()
            .any(|account| account.last_use_ms.is_none())
        {
            // Mailboxes from before E-22 count as used at the first start that knows about use.
            let mut next = store.document.clone();
            for account in next.mailboxes.values_mut() {
                account.last_use_ms.get_or_insert(now);
            }
            store.commit(next, now)?;
        }
        Ok(store)
    }

    fn now(&mut self) -> u64 {
        let instant = Instant::now();
        let (since, at_ms) = self.clock_anchor;
        let elapsed = at_ms.saturating_add(instant.duration_since(since).as_millis() as u64);
        if self.settings.trusted_wall_clock
            && let Ok(wall) = outbox::now_ms()
            && wall > elapsed
        {
            self.clock_anchor = (instant, wall);
            return wall;
        }
        elapsed
    }

    fn validate(document: &Document, owner: NodeId) -> Result<()> {
        ensure!(document.version == 2, "mailbox state version mismatch");
        ensure!(document.owner == owner, "{}", storage::OLDER_IDENTITY);
        ensure!(
            document.labels.len() <= MAX_LABELS
                && document.records.len() <= MAX_RECORDS
                && document.invites.len() <= MAX_INVITES
                && document.mailboxes.len() <= MAX_MAILBOXES,
            "mailbox state exceeds its record bounds"
        );
        for (key, account) in &document.mailboxes {
            ensure!(key.node_id() != owner, "invalid mailbox account key");
            if let Some(invite_id) = &account.invite_id {
                ensure!(
                    is_lower_hex_16(invite_id)
                        && (1..=MAX_INVITE_LABELS).contains(&account.max_labels),
                    "invalid invite-created mailbox account"
                );
            } else {
                ensure!(
                    (1..=MAX_LABELS as u8).contains(&account.max_labels),
                    "invalid mailbox account label cap"
                );
            }
            if let Some(wait) = account.max_wait_ms {
                ensure!(
                    (1000..=MAX_WAIT_MS).contains(&wait),
                    "invalid mailbox account max_wait_ms"
                );
            }
            if let Some(note) = &account.note {
                ensure!(valid_invite_note(note), "invalid mailbox account note");
            }
            // A last use after the write time is not refused: it only counts as no idle time.
            ensure!(
                account.idle_carried_ms <= MAX_IDLE_REMOVAL_MS,
                "invalid mailbox account idle time"
            );
        }
        let mut owned_counts = HashMap::<PublicKey, usize>::new();
        for (label, key) in &document.labels {
            ensure!(
                !label.is_nil() && key.node_id() != owner && document.mailboxes.contains_key(key),
                "invalid mailbox label registration"
            );
            *owned_counts.entry(*key).or_insert(0) += 1;
        }
        for (key, count) in owned_counts {
            let max_labels = document.mailboxes[&key].max_labels as usize;
            ensure!(
                count <= max_labels,
                "mailbox account exceeds its max_labels"
            );
        }
        let mut invite_ids = HashSet::new();
        for invite in &document.invites {
            ensure!(
                is_lower_hex_16(&invite.id) && invite_ids.insert(&invite.id),
                "invalid or duplicate mailbox invite id"
            );
            ensure!(
                (1..=MAX_INVITE_LABELS).contains(&invite.max_labels),
                "invalid mailbox invite max_labels"
            );
            if let Some(wait) = invite.max_wait_ms {
                ensure!(
                    (1000..=MAX_WAIT_MS).contains(&wait),
                    "invalid mailbox invite max_wait_ms"
                );
            }
            if let Some(note) = &invite.note {
                ensure!(valid_invite_note(note), "invalid mailbox invite note");
            }
            if let Some(exp) = invite.expires_at_ms {
                ensure!(
                    exp > document.written_at_ms
                        && exp - document.written_at_ms <= MAX_INVITE_TTL_MS,
                    "invalid mailbox invite expiry"
                );
            }
        }
        let mut ids = HashSet::new();
        let mut counts = HashMap::<Uuid, (usize, usize)>::new();
        let (mut live_total, mut marker_total) = (0, 0);
        for record in &document.records {
            ensure!(
                !record.id.is_nil()
                    && document.labels.contains_key(&record.label)
                    && ids.insert((record.label, record.id))
                    && (1..pathweft_core::DEFAULT_HOPS).contains(&record.deposit_hops)
                    && record.hold_until_ms <= record.forget_at_ms
                    && record.forget_at_ms > document.written_at_ms
                    && record.forget_at_ms - document.written_at_ms <= MAX_WAIT_MS,
                "invalid mailbox state record"
            );
            let (live, markers) = counts.entry(record.label).or_default();
            if let Some(copy) = &record.copy {
                copy.validate()?;
                ensure!(
                    copy.id == record.id
                        && digest(copy) == record.digest
                        && record.deposit_hops <= copy.hops_after_deposit
                        && record.hold_until_ms > document.written_at_ms,
                    "invalid mailbox state copy"
                );
                *live += 1;
                live_total += 1;
            } else {
                *markers += 1;
                marker_total += 1;
            }
            // The per-mailbox share is enforced at admission only: older files may hold more.
            ensure!(
                *live <= MAX_LABEL_LIVE
                    && *markers <= MAX_LABEL_MARKERS
                    && live_total <= MAX_LIVE
                    && marker_total <= MAX_MARKERS,
                "mailbox label exceeds its record bounds"
            );
        }
        Ok(())
    }

    fn commit(&mut self, mut next: Document, now: u64) -> Result<()> {
        ensure!(
            !self.failed,
            "mailbox storage failed; restart before further changes"
        );
        next.written_at_ms = now;
        next.trusted_wall_clock = self.settings.trusted_wall_clock;
        trim_markers(&mut next);
        let bytes = Zeroizing::new(serde_json::to_vec(&next)?);
        ensure!(
            bytes.len() <= MAX_FILE_BYTES,
            "mailbox exceeds its storage limit"
        );
        if let Err(error) =
            storage::write_private_state(&self.path, next.owner, &bytes, MAX_FILE_BYTES)
        {
            self.failed = true;
            return Err(error.context("mailbox storage failed; restart to inspect persisted state"));
        }
        self.document = next;
        Ok(())
    }

    pub fn mailbox_keys(&self) -> Vec<PublicKey> {
        self.document.mailboxes.keys().copied().collect()
    }

    pub fn key(&self, label: Uuid) -> Result<PublicKey> {
        ensure!(!self.failed, "mailbox storage unavailable");
        self.document
            .labels
            .get(&label)
            .copied()
            .context("unregistered mailbox label")
    }

    pub fn register(&mut self, label: Uuid, key: PublicKey) -> Result<()> {
        ensure!(!self.failed, "mailbox storage unavailable");
        ensure!(
            !label.is_nil() && key.node_id() != self.document.owner,
            "invalid mailbox registration"
        );
        if let Some(current) = self.document.labels.get(&label) {
            ensure!(
                *current == key,
                "mailbox label already registered to a different key"
            );
            return Ok(());
        }
        ensure!(
            self.document.labels.len() < MAX_LABELS,
            "mailbox registration limit reached"
        );
        let now = self.now();
        self.reap_at(now)?;
        let owned = self
            .document
            .labels
            .values()
            .filter(|&&owner| owner == key)
            .count();
        let mut next = self.document.clone();
        if let Some(account) = next.mailboxes.get_mut(&key) {
            if account.invite_id.is_some() {
                ensure!(
                    owned < account.max_labels as usize,
                    "mailbox account label limit reached"
                );
            } else if owned + 1 > account.max_labels as usize {
                account.max_labels = (owned + 1).min(MAX_LABELS) as u8;
            }
        } else {
            ensure!(
                next.mailboxes.len() < MAX_MAILBOXES,
                "mailbox account limit reached"
            );
            next.mailboxes.insert(
                key,
                MailboxAccount {
                    max_labels: DEFAULT_INVITE_LABELS,
                    max_wait_ms: None,
                    invite_id: None,
                    note: None,
                    last_use_ms: Some(now),
                    idle_carried_ms: 0,
                },
            );
        }
        next.labels.insert(label, key);
        self.commit(next, now)
    }

    pub fn reap(&mut self) -> Result<()> {
        let now = self.now();
        self.reap_at(now)
    }

    fn reap_at(&mut self, now: u64) -> Result<()> {
        let _ = self.reap_at_report_changed(now)?;
        Ok(())
    }

    fn reap_at_report_changed(&mut self, now: u64) -> Result<bool> {
        ensure!(!self.failed, "mailbox storage unavailable");
        let records_expired = self.document.records.iter().any(|record| {
            now >= record.forget_at_ms || (record.copy.is_some() && now >= record.hold_until_ms)
        });
        let invites_expired = self
            .document
            .invites
            .iter()
            .any(|invite| invite.expires_at_ms.is_some_and(|exp| now >= exp));
        if !records_expired && !invites_expired {
            return Ok(false);
        }
        let mut next = self.document.clone();
        next.records.retain(|record| now < record.forget_at_ms);
        for record in &mut next.records {
            if now >= record.hold_until_ms {
                record.copy = None;
            }
        }
        next.invites
            .retain(|invite| invite.expires_at_ms.is_none_or(|exp| now < exp));
        self.commit(next, now)?;
        Ok(true)
    }

    pub fn deposit(
        &mut self,
        label: Uuid,
        copy: Copy,
        remaining_ms: u64,
        deposit_hops: u8,
    ) -> Result<DepositResult> {
        let now = self.now();
        self.deposit_at(label, copy, remaining_ms, deposit_hops, now)
    }

    fn deposit_at(
        &mut self,
        label: Uuid,
        copy: Copy,
        remaining_ms: u64,
        deposit_hops: u8,
        now: u64,
    ) -> Result<DepositResult> {
        let owner_key = self.key(label)?;
        copy.validate()?;
        ensure!(
            (1..=copy.hops_after_deposit).contains(&deposit_hops),
            "mailbox deposit leaves no pickup hops"
        );
        ensure!(
            (1..=MAX_WAIT_MS).contains(&remaining_ms),
            "invalid mailbox waiting allowance"
        );
        self.reap_at(now)?;
        let digest = digest(&copy);
        if let Some(record) = self
            .document
            .records
            .iter()
            .find(|r| r.label == label && r.id == copy.id)
        {
            ensure!(
                record.digest == digest,
                "mailbox copy ID conflicts with an existing deposit"
            );
            return Ok(if record.copy.is_some() {
                DepositResult::Stored
            } else {
                DepositResult::Retired
            });
        }
        // Only waiting copies count: markers never refuse a deposit (E-20).
        let live = self.document.records.iter().filter(|r| r.copy.is_some());
        let labels = &self.document.labels;
        if live.clone().count() >= MAX_LIVE
            || live.clone().filter(|r| r.label == label).count() >= MAX_LABEL_LIVE
            || live
                .filter(|r| labels.get(&r.label) == Some(&owner_key))
                .count()
                >= MAX_MAILBOX_LIVE
        {
            return Ok(DepositResult::Full);
        }
        let account_max_wait = self
            .document
            .mailboxes
            .get(&owner_key)
            .map_or(self.settings.max_wait_ms, |account| {
                effective_account_wait(account, self.settings.max_wait_ms)
            });
        let mut next = self.document.clone();
        next.records.push(Record {
            label,
            id: copy.id,
            digest,
            deposit_hops,
            hold_until_ms: now.saturating_add(remaining_ms.min(account_max_wait)),
            forget_at_ms: now.saturating_add(remaining_ms),
            copy: Some(copy),
        });
        self.commit(next, now)?;
        Ok(DepositResult::Stored)
    }

    pub fn pickup(&mut self, label: Uuid, after: Option<Uuid>) -> Result<Option<(Copy, u8)>> {
        let now = self.now();
        self.pickup_at(label, after, now)
    }

    fn pickup_at(
        &mut self,
        label: Uuid,
        after: Option<Uuid>,
        now: u64,
    ) -> Result<Option<(Copy, u8)>> {
        self.reap_at(now)?;
        // Only called after the client proved it holds the label's mailbox key.
        if let Some(&key) = self.document.labels.get(&label) {
            self.mark_use_at(key, now)?;
        }
        Ok(self
            .document
            .records
            .iter()
            .filter(|r| r.label == label && after.is_none_or(|id| r.id > id))
            .filter_map(|r| r.copy.as_ref().map(|copy| (copy, r.deposit_hops)))
            .min_by_key(|(copy, _)| copy.id)
            .map(|(copy, hops)| (copy.clone(), hops)))
    }

    pub fn acknowledge(&mut self, label: Uuid, id: Uuid) -> Result<()> {
        let now = self.now();
        self.reap_at(now)?;
        let Some(index) = self
            .document
            .records
            .iter()
            .position(|r| r.label == label && r.id == id)
        else {
            bail!("mailbox copy expired before acknowledgment");
        };
        if self.document.records[index].copy.is_some() {
            let mut next = self.document.clone();
            next.records[index].copy = None;
            self.commit(next, now)?;
        }
        Ok(())
    }

    pub fn create_invite(
        &mut self,
        max_labels: Option<u8>,
        ttl_ms: Option<u64>,
        no_expiry: bool,
        max_wait_ms: Option<u64>,
        note: Option<String>,
    ) -> Result<(InviteCreated, Zeroizing<[u8; 16]>)> {
        let now = self.now();
        self.create_invite_at(max_labels, ttl_ms, no_expiry, max_wait_ms, note, now)
    }

    fn create_invite_at(
        &mut self,
        max_labels: Option<u8>,
        ttl_ms: Option<u64>,
        no_expiry: bool,
        max_wait_ms: Option<u64>,
        note: Option<String>,
        now: u64,
    ) -> Result<(InviteCreated, Zeroizing<[u8; 16]>)> {
        ensure!(!self.failed, "mailbox storage unavailable");
        ensure!(
            !(no_expiry && ttl_ms.is_some()),
            "specify either a TTL or no-expiry, not both"
        );
        let max_labels = max_labels.unwrap_or(DEFAULT_INVITE_LABELS);
        ensure!(
            (1..=MAX_INVITE_LABELS).contains(&max_labels),
            "invite max_labels must be 1..={MAX_INVITE_LABELS}"
        );
        let expires_at_ms = if no_expiry {
            None
        } else {
            let ttl = ttl_ms.unwrap_or(DEFAULT_INVITE_TTL_MS);
            ensure!(
                (MIN_INVITE_TTL_MS..=MAX_INVITE_TTL_MS).contains(&ttl),
                "invite TTL must be 60..=2592000 seconds"
            );
            Some(now.saturating_add(ttl))
        };
        if let Some(wait) = max_wait_ms {
            ensure!(
                (1000..=self.settings.max_wait_ms).contains(&wait),
                "invite max_wait_ms must be between 1000 ms and the relay's max_wait_ms ({})",
                self.settings.max_wait_ms
            );
        }
        if let Some(note_text) = &note {
            ensure!(
                valid_invite_note(note_text),
                "invite note must be 1-32 ASCII letters, digits, '_' or '-'"
            );
        }
        self.reap_at(now)?;
        ensure!(
            self.document.invites.len() < MAX_INVITES,
            "active mailbox invite limit reached ({MAX_INVITES})"
        );
        ensure!(
            self.document.mailboxes.len() < MAX_MAILBOXES,
            "mailbox account limit reached ({MAX_MAILBOXES})"
        );
        let id = loop {
            let candidate = random_invite_id();
            let used = self.document.invites.iter().any(|i| i.id == candidate)
                || self
                    .document
                    .mailboxes
                    .values()
                    .any(|m| m.invite_id.as_deref() == Some(candidate.as_str()));
            if !used {
                break candidate;
            }
        };
        let secret = random_invite_secret();
        let secret_hash = invite_secret_hash(self.document.owner, &secret);
        let mut next = self.document.clone();
        next.invites.push(InviteRecord {
            id: id.clone(),
            secret_hash,
            max_labels,
            max_wait_ms,
            expires_at_ms,
            note: note.clone(),
        });
        self.commit(next, now)?;
        Ok((
            InviteCreated {
                id,
                max_labels,
                max_wait_ms,
                expires_at_ms,
                no_expiry,
                note,
            },
            secret,
        ))
    }

    pub fn list_invites(&mut self) -> Result<Vec<InviteSummary>> {
        let now = self.now();
        self.list_invites_at(now)
    }

    fn list_invites_at(&mut self, now: u64) -> Result<Vec<InviteSummary>> {
        self.reap_at(now)?;
        Ok(self
            .document
            .invites
            .iter()
            .map(|invite| InviteSummary {
                id: invite.id.clone(),
                note: invite.note.clone(),
                max_labels: invite.max_labels,
                max_wait_ms: invite.max_wait_ms,
                remaining_ms: invite.expires_at_ms.map(|exp| exp.saturating_sub(now)),
                no_expiry: invite.expires_at_ms.is_none(),
            })
            .collect())
    }

    pub fn revoke_invite(&mut self, id: &str) -> Result<bool> {
        ensure!(!self.failed, "mailbox storage unavailable");
        ensure!(
            is_lower_hex_16(id),
            "invite id must be 16 lowercase hex characters"
        );
        let now = self.now();
        self.reap_at(now)?;
        let Some(pos) = self.document.invites.iter().position(|inv| inv.id == id) else {
            return Ok(false);
        };
        let mut next = self.document.clone();
        next.invites.remove(pos);
        self.commit(next, now)?;
        Ok(true)
    }

    pub fn revoke_all_invites(&mut self) -> Result<usize> {
        ensure!(!self.failed, "mailbox storage unavailable");
        let now = self.now();
        self.reap_at(now)?;
        let removed = self.document.invites.len();
        if removed == 0 {
            return Ok(0);
        }
        let mut next = self.document.clone();
        next.invites.clear();
        self.commit(next, now)?;
        Ok(removed)
    }

    pub fn list_accounts(&mut self) -> Result<Vec<AccountSummary>> {
        let now = self.now();
        self.reap_at(now)?;
        let grace_left_ms = self.idle_grace_left_ms();
        let counts = label_counts(&self.document.labels);
        let mut live_by_label = HashMap::<Uuid, usize>::new();
        for record in &self.document.records {
            if record.copy.is_some() && now < record.hold_until_ms {
                *live_by_label.entry(record.label).or_insert(0) += 1;
            }
        }
        let mut stored_by_key = HashMap::<PublicKey, usize>::new();
        for (label, key) in &self.document.labels {
            if let Some(&live) = live_by_label.get(label) {
                *stored_by_key.entry(*key).or_insert(0) += live;
            }
        }
        let mut out: Vec<AccountSummary> = self
            .document
            .mailboxes
            .iter()
            .map(|(key, account)| AccountSummary {
                public_key: *key,
                node_id: key.node_id(),
                label_count: counts.get(key).copied().unwrap_or(0),
                max_labels: account.max_labels,
                max_wait_ms: account.max_wait_ms,
                stored_copies: stored_by_key.get(key).copied().unwrap_or(0),
                invite_id: account.invite_id.clone(),
                note: account.note.clone(),
                idle_ms: account.idle_ms(now),
                removes_in_ms: (self.settings.idle_removal_ms != 0).then(|| {
                    self.settings
                        .idle_removal_ms
                        .saturating_sub(account.idle_ms(now))
                        .max(grace_left_ms)
                }),
            })
            .collect();
        out.sort_by_key(|a| a.public_key);
        Ok(out)
    }

    pub fn revoke_account(&mut self, selector: AccountSelector) -> Result<RevokedAccount> {
        let now = self.now();
        self.revoke_account_at(selector, now)
    }

    fn revoke_account_at(&mut self, selector: AccountSelector, now: u64) -> Result<RevokedAccount> {
        ensure!(!self.failed, "mailbox storage unavailable");
        self.reap_at(now)?;
        let target_key = match selector {
            AccountSelector::PublicKey(key) => {
                ensure!(
                    self.document.mailboxes.contains_key(&key),
                    "mailbox account not found"
                );
                key
            }
            AccountSelector::InviteId(id) => {
                ensure!(
                    is_lower_hex_16(&id),
                    "invite id must be 16 lowercase hex characters"
                );
                self.document
                    .mailboxes
                    .iter()
                    .find_map(|(&key, account)| {
                        (account.invite_id.as_deref() == Some(id.as_str())).then_some(key)
                    })
                    .context("mailbox account not found for invite id")?
            }
        };
        let mut next = self.document.clone();
        let (labels_removed, records_removed) = remove_account(&mut next, target_key);
        self.commit(next, now)?;
        Ok(RevokedAccount {
            public_key: target_key,
            node_id: target_key.node_id(),
            labels_removed,
            records_removed,
        })
    }

    /// Records a use of `key`'s mailbox (E-22). Writes the file only when the stored time is an
    /// hour or more old, or when idle time carried from an earlier run must be cleared.
    fn mark_use_at(&mut self, key: PublicKey, now: u64) -> Result<()> {
        let Some(account) = self.document.mailboxes.get(&key) else {
            return Ok(());
        };
        let stale = account
            .last_use_ms
            .is_none_or(|used| now.saturating_sub(used) >= USE_WRITE_STEP_MS);
        if !stale && account.idle_carried_ms == 0 {
            return Ok(());
        }
        let mut next = self.document.clone();
        if let Some(account) = next.mailboxes.get_mut(&key) {
            account.last_use_ms = Some(now);
            account.idle_carried_ms = 0;
        }
        self.commit(next, now)
    }

    /// Removes every mailbox unused for longer than the relay's idle period (owner decision
    /// D-10, E-22), as the owner's revoke would. Called on the relay's timer, not from requests,
    /// so the node can report each removal and drop the mailbox's route contact.
    /// Nothing is removed until the relay has run `IDLE_REMOVAL_START_GRACE_MS` since it started
    /// (owner decision D-14).
    pub fn remove_idle(&mut self) -> Result<Vec<IdleRemoved>> {
        let now = self.now();
        let grace_left_ms = self.idle_grace_left_ms();
        self.remove_idle_at(now, grace_left_ms)
    }

    fn idle_grace_left_ms(&self) -> u64 {
        self.idle_grace_until
            .saturating_duration_since(Instant::now())
            .as_millis() as u64
    }

    fn remove_idle_at(&mut self, now: u64, grace_left_ms: u64) -> Result<Vec<IdleRemoved>> {
        ensure!(!self.failed, "mailbox storage unavailable");
        let period = self.settings.idle_removal_ms;
        if period == 0 || grace_left_ms > 0 {
            return Ok(Vec::new());
        }
        let mut idle: Vec<(PublicKey, u64)> = self
            .document
            .mailboxes
            .iter()
            .map(|(&key, account)| (key, account.idle_ms(now)))
            .filter(|&(_, idle_ms)| idle_ms > period)
            .collect();
        if idle.is_empty() {
            return Ok(Vec::new());
        }
        idle.sort_unstable();
        let mut next = self.document.clone();
        let removed: Vec<IdleRemoved> = idle
            .into_iter()
            .map(|(key, idle_ms)| {
                let (labels_removed, records_removed) = remove_account(&mut next, key);
                IdleRemoved {
                    account: RevokedAccount {
                        public_key: key,
                        node_id: key.node_id(),
                        labels_removed,
                        records_removed,
                    },
                    idle_ms,
                }
            })
            .collect();
        self.commit(next, now)?;
        self.idle_removed += removed.len() as u64;
        Ok(removed)
    }

    pub fn redeem_invite(
        &mut self,
        client_key: PublicKey,
        secret: &[u8; 16],
        initial_labels: &[Uuid],
    ) -> std::result::Result<RedeemedInfo, AccountError> {
        let now = self.now();
        self.redeem_invite_at(client_key, secret, initial_labels, now)
    }

    fn redeem_invite_at(
        &mut self,
        client_key: PublicKey,
        secret: &[u8; 16],
        initial_labels: &[Uuid],
        now: u64,
    ) -> std::result::Result<RedeemedInfo, AccountError> {
        if self.failed {
            return Err(AccountError::Storage("mailbox storage unavailable".into()));
        }
        if client_key.node_id() == self.document.owner
            || *secret == [0_u8; 16]
            || initial_labels.len() > MAX_INVITE_LABELS as usize
        {
            return Err(AccountError::InvalidRequest);
        }
        let mut seen = HashSet::with_capacity(initial_labels.len());
        for &label in initial_labels {
            if label.is_nil() || !seen.insert(label) {
                return Err(AccountError::InvalidRequest);
            }
        }
        self.reap_at(now)
            .map_err(|e| AccountError::Storage(e.to_string()))?;

        // Constant-time scan over every invite without early exit.
        let candidate = invite_secret_hash(self.document.owner, secret);
        let mut matched_idx: Option<usize> = None;
        for (idx, invite) in self.document.invites.iter().enumerate() {
            let mut diff = 0_u8;
            for (a, b) in candidate.iter().zip(invite.secret_hash.iter()) {
                diff |= a ^ b;
            }
            if black_box(diff) == 0 {
                matched_idx = Some(idx);
            }
        }
        let Some(idx) = matched_idx else {
            return Err(AccountError::InviteInvalid);
        };

        // Pre-commit checks: never consume the invite if any check fails.
        if self.document.mailboxes.contains_key(&client_key) {
            return Err(AccountError::AlreadyRegistered);
        }
        let invite_max_labels = self.document.invites[idx].max_labels;
        if initial_labels.len() > invite_max_labels as usize {
            return Err(AccountError::LabelLimit);
        }
        if self.document.mailboxes.len() >= MAX_MAILBOXES
            || self.document.labels.len() + initial_labels.len() > MAX_LABELS
        {
            return Err(AccountError::RelayFull);
        }
        if initial_labels
            .iter()
            .any(|label| self.document.labels.contains_key(label))
        {
            return Err(AccountError::LabelConflict);
        }

        let mut next = self.document.clone();
        let invite = next.invites.remove(idx);
        let account = MailboxAccount {
            max_labels: invite.max_labels,
            max_wait_ms: invite.max_wait_ms,
            invite_id: Some(invite.id),
            note: invite.note,
            last_use_ms: Some(now),
            idle_carried_ms: 0,
        };
        let effective_wait = effective_account_wait(&account, self.settings.max_wait_ms);
        next.mailboxes.insert(client_key, account);
        for &label in initial_labels {
            next.labels.insert(label, client_key);
        }
        self.commit(next, now)
            .map_err(|e| AccountError::Storage(e.to_string()))?;
        let mut labels = initial_labels.to_vec();
        labels.sort();
        Ok(RedeemedInfo {
            max_labels: invite.max_labels,
            max_wait_ms: effective_wait,
            labels,
        })
    }

    pub fn add_label(
        &mut self,
        client_key: PublicKey,
        label: Uuid,
    ) -> std::result::Result<LabelAddedInfo, AccountError> {
        if self.failed {
            return Err(AccountError::Storage("mailbox storage unavailable".into()));
        }
        if label.is_nil() {
            return Err(AccountError::InvalidRequest);
        }
        let now = self.now();
        self.reap_at(now)
            .map_err(|e| AccountError::Storage(e.to_string()))?;
        if !self.document.mailboxes.contains_key(&client_key) {
            return Err(AccountError::MailboxUnknown);
        }
        self.mark_use_at(client_key, now)
            .map_err(|e| AccountError::Storage(e.to_string()))?;
        let max_labels = self.document.mailboxes[&client_key].max_labels;
        let owned = self
            .document
            .labels
            .values()
            .filter(|&&owner| owner == client_key)
            .count();
        if let Some(&current_owner) = self.document.labels.get(&label) {
            if current_owner == client_key {
                return Ok(LabelAddedInfo {
                    label,
                    count: owned,
                    max_labels,
                });
            }
            return Err(AccountError::LabelConflict);
        }
        if owned >= max_labels as usize {
            return Err(AccountError::LabelLimit);
        }
        if self.document.labels.len() >= MAX_LABELS {
            return Err(AccountError::RelayFull);
        }
        let mut next = self.document.clone();
        next.labels.insert(label, client_key);
        self.commit(next, now)
            .map_err(|e| AccountError::Storage(e.to_string()))?;
        Ok(LabelAddedInfo {
            label,
            count: owned + 1,
            max_labels,
        })
    }

    pub fn remove_label(
        &mut self,
        client_key: PublicKey,
        label: Uuid,
    ) -> std::result::Result<(), AccountError> {
        if self.failed {
            return Err(AccountError::Storage("mailbox storage unavailable".into()));
        }
        if label.is_nil() {
            return Err(AccountError::InvalidRequest);
        }
        let now = self.now();
        self.reap_at(now)
            .map_err(|e| AccountError::Storage(e.to_string()))?;
        if !self.document.mailboxes.contains_key(&client_key) {
            return Err(AccountError::MailboxUnknown);
        }
        self.mark_use_at(client_key, now)
            .map_err(|e| AccountError::Storage(e.to_string()))?;
        match self.document.labels.get(&label) {
            None => Ok(()),
            Some(&owner) if owner != client_key => Err(AccountError::LabelConflict),
            Some(_) => {
                let mut next = self.document.clone();
                next.labels.remove(&label);
                next.records.retain(|record| record.label != label);
                self.commit(next, now)
                    .map_err(|e| AccountError::Storage(e.to_string()))?;
                Ok(())
            }
        }
    }

    pub fn list_labels(
        &mut self,
        client_key: PublicKey,
    ) -> std::result::Result<RedeemedInfo, AccountError> {
        if self.failed {
            return Err(AccountError::Storage("mailbox storage unavailable".into()));
        }
        let now = self.now();
        self.reap_at(now)
            .map_err(|e| AccountError::Storage(e.to_string()))?;
        if !self.document.mailboxes.contains_key(&client_key) {
            return Err(AccountError::MailboxUnknown);
        }
        self.mark_use_at(client_key, now)
            .map_err(|e| AccountError::Storage(e.to_string()))?;
        let account = &self.document.mailboxes[&client_key];
        let mut labels: Vec<Uuid> = self
            .document
            .labels
            .iter()
            .filter_map(|(&label, &key)| (key == client_key).then_some(label))
            .collect();
        labels.sort();
        Ok(RedeemedInfo {
            max_labels: account.max_labels,
            max_wait_ms: effective_account_wait(account, self.settings.max_wait_ms),
            labels,
        })
    }

    pub fn summary(&mut self) -> Value {
        let now = self.now();
        let records = self
            .document
            .records
            .iter()
            .filter(|r| now < r.forget_at_ms);
        let stored = records
            .clone()
            .filter(|r| r.copy.is_some() && now < r.hold_until_ms)
            .count();
        json!({
            "registered": self.document.labels.len(),
            "mailboxes": self.document.mailboxes.len(),
            "invites": self.document.invites.len(),
            "stored": stored,
            "retired": records.count() - stored,
            "idle_removal_ms": self.settings.idle_removal_ms,
            "idle_removal_starts_in_ms": (self.settings.idle_removal_ms != 0)
                .then(|| self.idle_grace_left_ms()),
            "idle_removed": self.idle_removed,
            "storage_error": self.failed,
        })
    }
}

#[cfg(test)]
impl Store {
    pub(crate) fn idle_carried_ms_for_test(&self, key: PublicKey) -> u64 {
        self.document.mailboxes[&key].idle_carried_ms
    }

    pub(crate) fn set_idle_carried_ms_for_test(&mut self, key: PublicKey, idle_ms: u64) {
        self.document
            .mailboxes
            .get_mut(&key)
            .unwrap()
            .idle_carried_ms = idle_ms;
    }

    /// Ends the start grace (D-14) as if the relay had run 7 days.
    pub(crate) fn end_idle_grace_for_test(&mut self) {
        self.idle_grace_until = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::{DEFAULT_HOPS, Identity};
    use std::fs;

    struct Directory(PathBuf);

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fixture(settings: MailboxConfig, now: u64) -> (Directory, Store, Uuid, PublicKey) {
        let directory =
            Directory(std::env::temp_dir().join(format!("pw-mailbox-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap();
        let mut store =
            Store::open_at(directory.0.join("store.json"), owner.id(), settings, now).unwrap();
        let label = Uuid::new_v4();
        let key = Identity::generate().unwrap().public_key();
        store.register(label, key).unwrap();
        (directory, store, label, key)
    }

    fn copy() -> Copy {
        Copy {
            id: Uuid::new_v4(),
            hops_after_deposit: DEFAULT_HOPS - 1,
            sealed: vec![23; 64],
        }
    }

    #[test]
    fn caps_admission_preserves_live_copies_and_never_renews_a_deposit() {
        let settings = MailboxConfig {
            max_wait_ms: 1000,
            trusted_wall_clock: false,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let (_directory, mut store, label, _) = fixture(settings, 0);
        let first = copy();
        assert_eq!(
            store
                .deposit_at(label, first.clone(), 4000, 1, 100)
                .unwrap(),
            DepositResult::Stored
        );
        for _ in 1..MAX_LABEL_LIVE {
            assert_eq!(
                store.deposit_at(label, copy(), 5000, 1, 200).unwrap(),
                DepositResult::Stored
            );
        }
        assert_eq!(
            store.deposit_at(label, copy(), 5000, 1, 300).unwrap(),
            DepositResult::Full
        );
        let mut conflict = first.clone();
        conflict.sealed[0] ^= 1;
        assert!(store.deposit_at(label, conflict, 7000, 1, 400).is_err());
        assert_eq!(
            store
                .deposit_at(label, first.clone(), 7000, 1, 1099)
                .unwrap(),
            DepositResult::Stored
        );
        assert_eq!(
            store
                .deposit_at(label, first.clone(), 7000, 1, 1100)
                .unwrap(),
            DepositResult::Retired
        );
        assert_eq!(
            store.deposit_at(label, copy(), 4000, 1, 1101).unwrap(),
            DepositResult::Stored
        );
        assert_eq!(
            store
                .document
                .records
                .iter()
                .filter(|record| record.copy.is_some())
                .count(),
            MAX_LABEL_LIVE
        );

        store.reap_at(4100).unwrap();
        assert!(
            store
                .document
                .records
                .iter()
                .all(|record| record.id != first.id)
        );
    }

    #[test]
    fn acknowledgment_is_durable_idempotent_and_bound_to_label_and_copy() {
        let settings = MailboxConfig {
            max_wait_ms: 60_000,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let (_directory, mut store, label, key) = fixture(settings, outbox::now_ms().unwrap());
        let first = copy();
        store.deposit(label, first.clone(), 30_000, 1).unwrap();
        let other = Uuid::new_v4();
        store.register(other, key).unwrap();
        assert!(store.acknowledge(other, first.id).is_err());
        assert!(store.acknowledge(label, Uuid::new_v4()).is_err());
        assert_eq!(store.pickup(label, None).unwrap().unwrap().0.id, first.id);
        store.acknowledge(label, first.id).unwrap();
        store.acknowledge(label, first.id).unwrap();

        let mut reopened = Store::open_at(
            store.path.clone(),
            store.document.owner,
            settings,
            outbox::now_ms().unwrap(),
        )
        .unwrap();
        assert!(reopened.pickup(label, None).unwrap().is_none());
        assert_eq!(
            reopened.deposit(label, first, 29_000, 1).unwrap(),
            DepositResult::Retired
        );
    }

    #[test]
    fn state_of_another_or_older_identity_is_refused_and_left_alone() {
        let settings = MailboxConfig {
            max_wait_ms: 60_000,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let (_directory, store, _label, _key) = fixture(settings, 1000);
        let before = fs::read(&store.path).unwrap();
        let new_owner = Identity::generate().unwrap().id();
        let error = Store::open_at(store.path.clone(), new_owner, settings, 2000)
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("belongs to an older identity"),
            "{error}"
        );
        // A registration still holding an old 64-hex key is refused the same way.
        let mut value: serde_json::Value = serde_json::from_slice(&before).unwrap();
        let label = value["labels"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        value["labels"][&label] = "ab".repeat(32).into();
        fs::write(&store.path, serde_json::to_vec(&value).unwrap()).unwrap();
        let error = Store::open_at(store.path.clone(), store.document.owner, settings, 2000)
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("belongs to an older identity"),
            "{error}"
        );
        assert!(fs::read(&store.path).unwrap().starts_with(b"{"));
    }

    #[test]
    fn untrusted_restart_retires_the_payload_and_keeps_duplicate_suppression() {
        let settings = MailboxConfig {
            max_wait_ms: 60_000,
            trusted_wall_clock: false,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let (_directory, mut store, label, key) = fixture(settings, 0);
        let first = copy();
        store
            .deposit_at(label, first.clone(), 25_000, 1, 200)
            .unwrap();
        let mut reopened =
            Store::open_at(store.path.clone(), store.document.owner, settings, 0).unwrap();
        assert_eq!(reopened.key(label).unwrap(), key);
        assert!(reopened.pickup(label, None).unwrap().is_none());
        assert_eq!(
            reopened.deposit(label, first, 24_000, 1).unwrap(),
            DepositResult::Retired
        );
    }

    #[test]
    fn total_cap_leaves_existing_copies_in_place_and_expiry_releases_capacity() {
        let settings = MailboxConfig {
            max_wait_ms: 1000,
            trusted_wall_clock: false,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let (_directory, mut store, _, mut key) = fixture(settings, 0);
        // E-30: `register` reaps at the store's real elapsed clock, which starts at 0 here. The
        // fake deposit times sit an hour later so a slow run cannot expire these copies early.
        let base = 3_600_000;
        for index in 0..MAX_LIVE / MAX_LABEL_LIVE {
            // A new mailbox every MAX_MAILBOX_LIVE copies: one mailbox holds a quarter at most.
            if index % (MAX_MAILBOX_LIVE / MAX_LABEL_LIVE) == 0 {
                key = Identity::generate().unwrap().public_key();
            }
            let label = Uuid::new_v4();
            store.register(label, key).unwrap();
            for _ in 0..MAX_LABEL_LIVE {
                assert_eq!(
                    store
                        .deposit_at(label, copy(), 1000, 1, base + 10_000)
                        .unwrap(),
                    DepositResult::Stored
                );
            }
        }
        let label = Uuid::new_v4();
        store
            .register(label, Identity::generate().unwrap().public_key())
            .unwrap();
        let excess = copy();
        assert_eq!(
            store
                .deposit_at(label, excess.clone(), 1000, 1, base + 10_001)
                .unwrap(),
            DepositResult::Full
        );
        assert_eq!(store.document.records.len(), MAX_LIVE);
        assert_eq!(
            store
                .deposit_at(label, excess, 1000, 1, base + 11_000)
                .unwrap(),
            DepositResult::Stored
        );
        assert_eq!(store.document.records.len(), 1);
    }

    #[test]
    fn v1_store_migrates_automatically_preserving_labels_and_copies() {
        let directory =
            Directory(std::env::temp_dir().join(format!("pw-mailbox-v1-{}", Uuid::new_v4())));
        storage::private_directory(&directory.0).unwrap();
        let path = directory.0.join("store.json");
        let owner = Identity::generate().unwrap().id();
        let key_many = Identity::generate().unwrap().public_key();
        let key_one = Identity::generate().unwrap().public_key();
        let mut v1_labels = HashMap::new();
        let mut first_label = None;
        for _ in 0..18 {
            let l = Uuid::new_v4();
            first_label.get_or_insert(l);
            v1_labels.insert(l, key_many);
        }
        let solo_label = Uuid::new_v4();
        v1_labels.insert(solo_label, key_one);
        let stored_copy = copy();
        let v1_doc = json!({
            "version": 1,
            "owner": owner,
            "written_at_ms": 1000,
            "trusted_wall_clock": true,
            "labels": v1_labels,
            "records": [{
                "label": first_label.unwrap(),
                "id": stored_copy.id,
                "digest": digest(&stored_copy),
                "hold_until_ms": 20_000,
                "forget_at_ms": 50_000,
                "copy": stored_copy,
            }],
        });
        storage::write_private_state(
            &path,
            owner,
            &serde_json::to_vec(&v1_doc).unwrap(),
            MAX_FILE_BYTES,
        )
        .unwrap();

        let settings = MailboxConfig {
            max_wait_ms: 60_000,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let mut store = Store::open_at(path.clone(), owner, settings, 2000).unwrap();
        assert_eq!(store.document.version, 2);
        assert_eq!(store.document.mailboxes.len(), 2);
        assert_eq!(store.document.mailboxes[&key_many].max_labels, 18);
        assert_eq!(store.document.mailboxes[&key_one].max_labels, 16);
        assert_eq!(store.key(solo_label).unwrap(), key_one);
        let picked = store
            .pickup_at(first_label.unwrap(), None, 2000)
            .unwrap()
            .unwrap();
        assert_eq!(picked.0.id, stored_copy.id);

        // Disk file was committed as version 2.
        let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk["version"], 2);
    }

    #[test]
    fn clockless_and_trusted_restart_invite_expiry_behave_as_specified() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-inv-exp-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        let client_timed = Identity::generate().unwrap().public_key();
        let client_noexp = Identity::generate().unwrap().public_key();

        // Clockless host: timed invite expires on reboot, --no-expiry survives.
        let settings_clockless = MailboxConfig {
            max_wait_ms: 60_000,
            trusted_wall_clock: false,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let path = dir.0.join("clockless.json");
        let mut store = Store::open_at(path.clone(), owner, settings_clockless, 0).unwrap();
        let (_, secret_timed) = store
            .create_invite_at(
                None,
                Some(120_000),
                false,
                None,
                Some("pi_timed".into()),
                100,
            )
            .unwrap();
        let (noexp_meta, secret_noexp) = store
            .create_invite_at(None, None, true, None, Some("pi_forever".into()), 100)
            .unwrap();
        // Raw secret never touches the store file or invite listings.
        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains(&hex::encode(*secret_timed)));
        assert!(!on_disk.contains(&hex::encode(*secret_noexp)));
        let listed = store.list_invites_at(100).unwrap();
        assert_eq!(listed.len(), 2);

        let mut reopened = Store::open_at(path.clone(), owner, settings_clockless, 0).unwrap();
        assert_eq!(reopened.list_invites_at(0).unwrap().len(), 1);
        assert_eq!(reopened.list_invites_at(0).unwrap()[0].id, noexp_meta.id);
        assert_eq!(
            reopened
                .redeem_invite_at(client_timed, &secret_timed, &[], 10)
                .unwrap_err(),
            AccountError::InviteInvalid
        );
        assert!(
            reopened
                .redeem_invite_at(client_noexp, &secret_noexp, &[], 10)
                .is_ok()
        );

        // Trusted host: unexpired survives, expired reaps, rollback deletes timed invites.
        let settings_trusted = MailboxConfig {
            max_wait_ms: 60_000,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let tpath = dir.0.join("trusted.json");
        let mut tstore = Store::open_at(tpath.clone(), owner, settings_trusted, 1000).unwrap();
        let (short, sec_short) = tstore
            .create_invite_at(None, Some(60_000), false, None, None, 1000)
            .unwrap();
        let (long, sec_long) = tstore
            .create_invite_at(None, Some(120_000), false, None, None, 1000)
            .unwrap();
        let (_, sec_inf) = tstore
            .create_invite_at(None, None, true, None, None, 1000)
            .unwrap();

        // Reboot forward to 70_000: short expired (exp=61_000), long still active (exp=121_000).
        let mut fwd = Store::open_at(tpath.clone(), owner, settings_trusted, 70_000).unwrap();
        let ids: Vec<_> = fwd
            .list_invites_at(70_000)
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert!(!ids.contains(&short.id) && ids.contains(&long.id) && ids.len() == 2);
        assert_eq!(
            fwd.redeem_invite_at(client_timed, &sec_short, &[], 70_000)
                .unwrap_err(),
            AccountError::InviteInvalid
        );

        // Clock rollback (50_000 < written_at 70_000): timed invite purged, no-expiry preserved.
        let mut back = Store::open_at(tpath, owner, settings_trusted, 50_000).unwrap();
        assert_eq!(back.list_invites_at(50_000).unwrap().len(), 1);
        assert_eq!(
            back.redeem_invite_at(client_timed, &sec_long, &[], 50_000)
                .unwrap_err(),
            AccountError::InviteInvalid
        );
        assert!(
            back.redeem_invite_at(client_noexp, &sec_inf, &[], 50_000)
                .is_ok()
        );
    }

    #[test]
    fn redeem_precommit_errors_preserve_invite_and_account_operations_enforce_bounds() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-inv-ops-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        let settings = MailboxConfig {
            max_wait_ms: 60_000,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let mut store = Store::open_at(dir.0.join("s.json"), owner, settings, 1000).unwrap();

        // Existing account with 1 conflicting label.
        let existing_key = Identity::generate().unwrap().public_key();
        let taken_label = Uuid::new_v4();
        store.register(taken_label, existing_key).unwrap();

        let (inv, sec) = store
            .create_invite_at(
                Some(2),
                Some(60_000),
                false,
                Some(5_000),
                Some("friend".into()),
                1000,
            )
            .unwrap();

        let alice = Identity::generate().unwrap().public_key();
        let l1 = Uuid::new_v4();
        let l2 = Uuid::new_v4();
        let l3 = Uuid::new_v4();

        // Failures before commit MUST NOT consume the valid invite.
        assert_eq!(
            store
                .redeem_invite_at(existing_key, &sec, &[], 1100)
                .unwrap_err(),
            AccountError::AlreadyRegistered
        );
        assert_eq!(
            store
                .redeem_invite_at(alice, &sec, &[l1, l2, l3], 1100)
                .unwrap_err(),
            AccountError::LabelLimit
        );
        assert_eq!(
            store
                .redeem_invite_at(alice, &sec, &[taken_label], 1100)
                .unwrap_err(),
            AccountError::LabelConflict
        );
        assert_eq!(store.list_invites_at(1100).unwrap().len(), 1);

        // Now redeem cleanly with 1 initial label; second attempt fails with InviteInvalid.
        let redeemed = store.redeem_invite_at(alice, &sec, &[l1], 1200).unwrap();
        assert_eq!(redeemed.max_labels, 2);
        assert_eq!(redeemed.max_wait_ms, 5_000);
        assert_eq!(redeemed.labels, vec![l1]);
        assert!(store.list_invites_at(1200).unwrap().is_empty());
        assert_eq!(
            store
                .redeem_invite_at(Identity::generate().unwrap().public_key(), &sec, &[], 1200)
                .unwrap_err(),
            AccountError::InviteInvalid
        );

        // Per-account max_wait_ms cap enforced on deposits.
        let c = copy();
        assert_eq!(
            store.deposit_at(l1, c.clone(), 50_000, 1, 2000).unwrap(),
            DepositResult::Stored
        );
        assert_eq!(store.pickup_at(l1, None, 2000).unwrap().unwrap().0.id, c.id);
        store.reap_at(7_000).unwrap(); // 2000 + 5000 = 7000
        assert!(store.pickup_at(l1, None, 7_000).unwrap().is_none());

        // Add/remove label idempotency and bounds.
        assert_eq!(store.add_label(alice, l1).unwrap().count, 1); // idempotent
        assert_eq!(
            store.add_label(alice, taken_label).unwrap_err(),
            AccountError::LabelConflict
        );
        assert_eq!(store.add_label(alice, l2).unwrap().count, 2);
        assert_eq!(
            store.add_label(alice, l3).unwrap_err(),
            AccountError::LabelLimit
        );
        let mut expected = vec![l1, l2];
        expected.sort();
        assert_eq!(store.list_labels(alice).unwrap().labels, expected);
        store.remove_label(alice, l1).unwrap();
        store.remove_label(alice, l1).unwrap(); // idempotent
        assert!(store.key(l1).is_err());

        // Deposit onto l2, then revoke account by invite_id -> purges everything.
        store.deposit_at(l2, copy(), 10_000, 1, 7100).unwrap();
        let revoked = store
            .revoke_account_at(AccountSelector::InviteId(inv.id), 7200)
            .unwrap();
        assert_eq!(revoked.public_key, alice);
        assert_eq!(revoked.labels_removed, 1);
        assert_eq!(revoked.records_removed, 1);
        assert_eq!(
            store.list_labels(alice).unwrap_err(),
            AccountError::MailboxUnknown
        );
        assert!(store.key(l2).is_err());
    }

    // E-20 regressions (owner decision D-9 Q1): delivered copies must not use up deposit
    // places, and one mailbox must not take every waiting place on the relay.

    fn delivered(store: &mut Store, label: Uuid) {
        let copy = copy();
        assert_eq!(
            store
                .deposit_at(label, copy.clone(), 600_000, 1, 0)
                .unwrap(),
            DepositResult::Stored
        );
        store.acknowledge(label, copy.id).unwrap();
    }

    #[test]
    fn e20_a_label_keeps_accepting_after_32_delivered_copies() {
        let settings = MailboxConfig {
            max_wait_ms: 600_000,
            trusted_wall_clock: false,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let (_directory, mut store, label, _) = fixture(settings, 0);
        for _ in 0..40 {
            delivered(&mut store, label);
        }
    }

    #[test]
    fn e20_busy_labels_do_not_block_another_mailbox() {
        let settings = MailboxConfig {
            max_wait_ms: 600_000,
            trusted_wall_clock: false,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let (_directory, mut store, first, _) = fixture(settings, 0);
        let mut labels = vec![first];
        for _ in 0..3 {
            let label = Uuid::new_v4();
            store
                .register(label, Identity::generate().unwrap().public_key())
                .unwrap();
            labels.push(label);
        }
        for &label in &labels {
            for _ in 0..32 {
                delivered(&mut store, label);
            }
        }
        let other = Uuid::new_v4();
        store
            .register(other, Identity::generate().unwrap().public_key())
            .unwrap();
        assert_eq!(
            store.deposit_at(other, copy(), 600_000, 1, 0).unwrap(),
            DepositResult::Stored
        );
    }

    #[test]
    fn e20_one_mailbox_cannot_take_every_waiting_place() {
        let settings = MailboxConfig {
            max_wait_ms: 600_000,
            trusted_wall_clock: false,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let (_directory, mut store, first, key) = fixture(settings, 0);
        let mut labels = vec![first];
        for _ in 0..15 {
            let label = Uuid::new_v4();
            store.register(label, key).unwrap();
            labels.push(label);
        }
        let mut stored = 0;
        for &label in &labels {
            for _ in 0..8 {
                if store.deposit_at(label, copy(), 600_000, 1, 0).unwrap() == DepositResult::Stored
                {
                    stored += 1;
                }
            }
        }
        assert_eq!(
            stored, 32,
            "one mailbox holds at most a quarter of the relay"
        );
        let other = Uuid::new_v4();
        store
            .register(other, Identity::generate().unwrap().public_key())
            .unwrap();
        assert_eq!(
            store.deposit_at(other, copy(), 600_000, 1, 0).unwrap(),
            DepositResult::Stored
        );
    }

    fn record(label: Uuid, until_ms: u64, sealed_len: usize, live: bool) -> Record {
        let copy = Copy {
            id: Uuid::new_v4(),
            hops_after_deposit: DEFAULT_HOPS - 1,
            sealed: (0..sealed_len).map(|i| (i % 251) as u8).collect(),
        };
        Record {
            label,
            id: copy.id,
            digest: if live { digest(&copy) } else { [255; 32] },
            deposit_hops: DEFAULT_HOPS - 1,
            hold_until_ms: until_ms,
            forget_at_ms: until_ms,
            copy: live.then_some(copy),
        }
    }

    fn new_labels(store: &mut Store, key: PublicKey, count: usize) -> Vec<Uuid> {
        (0..count)
            .map(|_| {
                let label = Uuid::new_v4();
                store.register(label, key).unwrap();
                label
            })
            .collect()
    }

    fn markers(document: &Document, label: Uuid) -> usize {
        document
            .records
            .iter()
            .filter(|r| r.label == label && r.copy.is_none())
            .count()
    }

    #[test]
    fn e20_a_clockless_restart_at_full_capacity_trims_markers_and_reopens() {
        let settings = MailboxConfig {
            max_wait_ms: 600_000,
            trusted_wall_clock: false,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let (_directory, mut store, _, _) = fixture(settings, 0);
        let mut next = store.document.clone();
        let mut busy = Vec::new();
        // Four mailboxes with their full share of waiting copies, each label also holding its
        // full share of markers; then more labels full of markers up to the relay bound.
        for _ in 0..MAX_LIVE / MAX_MAILBOX_LIVE {
            let key = Identity::generate().unwrap().public_key();
            for label in new_labels(&mut store, key, MAX_MAILBOX_LIVE / MAX_LABEL_LIVE) {
                busy.push(label);
            }
        }
        for _ in 0..(MAX_MARKERS / MAX_LABEL_MARKERS - busy.len()) {
            let key = Identity::generate().unwrap().public_key();
            busy.extend(new_labels(&mut store, key, 1));
        }
        next.labels = store.document.labels.clone();
        next.mailboxes = store.document.mailboxes.clone();
        for (index, &label) in busy.iter().enumerate() {
            if index < MAX_LIVE / MAX_LABEL_LIVE {
                for _ in 0..MAX_LABEL_LIVE {
                    next.records.push(record(label, 500_000, 64, true));
                }
            }
            for _ in 0..MAX_LABEL_MARKERS {
                next.records.push(record(label, 400_000, 64, false));
            }
        }
        store.commit(next, 1000).unwrap();
        assert_eq!(store.document.records.len(), MAX_RECORDS);

        // Unknown downtime: every waiting copy becomes a marker; the commit trims them.
        let reopened =
            Store::open_at(store.path.clone(), store.document.owner, settings, 0).unwrap();
        let document = &reopened.document;
        assert!(document.records.iter().all(|r| r.copy.is_none()));
        assert_eq!(document.records.len(), MAX_MARKERS);
        assert!(
            busy.iter()
                .all(|&l| markers(document, l) <= MAX_LABEL_MARKERS)
        );
        // Each label dropped its soonest-expiring markers: the retired copies (later expiry)
        // were kept over the older markers.
        let label = busy[0];
        assert!(
            document
                .records
                .iter()
                .filter(|r| r.label == label)
                .filter(|r| r.forget_at_ms == 500_000 - 1000)
                .count()
                == MAX_LABEL_LIVE
        );
        Store::open_at(store.path.clone(), store.document.owner, settings, 0).unwrap();
    }

    #[test]
    fn e20_files_written_at_the_old_bounds_still_load() {
        let settings = MailboxConfig {
            max_wait_ms: 600_000,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let now = outbox::now_ms().unwrap();
        // Old bound A: one mailbox holding all 128 waiting places (16 labels x 8).
        let (_directory, mut store, first, key) = fixture(settings, now);
        let mut labels = vec![first];
        labels.extend(new_labels(&mut store, key, 15));
        let mut next = store.document.clone();
        for &label in &labels {
            for _ in 0..MAX_LABEL_LIVE {
                next.records.push(record(label, now + 500_000, 64, true));
            }
        }
        store.commit(next, now).unwrap();
        let mut reopened =
            Store::open_at(store.path.clone(), store.document.owner, settings, now).unwrap();
        assert_eq!(reopened.document.records.len(), 128);
        assert_eq!(
            reopened.deposit_at(first, copy(), 500_000, 1, now).unwrap(),
            DepositResult::Full
        );
        // Old bound B: four labels with 32 records each (8 waiting, 24 markers).
        let (_directory, mut store, first, key) = fixture(settings, now);
        let mut labels = vec![first];
        labels.extend(new_labels(&mut store, key, 3));
        let mut next = store.document.clone();
        for &label in &labels {
            for index in 0..32 {
                next.records
                    .push(record(label, now + 500_000, 64, index < MAX_LABEL_LIVE));
            }
        }
        store.commit(next, now).unwrap();
        Store::open_at(store.path.clone(), store.document.owner, settings, now).unwrap();
    }

    #[test]
    fn e20_the_relay_marker_bound_drops_from_the_busiest_mailbox() {
        let settings = MailboxConfig {
            max_wait_ms: 600_000,
            trusted_wall_clock: false,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        };
        let (_directory, mut store, _, _) = fixture(settings, 0);
        let busy_key = Identity::generate().unwrap().public_key();
        let busy = new_labels(&mut store, busy_key, 32);
        let quiet = new_labels(&mut store, Identity::generate().unwrap().public_key(), 2);
        let mut next = store.document.clone();
        for &label in &busy {
            for _ in 0..31 {
                // The busy mailbox's markers expire later than the quiet one's.
                next.records.push(record(label, 500_000, 64, false));
            }
        }
        for &label in &quiet {
            for _ in 0..16 {
                next.records.push(record(label, 100_000, 64, false));
            }
        }
        store.commit(next, 1000).unwrap();
        assert_eq!(store.document.records.len(), MAX_MARKERS);
        let mut next = store.document.clone();
        next.records.push(record(quiet[0], 100_000, 64, false));
        store.commit(next, 1000).unwrap();
        let document = &store.document;
        assert_eq!(document.records.len(), MAX_MARKERS);
        assert_eq!(
            markers(document, quiet[0]) + markers(document, quiet[1]),
            33
        );
        assert_eq!(
            busy.iter().map(|&l| markers(document, l)).sum::<usize>(),
            32 * 31 - 1
        );
    }

    #[test]
    fn e20_the_largest_valid_state_fits_the_storage_ceiling() {
        let owner = Identity::generate().unwrap().id();
        let written = 10_000_000_000_000_000_000;
        let mut document = Document {
            version: 2,
            owner,
            written_at_ms: written,
            trusted_wall_clock: true,
            mailboxes: HashMap::new(),
            invites: Vec::new(),
            labels: HashMap::new(),
            records: Vec::new(),
        };
        let note = "n".repeat(32);
        for index in 0..MAX_INVITES {
            document.invites.push(InviteRecord {
                id: format!("{index:016x}"),
                secret_hash: [255; 32],
                max_labels: MAX_INVITE_LABELS,
                max_wait_ms: Some(MAX_WAIT_MS),
                expires_at_ms: Some(written + MAX_INVITE_TTL_MS),
                note: Some(note.clone()),
            });
        }
        let keys: Vec<_> = (0..MAX_MAILBOXES)
            .map(|index| {
                let key = Identity::generate().unwrap().public_key();
                document.mailboxes.insert(
                    key,
                    MailboxAccount {
                        max_labels: MAX_INVITE_LABELS,
                        max_wait_ms: Some(MAX_WAIT_MS),
                        invite_id: Some(format!("{index:016x}")),
                        note: Some(note.clone()),
                        last_use_ms: Some(written),
                        idle_carried_ms: MAX_IDLE_REMOVAL_MS,
                    },
                );
                key
            })
            .collect();
        let labels: Vec<_> = (0..MAX_LABELS).map(|_| Uuid::new_v4()).collect();
        for (index, &label) in labels.iter().enumerate() {
            document.labels.insert(label, keys[index % MAX_MAILBOXES]);
        }
        let until = written + MAX_WAIT_MS;
        for &label in labels.iter().take(MAX_LIVE / MAX_LABEL_LIVE) {
            for _ in 0..MAX_LABEL_LIVE {
                document
                    .records
                    .push(record(label, until, super::super::MAX_SEALED_BYTES, true));
            }
        }
        for &label in labels.iter().take(MAX_MARKERS / MAX_LABEL_MARKERS) {
            for _ in 0..MAX_LABEL_MARKERS {
                document.records.push(record(label, until, 64, false));
            }
        }
        Store::validate(&document, owner).unwrap();
        let bytes = serde_json::to_vec(&document).unwrap().len();
        assert!(
            bytes <= MAX_FILE_BYTES,
            "largest valid state is {bytes} bytes, over {MAX_FILE_BYTES}"
        );
        eprintln!("largest valid mailbox state: {bytes} bytes of {MAX_FILE_BYTES}");
    }
    const DAY: u64 = 24 * 60 * 60 * 1000;
    const PERIOD: u64 = crate::DEFAULT_IDLE_REMOVAL_MS;
    /// A wall-clock time in 2027, for relays with a trusted clock.
    const WALL: u64 = 1_800_000_000_000;

    fn idle_settings(trusted_wall_clock: bool, idle_removal_ms: u64) -> MailboxConfig {
        MailboxConfig {
            max_wait_ms: 60_000,
            trusted_wall_clock,
            idle_removal_ms,
        }
    }

    fn redeemed(store: &mut Store, now: u64) -> (PublicKey, Uuid) {
        let (_, secret) = store
            .create_invite_at(None, None, true, None, None, now)
            .unwrap();
        let key = Identity::generate().unwrap().public_key();
        let label = Uuid::new_v4();
        store.redeem_invite_at(key, &secret, &[label], now).unwrap();
        (key, label)
    }

    fn last_use(store: &Store, key: PublicKey) -> Option<u64> {
        store.document.mailboxes[&key].last_use_ms
    }

    #[test]
    fn e22_an_unused_mailbox_is_removed_after_the_period_with_its_labels_and_copies() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-e22-a-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        let path = dir.0.join("idle.json");
        let settings = idle_settings(false, PERIOD);
        let mut store = Store::open_at(path.clone(), owner, settings, 0).unwrap();
        let (idle_key, idle_label) = redeemed(&mut store, 0);
        let (used_key, used_label) = redeemed(&mut store, 0);
        // An empty pickup with the mailbox's key is use.
        assert!(
            store
                .pickup_at(used_label, None, 50 * DAY)
                .unwrap()
                .is_none()
        );
        assert_eq!(last_use(&store, used_key), Some(50 * DAY));
        // A sender's deposit is not use.
        assert_eq!(
            store
                .deposit_at(idle_label, copy(), 60_000, 1, PERIOD)
                .unwrap(),
            DepositResult::Stored
        );
        assert_eq!(last_use(&store, idle_key), Some(0));

        assert!(store.remove_idle_at(PERIOD, 0).unwrap().is_empty());
        let removed = store.remove_idle_at(PERIOD + 1, 0).unwrap();
        assert_eq!(
            removed,
            vec![IdleRemoved {
                account: RevokedAccount {
                    public_key: idle_key,
                    node_id: idle_key.node_id(),
                    labels_removed: 1,
                    records_removed: 1,
                },
                idle_ms: PERIOD + 1,
            }]
        );
        assert!(store.key(idle_label).is_err());
        assert!(
            store
                .deposit_at(idle_label, copy(), 60_000, 1, PERIOD + 2)
                .is_err()
        );
        assert_eq!(store.key(used_label).unwrap(), used_key);
        assert_eq!(store.summary()["idle_removed"], 1);
        assert_eq!(store.summary()["idle_removal_ms"], PERIOD);
        drop(store);

        let store = Store::open_at(path, owner, settings, 0).unwrap();
        assert!(!store.document.mailboxes.contains_key(&idle_key));
        assert_eq!(
            store.idle_carried_ms_for_test(used_key),
            PERIOD + 1 - 50 * DAY
        );
    }

    #[test]
    fn e22_idle_removal_can_be_turned_off_and_its_period_is_bounded() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-e22-b-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        let mut store =
            Store::open_at(dir.0.join("off.json"), owner, idle_settings(false, 0), 0).unwrap();
        let (key, _) = redeemed(&mut store, 0);
        assert!(
            store
                .remove_idle_at(10 * crate::MAX_IDLE_REMOVAL_MS, 0)
                .unwrap()
                .is_empty()
        );
        let listed = store.list_accounts().unwrap();
        assert_eq!(listed[0].public_key, key);
        assert_eq!(listed[0].removes_in_ms, None);
        for (idle_removal_ms, valid) in [
            (0, true),
            (DAY - 1, false),
            (DAY, true),
            (crate::MAX_IDLE_REMOVAL_MS, true),
            (crate::MAX_IDLE_REMOVAL_MS + 1, false),
        ] {
            let settings = MailboxConfig {
                max_wait_ms: crate::DEFAULT_WAIT_MS,
                trusted_wall_clock: true,
                idle_removal_ms,
            };
            assert_eq!(settings.validate().is_ok(), valid, "{idle_removal_ms}");
        }
        let defaulted: MailboxConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(defaulted.idle_removal_ms, PERIOD);
    }

    #[test]
    fn e22_the_account_list_shows_idle_time_and_time_left() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-e22-l-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        // Opened 10 days into the store's time; the mailbox was last used at 0.
        let mut store = Store::open_at(
            dir.0.join("list.json"),
            owner,
            idle_settings(false, PERIOD),
            10 * DAY,
        )
        .unwrap();
        let (key, _) = redeemed(&mut store, 0);
        let listed = store.list_accounts().unwrap();
        assert_eq!(listed[0].public_key, key);
        let idle = listed[0].idle_ms;
        assert!((10 * DAY..10 * DAY + 60_000).contains(&idle), "{idle}");
        assert_eq!(listed[0].removes_in_ms, Some(PERIOD - idle));
        let json = serde_json::to_value(&listed[0]).unwrap();
        assert_eq!(json["idle_ms"], idle);
    }

    /// D-14: after each start, nothing is removed as idle until the relay has run 7 days, even a
    /// mailbox already past the period; the list and status show the wait, and a restart starts
    /// a new grace.
    #[test]
    fn d14_nothing_is_removed_as_idle_in_the_first_seven_days_after_a_start() {
        const GRACE: u64 = crate::IDLE_REMOVAL_START_GRACE_MS;
        assert_eq!(GRACE, 7 * DAY);
        let dir = Directory(std::env::temp_dir().join(format!("pw-d14-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        let path = dir.0.join("grace.json");
        let settings = idle_settings(true, PERIOD);
        let mut store = Store::open_at(path.clone(), owner, settings, WALL).unwrap();
        // Last used just over a day past the period ago, as after a long relay outage.
        let (idle_key, _) = redeemed(&mut store, WALL - PERIOD - DAY);
        assert_eq!(last_use(&store, idle_key), Some(WALL - PERIOD - DAY));

        assert!(store.remove_idle().unwrap().is_empty());
        let left = store.idle_grace_left_ms();
        assert!((GRACE - 60_000..=GRACE).contains(&left), "{left}");
        let listed = store.list_accounts().unwrap();
        assert!(
            listed[0].idle_ms > PERIOD + DAY - 1,
            "{}",
            listed[0].idle_ms
        );
        let removes_in = listed[0].removes_in_ms.unwrap();
        assert!(
            (GRACE - 60_000..=GRACE).contains(&removes_in),
            "{removes_in}"
        );
        let starts_in = store.summary()["idle_removal_starts_in_ms"]
            .as_u64()
            .unwrap();
        assert!((GRACE - 60_000..=GRACE).contains(&starts_in), "{starts_in}");
        // Exactly at the end of the grace the mailbox goes; one millisecond before, it stays.
        assert!(store.remove_idle_at(WALL, 1).unwrap().is_empty());
        assert!(store.document.mailboxes.contains_key(&idle_key));
        drop(store);

        // A restart starts a new grace; ending it lets the timer remove the mailbox.
        let mut store = Store::open_at(path.clone(), owner, settings, WALL).unwrap();
        assert!(store.remove_idle().unwrap().is_empty());
        store.end_idle_grace_for_test();
        assert_eq!(store.summary()["idle_removal_starts_in_ms"], 0);
        let removed = store.remove_idle().unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].account.public_key, idle_key);
        assert!(removed[0].idle_ms > PERIOD + DAY - 1);
        assert_eq!(store.summary()["idle_removed"], 1);
        drop(store);

        // With idle removal off there is no wait to show.
        let mut store = Store::open_at(path, owner, idle_settings(true, 0), WALL).unwrap();
        assert_eq!(store.summary()["idle_removal_starts_in_ms"], Value::Null);
    }

    #[test]
    fn d14_the_grace_boundary_is_exact() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-d14-b-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        let mut store = Store::open_at(
            dir.0.join("edge.json"),
            owner,
            idle_settings(false, PERIOD),
            0,
        )
        .unwrap();
        let (key, _) = redeemed(&mut store, 0);
        assert!(store.remove_idle_at(PERIOD + 1, 1).unwrap().is_empty());
        let removed = store.remove_idle_at(PERIOD + 1, 0).unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].account.public_key, key);
    }

    #[test]
    fn e22_mailboxes_from_before_e22_count_as_used_at_the_first_start() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-e22-c-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        let path = dir.0.join("old.json");
        let settings = idle_settings(true, PERIOD);
        let mut store = Store::open_at(path.clone(), owner, settings, WALL).unwrap();
        let (key, _) = redeemed(&mut store, WALL);
        drop(store);
        // Write the file as a build from before E-22 would have: no use time.
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for account in raw["mailboxes"].as_object_mut().unwrap().values_mut() {
            assert!(
                account
                    .as_object_mut()
                    .unwrap()
                    .remove("last_use_ms")
                    .is_some()
            );
        }
        fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();

        let later = WALL + 200 * DAY;
        let mut store = Store::open_at(path.clone(), owner, settings, later).unwrap();
        assert_eq!(last_use(&store, key), Some(later));
        assert!(store.remove_idle_at(later + PERIOD, 0).unwrap().is_empty());
        assert_eq!(
            store.remove_idle_at(later + PERIOD + 1, 0).unwrap().len(),
            1
        );
    }

    #[test]
    fn e22_a_clockless_relay_counts_only_running_time_across_restarts() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-e22-d-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        let path = dir.0.join("clockless.json");
        let settings = idle_settings(false, PERIOD);
        let mut store = Store::open_at(path.clone(), owner, settings, 0).unwrap();
        let (quiet_key, quiet_label) = redeemed(&mut store, 0);
        let (busy_key, busy_label) = redeemed(&mut store, 0);
        store
            .deposit_at(quiet_label, copy(), 60_000, 1, 30 * DAY)
            .unwrap();
        drop(store);

        // The clock starts again at 0, however long the relay was off.
        let mut store = Store::open_at(path.clone(), owner, settings, 0).unwrap();
        for key in [quiet_key, busy_key] {
            assert_eq!(store.idle_carried_ms_for_test(key), 30 * DAY);
            assert_eq!(last_use(&store, key), Some(0));
        }
        // Use clears the carried time.
        assert!(store.pickup_at(busy_label, None, DAY).unwrap().is_none());
        assert_eq!(store.idle_carried_ms_for_test(busy_key), 0);
        assert_eq!(last_use(&store, busy_key), Some(DAY));

        let at = PERIOD - 30 * DAY;
        assert!(store.remove_idle_at(at, 0).unwrap().is_empty());
        let removed = store.remove_idle_at(at + 1, 0).unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].account.public_key, quiet_key);
        assert_eq!(removed[0].idle_ms, PERIOD + 1);
        drop(store);

        let store = Store::open_at(path, owner, settings, 0).unwrap();
        assert_eq!(store.idle_carried_ms_for_test(busy_key), at + 1 - DAY);
    }

    #[test]
    fn e22_a_trusted_clock_that_went_back_keeps_the_idle_time_so_far() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-e22-e-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        let path = dir.0.join("rollback.json");
        let settings = idle_settings(true, PERIOD);
        let mut store = Store::open_at(path.clone(), owner, settings, WALL).unwrap();
        let (key, label) = redeemed(&mut store, WALL);
        store
            .deposit_at(label, copy(), 60_000, 1, WALL + 30 * DAY)
            .unwrap();
        drop(store);

        let back = WALL + 10 * DAY;
        let mut store = Store::open_at(path, owner, settings, back).unwrap();
        assert_eq!(store.idle_carried_ms_for_test(key), 30 * DAY);
        assert_eq!(last_use(&store, key), Some(back));
        let at = back + PERIOD - 30 * DAY;
        assert!(store.remove_idle_at(at, 0).unwrap().is_empty());
        assert_eq!(store.remove_idle_at(at + 1, 0).unwrap().len(), 1);
    }

    #[test]
    fn e22_use_is_written_at_most_once_an_hour() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-e22-f-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        let mut store = Store::open_at(
            dir.0.join("step.json"),
            owner,
            idle_settings(false, PERIOD),
            0,
        )
        .unwrap();
        let (key, label) = redeemed(&mut store, 0);
        assert!(
            store
                .pickup_at(label, None, USE_WRITE_STEP_MS - 1)
                .unwrap()
                .is_none()
        );
        assert_eq!(last_use(&store, key), Some(0));
        assert_eq!(store.document.written_at_ms, 0);
        assert!(
            store
                .pickup_at(label, None, USE_WRITE_STEP_MS)
                .unwrap()
                .is_none()
        );
        assert_eq!(last_use(&store, key), Some(USE_WRITE_STEP_MS));
        assert_eq!(store.document.written_at_ms, USE_WRITE_STEP_MS);
    }

    #[test]
    fn e22_label_requests_from_the_mailbox_key_count_as_use() {
        let dir = Directory(std::env::temp_dir().join(format!("pw-e22-g-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap().id();
        // The store's clock starts 40 days in; the mailboxes were last used at 0.
        let mut store = Store::open_at(
            dir.0.join("labels.json"),
            owner,
            idle_settings(false, PERIOD),
            40 * DAY,
        )
        .unwrap();
        let (listing, _) = redeemed(&mut store, 0);
        let (adding, _) = redeemed(&mut store, 0);
        let (removing, removing_label) = redeemed(&mut store, 0);
        store.list_labels(listing).unwrap();
        store.add_label(adding, Uuid::new_v4()).unwrap();
        store.remove_label(removing, removing_label).unwrap();
        for key in [listing, adding, removing] {
            assert!(last_use(&store, key).unwrap() >= 40 * DAY);
        }
        let stranger = Identity::generate().unwrap().public_key();
        assert_eq!(
            store.list_labels(stranger).unwrap_err(),
            AccountError::MailboxUnknown
        );
    }
}
