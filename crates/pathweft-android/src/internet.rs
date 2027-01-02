//! Android internet lifecycle. Only the worker owns the service. The bridge
//! shares short-lived policy transactions and a summary, never a socket lock.
use super::{Bridge, Response, identity, qr_rows};
use crate::internet_settings::{ADVERTISED_RELAYS, FAILED, Outcome, Policy, approved};
use pathweft_core::{Identity, PublicKey};
use pathweft_node::internet::{
    authorized::StoreRoutes,
    connector::ConnectorMode,
    invites::{ControlWork, Preview},
    journal::Store,
    offers::OfferPolicy as SetupPolicy,
    publisher::MessageStatus,
    qualify::{Qualification, qualify},
    relay_pool::RelayPool,
    service::{InternetService, Relay, Settings, Snapshot},
    transport_store::TransportStore,
    url_policy::ApprovedRelay,
};
use pathweft_node::{DirectNetKind, DirectNetworkFacts, DirectOperator, Request};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    runtime::{Builder, Runtime},
    sync::Notify,
    task::{JoinHandle, JoinSet},
};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn hex(key: &[u8; 32]) -> String {
    use std::fmt::Write;
    key.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}
fn id(s: &str) -> Outcome<[u8; 32]> {
    if s.len() != 64 || !s.is_ascii() {
        return Err("unknown_request");
    }
    let mut k = [0; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| "unknown_request")?;
    }
    Ok(k)
}
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NetworkFacts {
    available: bool,
    handle: String,
    validated: bool,
    captive: bool,
    suspended: bool,
    blocked: bool,
    cellular: bool,
    metered: bool,
    roaming: bool,
    /// Below API 31 the app reports Wi-Fi top-level (used only for loading ahead, D-152).
    #[serde(default)]
    wifi: bool,
    // iroh trial (D-97): the nested `direct` object (step 3, decision 3).
    // Absent below API 31 and without a network; then no facts reach the node.
    #[serde(default)]
    direct: Option<DirectFacts>,
}

impl NetworkFacts {
    /// Wi-Fi that is not metered, for loading contacts' pages ahead (D-152). Above API 31
    /// this comes from the direct-check facts too; below it from the top-level report.
    pub(super) fn unmetered_wifi(&self) -> bool {
        !self.metered && (self.wifi || self.direct.as_ref().is_some_and(|direct| direct.wifi))
    }
}

/// The `direct` object of a network report (step 3, section 4.1). The
/// operator word is one of the fixed `DirectOperator` words: an unknown
/// word refuses the whole report (T2). No address ever appears here.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectFacts {
    wifi: bool,
    vpn: bool,
    v4: bool,
    v6: bool,
    network: u64,
    #[serde(default, deserialize_with = "de_operator_word")]
    operator: Option<DirectOperator>,
}

/// The operator word, matched exactly. The error is a fixed phrase: a
/// stock serde error would repeat the unknown value back (T2).
fn de_operator_word<'de, D>(deserializer: D) -> Result<Option<DirectOperator>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let word = Option::<String>::deserialize(deserializer)?;
    match word.as_deref() {
        None => Ok(None),
        Some("airtel") => Ok(Some(DirectOperator::Airtel)),
        Some("jio") => Ok(Some(DirectOperator::Jio)),
        Some("vi") => Ok(Some(DirectOperator::Vi)),
        Some("bsnl") => Ok(Some(DirectOperator::Bsnl)),
        Some("other") => Ok(Some(DirectOperator::Other)),
        Some(_) => Err(serde::de::Error::custom("unknown direct operator")),
    }
}

/// iroh trial (D-97): map one network report plus the saved internet
/// policy onto the node's direct-check facts. `None` without a network
/// or without a `direct` object; an unreadable policy counts as the
/// default, which allows nothing. The operator word is made in Kotlin
/// (C1); only the fixed word arrives here.
pub(super) fn direct_facts(
    network: Option<&NetworkFacts>,
    dir: &Path,
) -> Option<DirectNetworkFacts> {
    let network = network?;
    let direct = network.direct.as_ref()?;
    let policy = Policy::load(&dir.join("internet")).unwrap_or_default();
    let kind = if network.cellular {
        DirectNetKind::Mobile
    } else if direct.wifi {
        DirectNetKind::Wifi
    } else {
        DirectNetKind::Other
    };
    let operator = if kind == DirectNetKind::Mobile {
        Some(direct.operator.unwrap_or_default())
    } else {
        None
    };
    Some(DirectNetworkFacts {
        kind,
        metered: network.metered,
        roaming: network.roaming,
        vpn: direct.vpn,
        captive: network.captive,
        validated: network.available && network.validated && !network.blocked && !network.suspended,
        internet_chat: policy.enabled,
        operator,
        v4: direct.v4,
        v6: direct.v6,
        network: direct.network,
    })
}
impl NetworkFacts {
    // delivery check (D-94): the bridge reads the reason for the check report.
    pub(super) fn reason(&self) -> &'static str {
        for (condition, reason) in [
            (!self.available, "no_network"),
            (self.blocked, "blocked"),
            (self.captive, "captive"),
            (!self.validated, "not_validated"),
            (self.suspended, "suspended"),
            (self.roaming, "roaming"),
        ] {
            if condition {
                return reason;
            }
        }
        "ok"
    }
}
/// Invite ids the shared pair ledger marks as `on_screen` (made for the Add-a-person screen
/// by `pair_qr_create` or a refresh). Shared links and older links have no such entry.
fn on_screen_invite_ids(path: &Path) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let Ok(bytes) = std::fs::read(path) else {
        return out;
    };
    if bytes.len() > 256 * 1024 {
        return out;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return out;
    };
    if let Some(entries) = value.get("entries").and_then(Value::as_array) {
        for entry in entries {
            if entry.get("kind").and_then(Value::as_str) == Some("on_screen")
                && let Some(id) = entry.get("invite_id").and_then(Value::as_str)
            {
                out.insert(id.to_owned());
            }
        }
    }
    out
}

#[derive(Default)]
struct Summary {
    needed: std::collections::BTreeSet<String>,
    active_bindings: std::collections::BTreeSet<pathweft_core::NodeId>,
    contacts: Vec<Value>,
    invites: Vec<Value>,
    requests: usize,
    changes: usize,
}
async fn summary(store: &TransportStore, at: u64) -> anyhow::Result<Summary> {
    let snap = store.refresh_pins(at).await?;
    let mut out = Summary::default();
    out.needed.extend(snap.introduction_relays);
    for inbox in snap
        .subscriptions
        .iter()
        .chain(&snap.invitations)
        .chain(&snap.pending)
    {
        out.needed.extend(inbox.relays.iter().cloned());
    }
    // One clear state per contact for the person page (D-95): active,
    // setting_up, waiting_for_contact (offered, not yet answered: the
    // contact has internet chat off or an older version),
    // needs_relay_consent, stopped, or not_in_reach.
    let mut states: std::collections::BTreeMap<PublicKey, (&'static str, u64)> =
        std::collections::BTreeMap::new();
    for pin in &snap.stopped {
        states.insert(*pin, ("stopped", 0));
    }
    out.needed.extend(snap.candidate_relays.iter().cloned());
    // An already-active contact stays active (and in reach) while a relay
    // change awaits consent; the change itself still counts below.
    for b in &snap.bindings {
        out.needed.extend(b.remote.relays.iter().cloned());
        let pin = b.remote.identity;
        if !snap.stopped.contains(&pin) && !snap.confirming.contains(&pin) {
            out.active_bindings.insert(pin.node_id());
        }
        states.entry(pin).or_insert((
            if snap.confirming.contains(&pin) {
                "setting_up"
            } else {
                "active"
            },
            b.local.expires.min(b.remote.expires),
        ));
    }
    for pin in &snap.proposed {
        states.entry(*pin).or_insert(("needs_relay_consent", 0));
    }
    for (pin, inbox) in snap.importing.iter().zip(&snap.pending) {
        states.entry(*pin).or_insert(("setting_up", inbox.expires));
    }
    for pin in &snap.incomplete {
        states.entry(*pin).or_insert(("not_in_reach", 0));
    }
    for pin in &snap.offered {
        states.entry(*pin).or_insert(("waiting_for_contact", 0));
    }
    for pin in &snap.pending_offers {
        states.entry(*pin).or_insert(("not_in_reach", 0));
    }
    for (pin, (state, expires)) in states {
        out.contacts.push(
            json!({"public_key":pin,"contact":pin.node_id(),"state":state,"expires":expires}),
        );
    }
    for i in store.invites(at).await? {
        out.requests += i.requests;
        out.invites.push(json!({
            "id": hex(&i.id),
            "requests": i.requests,
            "expires": i.expires,
            "on_screen": i.on_screen,
        }));
    }
    out.changes = store.relay_updates(at).await?.len();
    Ok(out)
}
#[derive(Default)]
struct StatusCache {
    active: Vec<String>,
    service: Snapshot,
    summary: Summary,
    invalid: bool,
    network: String,
    checking: Option<String>,
}
// The store retries introductions and approvals independently. Relay
// confirmations rely on this queue until publication or expiry.
struct Pending {
    pin: PublicKey,
    work: ControlWork,
    expires: u64,
    receipt: Option<tokio::sync::watch::Receiver<bool>>,
}
const PENDING_TTL: u64 = 3600;

#[cfg(test)]
#[test]
fn confirmation_capacity_preserves_unpublished_work() {
    let mut input = Inputs::default();
    let mut senders = Vec::new();
    for _ in 0..32 {
        let (tx, rx) = tokio::sync::watch::channel(false);
        senders.push(tx);
        input.controls.push_back(Pending {
            pin: Identity::generate().unwrap().public_key(),
            work: ControlWork {
                relays: vec![],
                recipient: [0; 32],
                signer: Default::default(),
                body: pathweft_core::internet::records::Body::Update(vec![]),
            },
            expires: 100,
            receipt: Some(rx),
        });
    }
    let new = Identity::generate().unwrap().public_key();
    let existing = input.controls[0].pin;
    assert_eq!(input.reserve_control(new, 1), Err("busy"));
    input.reserve_control(existing, 1).unwrap();
    drop(senders.pop());
    assert_eq!(input.reserve_control(new, 2), Err("busy"));
    assert!(input.controls[31].receipt.is_none());
    let done = senders.pop().unwrap();
    done.send_replace(true);
    drop(done);
    input.reserve_control(new, 3).unwrap();
    assert_eq!(input.controls.len(), 31);
    input.prune_controls(100);
    assert!(input.controls.is_empty());
}

#[cfg(test)]
#[test]
fn group_deliveries_show_only_when_the_node_sends_them_and_never_delivered() {
    use std::collections::BTreeMap;
    let member = Identity::generate().unwrap().public_key().node_id();
    let other = Identity::generate().unwrap().public_key().node_id();
    let message = "ab".repeat(32);
    let mut cache = StatusCache::default();
    let quiet = status(&Policy::default(), None, Some(&cache), &Inputs::default());
    assert!(quiet.get("group_deliveries").is_none());
    cache.service.group_deliveries = Some(BTreeMap::from([(
        message.clone(),
        BTreeMap::from([
            (member, MessageStatus::WaitingForRecipient),
            (other, MessageStatus::Delivered),
        ]),
    )]));
    let shown = status(&Policy::default(), None, Some(&cache), &Inputs::default());
    assert_eq!(
        shown["group_deliveries"][&message][member.to_string()],
        "waiting_for_recipient"
    );
    assert!(
        shown["group_deliveries"][&message]
            .get(other.to_string())
            .is_none()
    );
}

// A node restart must not bypass the app's check or manual sync limits.
#[derive(Default)]
pub(super) struct Limits {
    check: Option<Instant>,
    sync: Option<Instant>,
}
/// Contacts whose automatic internet setup the user stopped, remembered
/// in the internet folder (next to the policy, outside the authorization
/// store) so that "Forget internet setup" does not forget them: turning
/// internet chat on again after a Forget is a fresh yes for everyone
/// else, but a stopped contact stays stopped until "Set up" is tapped.
/// An older binary simply ignores this file.
fn stopped_file(root: &Path) -> Vec<PublicKey> {
    let Ok(bytes) = std::fs::read(root.join("setup-stopped.json")) else {
        return vec![];
    };
    serde_json::from_slice::<Vec<PublicKey>>(&bytes).unwrap_or_default()
}
fn stopped_save(root: &Path, stopped: &[PublicKey]) {
    // Mirrors `Policy::write`: a private temp file, fsync, atomic rename,
    // then the parent directory fsync, so a crash cannot leave a torn or
    // world-readable stopped list behind.
    use std::io::Write;
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(root)?;
        let tmp = root.join("setup-stopped.json.tmp");
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // `O_NOFOLLOW` from libc's values, so no new dependency:
            // ARM/AArch64 Linux & Android use 0o100000; x86/x86_64 Linux &
            // Android use 0o400000; macOS uses 0x0100.
            #[cfg(all(
                any(target_os = "linux", target_os = "android"),
                any(target_arch = "arm", target_arch = "aarch64")
            ))]
            let nofollow: i32 = 0o100000;
            #[cfg(all(
                any(target_os = "linux", target_os = "android"),
                not(any(target_arch = "arm", target_arch = "aarch64"))
            ))]
            let nofollow: i32 = 0o400000;
            #[cfg(target_os = "macos")]
            let nofollow: i32 = 0x0100;
            #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
            let nofollow: i32 = 0;
            options.mode(0o600).custom_flags(nofollow);
        }
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut f = options.write(true).create_new(true).open(&tmp)?;
        f.write_all(&serde_json::to_vec(&stopped)?)?;
        f.sync_all()?;
        std::fs::rename(&tmp, root.join("setup-stopped.json"))?;
        std::fs::File::open(root)?.sync_all()
    };
    let _ = write();
}
/// Persist one pin in `setup-stopped.json` (bounded like the revoked arm).
fn record_setup_stopped_file(root: &Path, public_key: PublicKey) {
    let mut stopped = stopped_file(root);
    if !stopped.contains(&public_key) && stopped.len() < 1024 {
        stopped.push(public_key);
        stopped_save(root, &stopped);
    }
}
/// Running-host form of the same record: the shared stopped list and file
/// plus the live offer policy, so a block or forget stops automatic setup
/// even across a later "Forget internet setup".
pub(super) fn record_setup_stopped(
    root: &Path,
    store: &TransportStore,
    shared: &Shared,
    public_key: PublicKey,
) {
    let mut input = shared.inputs.blocking_lock();
    if !input.stopped_setup.contains(&public_key) && input.stopped_setup.len() < 1024 {
        input.stopped_setup.push(public_key);
    }
    stopped_save(root, &input.stopped_setup);
    let mut policy = store.offer_policy();
    if !policy.stopped.contains(&public_key) {
        policy.stopped.push(public_key);
        store.set_offer_policy(policy);
    }
}
fn clear_stopped(root: &Path, input: &mut Inputs, store: &TransportStore, public_key: PublicKey) {
    let before = input.stopped_setup.len();
    input.stopped_setup.retain(|p| *p != public_key);
    if input.stopped_setup.len() != before {
        stopped_save(root, &input.stopped_setup);
    }
    let mut policy = store.offer_policy();
    let pbefore = policy.stopped.len();
    policy.stopped.retain(|p| *p != public_key);
    if policy.stopped.len() != pbefore {
        store.set_offer_policy(policy);
    }
}

#[derive(Default)]
struct Inputs {
    facts: Option<NetworkFacts>,
    manual: VecDeque<String>,
    sync: bool,
    controls: VecDeque<Pending>,
    /// Contacts stopped for automatic setup (see `stopped_file`).
    stopped_setup: Vec<PublicKey>,
    stopped_loaded: bool,
    closed: bool,
    changed: bool,
    refresh_routes: bool,
    /// Internet chat was just turned on by itself: no automatic relay check
    /// before this moment (D-122).
    hold_checks: Option<Instant>,
    #[cfg(test)]
    lab: std::collections::HashMap<String, u16>,
}
/// The live tests opt in to real public relays with exactly `PW_LIVE_RELAYS=1`.
#[cfg(test)]
pub(super) fn live_relays() -> bool {
    std::env::var("PW_LIVE_RELAYS").as_deref() == Ok("1")
}

impl Inputs {
    fn prune_controls(&mut self, at: u64) {
        self.controls.retain_mut(|c| {
            if c.expires <= at {
                return false;
            }
            if let Some(rx) = &c.receipt {
                // Check closure first so a final success racing shutdown
                // remains visible even after the last sender is gone.
                let closed = rx.has_changed().is_err();
                if *rx.borrow() {
                    return false;
                }
                if closed {
                    c.receipt = None;
                }
            }
            true
        });
    }

    fn reserve_control(&mut self, pin: PublicKey, at: u64) -> Outcome<()> {
        self.prune_controls(at);
        if self.controls.len() >= 32 && !self.controls.iter().any(|c| c.pin == pin) {
            return Err("busy");
        }
        Ok(())
    }

    fn address(&self, url: &str, handle: String) -> Outcome<ApprovedRelay> {
        #[cfg(test)]
        {
            if let Some(port) = self.lab.get(url) {
                return Ok(ApprovedRelay::lab_on(url, *port, handle));
            }
            // The ignored live test opts in to real public relays.
            if live_relays() {
                return approved(url, handle);
            }
            Err("bad_relay_url")
        }
        #[cfg(not(test))]
        approved(url, handle)
    }
}
/// The empty file that says "Forget internet setup" was used (D-122).
const FORGOTTEN: &str = "forgotten";
/// The random wait before the first relay checks after internet chat turned
/// itself on, so that phones turning on together do not check together.
const FIRST_CHECK_SPREAD_SECS: u64 = 60;
fn first_check_delay(random: u64) -> Duration {
    Duration::from_secs(random % FIRST_CHECK_SPREAD_SECS)
}

#[derive(Default)]
pub(super) struct Shared {
    // The synchronous bridge holds this across disk transactions. Runtime
    // workers must yield while waiting for it, including during shutdown.
    inputs: tokio::sync::Mutex<Inputs>,
    cache: Mutex<StatusCache>,
    wake: Notify,
}
impl Shared {
    /// Test only (T8): whether the internet service has been told to end.
    #[cfg(test)]
    pub(super) fn is_closed(&self) -> bool {
        self.inputs.blocking_lock().closed
    }
}
pub(super) struct InternetHost {
    pub(super) store: TransportStore,
    #[cfg(test)]
    journal: Store,
    pub(super) shared: Arc<Shared>,
    task: JoinHandle<()>,
}
pub(super) fn stopped_change(
    dir: &Path,
    id: pathweft_core::NodeId,
    block: bool,
) -> anyhow::Result<bool> {
    let store = TransportStore::new(&dir.join("internet/auth"), Arc::new(identity(dir)?))
        .with_pair_ledger(dir.join("control.sock.pair-invites.json"));
    Builder::new_current_thread().build()?.block_on(async {
        // Also finish a block interrupted before the old binding was withdrawn.
        let known = store.contact_change(id, Some(true)).await?;
        if !block {
            store.contact_change(id, None).await?;
        } else if let Some(pin) = store.known_pin(id).await? {
            // A block also stops automatic setup durably: persist the full
            // key in the stopped file (loaded into the offer policy at the
            // next host start, so it survives "Forget internet setup") and
            // in this store's policy snapshot.
            record_setup_stopped_file(&dir.join("internet"), pin);
            let mut policy = store.offer_policy();
            if !policy.stopped.contains(&pin) {
                policy.stopped.push(pin);
                store.set_offer_policy(policy);
            }
        }
        Ok(known)
    })
}

/// The internet-groups opt-in passed to `InternetHost::start`: a test build
/// passes the bridge's switch, a release build passes a zero-sized marker so
/// the production signature carries no unused switch.
#[cfg(test)]
pub(super) type Groups = bool;
#[cfg(not(test))]
#[derive(Clone, Copy)]
pub(super) struct Groups;

impl InternetHost {
    pub(super) fn withdraw(&self, id: pathweft_core::NodeId) {
        let mut input = self.shared.inputs.blocking_lock();
        input.controls.retain(|c| c.pin.node_id() != id);
        input.refresh_routes = true;
        input.changed = true;
        self.shared.wake.notify_one();
    }

    pub(super) fn start(
        runtime: &Runtime,
        node: &pathweft_node::Node,
        dir: &Path,
        own: Identity,
        facts: Option<NetworkFacts>,
        limits: Arc<Mutex<Limits>>,
        groups: Groups,
    ) -> Self {
        let root = dir.join("internet");
        let journal = Store::new(&root.join("journal"), *own.id().as_bytes());
        #[cfg(test)]
        let test_journal = journal.clone();
        let auth = root.join("auth");
        let store = TransportStore::new(&auth, Arc::new(own))
            .with_pair_ledger(dir.join("control.sock.pair-invites.json"));
        #[cfg(test)]
        let store = store.with_internet_groups(groups).with_group_delay(0);
        #[cfg(not(test))]
        let _ = groups;
        // Clean break (E-132): the start removes the internet authorization folder too. With
        // internet chat still enrolled, enrol again silently, keeping the policy (relays,
        // custom only) and the switch as it is. An auth folder that exists but is damaged
        // stays as it is (needs_enrollment); a person who forgot internet setup is not enrolled.
        let auth_missing = matches!(
            std::fs::symlink_metadata(&auth),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        );
        if auth_missing
            && let Ok(policy) = Policy::load(&root)
            && policy.enrolled
        {
            let _ = runtime.block_on(store.enroll());
        }
        let stopped = stopped_file(&root);
        store.set_offer_policy(SetupPolicy {
            stopped: stopped.clone(),
            ..Default::default()
        });
        let service = InternetService::new(
            node,
            journal,
            Arc::new(StoreRoutes::new(store.clone())),
            now,
        );
        let mut shared = Shared::default();
        shared.inputs.get_mut().facts = facts;
        shared.inputs.get_mut().stopped_setup = stopped;
        shared.inputs.get_mut().stopped_loaded = true;
        let shared = Arc::new(shared);
        let telemetry = node.telemetry_handle();
        let task = runtime.spawn(run(
            shared.clone(),
            service,
            store.clone(),
            root,
            limits,
            telemetry,
        ));
        Self {
            store,
            #[cfg(test)]
            journal: test_journal,
            shared,
            task,
        }
    }
    /// Test only: the journal handle, for reading the publisher and return queues.
    #[cfg(test)]
    pub(super) fn journal(&self) -> Store {
        self.journal.clone()
    }
    pub(super) async fn stop(self) {
        self.shared.inputs.lock().await.closed = true;
        self.shared.wake.notify_one();
        let _ = self.task.await;
    }
    #[cfg(test)]
    pub(super) fn pending_receipt(
        &self,
        pin: PublicKey,
    ) -> Option<tokio::sync::watch::Receiver<bool>> {
        self.shared
            .inputs
            .blocking_lock()
            .controls
            .iter()
            .find(|c| c.pin == pin)?
            .receipt
            .clone()
    }
    #[cfg(test)]
    pub(super) fn lab(&self, urls: std::collections::HashMap<String, u16>) {
        self.shared.inputs.blocking_lock().lab = urls;
    }
}
pub(super) type CheckResult = (String, u64, Option<Qualification>);
pub(super) fn finish_check(root: &Path, shared: &Shared, (url, revision, result): CheckResult) {
    let mut input = shared.inputs.blocking_lock();
    shared.cache.lock().unwrap().checking = None;
    if !input.closed
        && let Ok(mut p) = Policy::load(root)
        && p.enabled
        && p.revision == revision
        && let Some(i) = p.relays.iter().position(|r| r.url == url)
    {
        let before = p.eligible();
        p.relays[i].record(result, now());
        // Only a change of the eligible set is a new revision (and generation).
        if p.eligible() == before {
            let _ = p.write(root);
        } else if p.save(root).is_ok() {
            // A result drained before installation invalidates this pass.
            input.changed = true;
        }
    }
}
#[cfg(test)]
#[test]
fn the_first_checks_wait_under_a_minute() {
    let delays: std::collections::BTreeSet<_> = (0..600).map(first_check_delay).collect();
    assert_eq!(delays.len(), 60);
    assert!(delays.iter().all(|d| *d < Duration::from_secs(60)));
    assert!(first_check_delay(u64::MAX) < Duration::from_secs(60));
}

#[cfg(test)]
#[path = "internet_policy_tests.rs"]
mod policy_tests;

async fn read_policy(shared: &Arc<Shared>, root: &Path) -> Option<(Policy, NetworkFacts, bool)> {
    let shared = shared.clone();
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut input = shared.inputs.blocking_lock();
        if input.closed {
            return None;
        }
        input.changed = false;
        Some((
            Policy::load(&root).unwrap_or_default(),
            input.facts.clone().unwrap_or_default(),
            input.refresh_routes,
        ))
    })
    .await
    .expect("internet policy read failed")
}

async fn persist_check(shared: &Arc<Shared>, root: &Path, done: CheckResult) {
    let shared = shared.clone();
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || finish_check(&root, &shared, done))
        .await
        .expect("internet check transaction failed");
}

async fn run(
    shared: Arc<Shared>,
    mut service: InternetService,
    store: TransportStore,
    root: PathBuf,
    limits: Arc<Mutex<Limits>>,
    telemetry: pathweft_node::TelemetryHandle,
) {
    let mut checks = JoinSet::new();

    let mut refreshed = None;
    let mut reconciled: Option<(u64, u64)> = None;
    let mut reconcile_skipped = (0, 0);
    let mut installed = None;
    let mut check_policy = None;
    loop {
        let Some((p, facts, mut refresh_routes)) = read_policy(&shared, &root).await else {
            break;
        };
        let at = now();
        // Phase 4.1 (R3): a relay our descriptors name left the eligible set,
        // so move those contacts to relays we still watch. The control loop
        // sends the signed updates and retries them until confirmed.
        if p.enabled
            && p.enrolled
            && reconciled.is_none_or(|(v, t)| v != p.revision || at.saturating_sub(t) >= 60)
        {
            if let Ok((_, skipped)) = store
                .reconcile_relays_report(p.eligible(), ADVERTISED_RELAYS, at)
                .await
            {
                let counts = (skipped.invalid_record, skipped.other);
                // Only when the counts change, not on every pass.
                if counts != reconcile_skipped && counts.0 + counts.1 > 0 {
                    eprintln!(
                        "relay reconcile skipped {} contacts (invalid record {}, other {})",
                        counts.0 + counts.1,
                        counts.0,
                        counts.1
                    );
                }
                reconcile_skipped = counts;
            }
            reconciled = Some((p.revision, at));
        }
        let revision = store.revision();
        let mut update = None;
        if p.enrolled && refreshed.is_none_or(|(v, t)| v != revision || at.saturating_sub(t) >= 60)
        {
            // D-90: silently accept held relay changes that only name
            // default relays this policy allows, before they are counted
            // below. The policy snapshot is only used while holding the
            // inputs lock (the bridge commands hold it across their store
            // transactions too, so the lock order is unchanged), and the
            // pass is skipped while a settings change is in flight or the
            // control queue is full, so a confirmation is never dropped.
            // A skipped pass stays unrefreshed and runs on the next loop.
            let mut settled = false;
            {
                let mut input = shared.inputs.lock().await;
                if input.closed {
                    break;
                }
                if !input.changed {
                    input.prune_controls(at);
                    // At most the free places: the store accepts no more
                    // than that, and anything left qualifying stays
                    // proposed (the pass then stays unrefreshed and runs
                    // again on a later loop, not in a busy retry).
                    let free = 32usize.saturating_sub(input.controls.len());
                    if free > 0 {
                        settled = true;
                        if let Ok((works, more)) = store
                            .accept_default_relay_changes(p.default_allowed(), free, at)
                            .await
                        {
                            settled = !more;
                            for (pin, work) in works {
                                input.controls.retain(|c| c.pin != pin);
                                input.controls.push_back(Pending {
                                    pin,
                                    work,
                                    expires: at.saturating_add(PENDING_TTL),
                                    receipt: None,
                                });
                                input.refresh_routes = true;
                                refresh_routes = true;
                            }
                        }
                    }
                }
            }
            update = Some(summary(&store, at).await);
            if settled {
                refreshed = Some((revision, at));
            }
        }
        let (valid, urls, bindings) = {
            let mut cache = shared.cache.lock().unwrap();
            let updated_bindings = if let Some(result) = update {
                cache.invalid = result.is_err();
                cache.summary = result.unwrap_or_default();
                Some(cache.summary.active_bindings.clone())
            } else {
                None
            };
            (
                p.enrolled && !cache.invalid,
                p.active(&cache.summary.needed, at),
                updated_bindings,
            )
        };
        if let Some(bindings) = bindings {
            service.set_internet_bindings(bindings);
        }
        let online = p.enabled && valid && facts.reason() == "ok";
        let key = (p.revision, facts.handle.clone());
        let installation = (key.clone(), urls.clone());
        if !online || check_policy.as_ref() != Some(&key) {
            // Keep results that finished before the change; finish_check
            // still drops them if the revision moved.
            while let Some(result) = checks.try_join_next() {
                if let Ok(done) = result {
                    persist_check(&shared, &root, done).await;
                }
            }
            checks.shutdown().await;
            shared.cache.lock().unwrap().checking = None;
            check_policy = Some(key.clone());
        }
        let connect = online && !urls.is_empty();
        let install = connect && (refresh_routes || installed.as_ref() != Some(&installation));
        // Validate the snapshot and prepare addresses under the same lock.
        let relays = {
            let mut input = shared.inputs.lock().await;
            if input.closed {
                break;
            }
            if input.changed {
                continue;
            }
            input.refresh_routes = false;
            install.then(|| {
                urls.iter()
                    .filter_map(|url| input.address(url, facts.handle.clone()).ok())
                    .map(|address| Relay {
                        address,
                        limits: Default::default(),
                    })
                    .collect()
            })
        };
        if !connect {
            if installed.take().is_some() {
                service.stop().await;
            }
        } else if let Some(relays) = relays {
            let _ = service
                .enable(Settings {
                    generation: p.revision,
                    network: facts.handle.clone(),
                    mode: ConnectorMode::Direct,
                    selection: p.selection(),
                    relays,
                })
                .await;
            installed = Some(installation);
        } else {
            let _ = service.maintain().await;
        }
        // D-95: hand setup the current policy (ready only while actually
        // online, and advertising nothing while offline), then run one
        // pass: remembered offers are used, due offers go to nearby
        // contacts. The store bounds pace and count. The inputs lock is
        // held across installing the policy so a bridge command cannot
        // change the stopped list between the snapshot and the pass (a
        // stale overwrite); it drops before the tick awaits.
        {
            let input = shared.inputs.lock().await;
            if input.closed {
                break;
            }
            if input.changed {
                continue;
            }
            store.set_offer_policy(SetupPolicy {
                ready: online,
                advertised: if online { p.advertised() } else { vec![] },
                default_allowed: p.default_allowed(),
                stopped: input.stopped_setup.clone(),
            });
        }
        if online {
            let _ = service.offer_tick(at).await;
        }
        let sync = {
            let mut input = shared.inputs.lock().await;
            if input.closed {
                break;
            }
            if input.changed {
                continue;
            }
            if online
                && checks.is_empty()
                && limits
                    .lock()
                    .unwrap()
                    .check
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
            {
                input
                    .manual
                    .retain(|url| p.relays.iter().any(|r| r.url == *url && p.allowed(r)));
                let held = input.hold_checks.is_some_and(|t| Instant::now() < t);
                let next = input.manual.pop_front().or_else(|| {
                    p.relays
                        .iter()
                        .find(|r| !held && p.allowed(r) && r.due(at))
                        .map(|r| r.url.clone())
                });
                if let Some(url) = next
                    && let Ok(relay) = input.address(&url, facts.handle.clone())
                {
                    shared.cache.lock().unwrap().checking = Some(url.clone());
                    limits.lock().unwrap().check = Some(Instant::now());
                    #[cfg(test)]
                    let relay = relay.lab_connection();
                    let pool =
                        RelayPool::new(ConnectorMode::Direct, p.revision, facts.handle.clone());
                    let telemetry = telemetry.clone();
                    checks.spawn(async move {
                        let result = qualify(&relay, pool.token(), Default::default(), at)
                            .await
                            .ok();
                        telemetry.record_relay_qualification(result.as_ref());
                        drop(pool);
                        (url, p.revision, result)
                    });
                }
            }
            let status = service.status();
            let at = now();
            input.prune_controls(at);
            if status.enabled {
                for c in input.controls.iter_mut() {
                    if c.receipt.is_none() && c.work.relays.iter().any(|r| urls.contains(r)) {
                        c.receipt = service.track_control_work(&c.work, c.expires).ok();
                    }
                }
            }
            let mut cache = shared.cache.lock().unwrap();
            cache.active = urls;
            cache.network = facts.handle;
            cache.service = status;
            cache.service.enabled
                && std::mem::take(&mut input.sync)
                && limits
                    .lock()
                    .unwrap()
                    .sync
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
        };
        if sync {
            limits.lock().unwrap().sync = Some(Instant::now());
            tokio::select! {
                _=shared.wake.notified()=>{},
                _=tokio::time::timeout(Duration::from_secs(20),service.sync())=>{},
            }
            continue;
        }
        tokio::select! {
            _=shared.wake.notified()=>{},
            _=tokio::time::sleep(Duration::from_secs(5))=>{},
            result=checks.join_next(),if !checks.is_empty()=>match result {
                Some(Ok(done))=>persist_check(&shared,&root,done).await,
                _=>shared.cache.lock().unwrap().checking=None,
            },
        }
    }
    checks.shutdown().await;
    service.stop().await;
    *shared.cache.lock().unwrap() = StatusCache::default();
}

fn state(
    p: &Policy,
    facts: &NetworkFacts,
    cache: Option<&StatusCache>,
    input: &Inputs,
) -> &'static str {
    if !p.enabled {
        return "off";
    }
    let Some(cache) = cache else { return "stopped" };
    if !p.enrolled || cache.invalid {
        return "needs_enrollment";
    }
    if facts.reason() != "ok" {
        return "waiting_network";
    }
    if p.eligible().is_empty() {
        return if cache.checking.is_some()
            || !input.manual.is_empty()
            || p.relays.iter().any(|r| p.allowed(r) && r.due(now()))
        {
            "checking"
        } else {
            "no_relay"
        };
    }
    if cache.service.enabled
        && cache.service.generation == p.revision
        && cache.network == facts.handle
    {
        "on"
    } else {
        "starting"
    }
}
fn status(
    p: &Policy,
    network: Option<&NetworkFacts>,
    cache: Option<&StatusCache>,
    input: &Inputs,
) -> Value {
    let facts = network.cloned().unwrap_or_default();
    let reason = facts.reason();
    let state = state(p, &facts, cache, input);
    let empty = StatusCache::default();
    let c = cache.unwrap_or(&empty);
    let advertised = p.advertised();
    let relays:Vec<_>=p.relays.iter().map(|r|{
        let address=approved(&r.url,String::new()).ok();
        json!({"url":r.url,"host":address.as_ref().map(ApprovedRelay::host),"source":r.source,"verdict":r.check.verdict,"reason":r.check.reason,"checked_at":r.check.at,
            "checking":c.checking.as_ref()==Some(&r.url)||input.manual.contains(&r.url),"retry_after":r.retry.as_ref().map(|retry|retry.after),
            "suspect":r.retry.as_ref().is_some_and(|retry|retry.suspect),
            "in_use":state=="on"&&c.active.contains(&r.url),"advertised":advertised.contains(&r.url)})
    }).collect();
    let mut messages = json!({});
    for (id, s) in &c.service.messages {
        messages[id.to_string()] = json!(message_status(s));
    }
    let mut out = json!({"state":state,"enabled":p.enabled,"custom_only":p.custom_only,"revision":p.revision,
        "network":{"known":network.is_some(),"eligible":reason=="ok","reason":reason},"degraded":c.service.degraded,
        "relays":relays,"contacts":c.summary.contacts,"invites":c.summary.invites,"requests":c.summary.requests,"relay_changes":c.summary.changes,"messages":messages});
    // 5E: present only with internet groups on (the node then sends the map). Never "delivered":
    // a group delivery is known only from the group outbox.
    if let Some(groups) = &c.service.group_deliveries {
        let mut deliveries = serde_json::Map::new();
        for (message, members) in groups {
            let mut row = serde_json::Map::new();
            for (member, status) in members {
                if *status != MessageStatus::Delivered {
                    row.insert(member.to_string(), json!(message_status(status)));
                }
            }
            deliveries.insert(message.clone(), Value::Object(row));
        }
        out["group_deliveries"] = Value::Object(deliveries);
    }
    out
}
fn message_status(status: &MessageStatus) -> &'static str {
    match status {
        MessageStatus::Pending => "pending",
        MessageStatus::WaitingForRecipient => "waiting_for_recipient",
        MessageStatus::Delivered => "delivered",
        MessageStatus::SizeFailure => "size_failure",
        MessageStatus::NoRelayAvailable => "no_relay",
    }
}
fn parse<T: DeserializeOwned>(s: &str) -> Outcome<T> {
    serde_json::from_str(s).map_err(|_| FAILED)
}

fn parse_strict<T: DeserializeOwned>(s: &str) -> Outcome<T> {
    let value: Value = serde_json::from_str(s).map_err(|_| "bad_payload")?;
    if !value.is_object() {
        return Err("bad_payload");
    }
    serde_json::from_value(value).map_err(|_| "bad_payload")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingKey {
    public_key: PublicKey,
}

fn pending_error(op: &str, error: &str) -> &'static str {
    let token = error.trim();
    match op {
        "internet_pending_outgoing" => match token {
            "bad_payload" => "bad_payload",
            "failed" => "failed",
            _ => "failed",
        },
        "internet_pending_finish" => match token {
            "not_on" => "not_on",
            "store_unavailable" => "store_unavailable",
            "bad_payload" => "bad_payload",
            "unknown_pending" => "unknown_pending",
            "not_ready" => "not_ready",
            "expired" => "expired",
            "blocked_or_conflict" => "blocked_or_conflict",
            "too_many_contacts" => "too_many_contacts",
            _ => "failed",
        },
        "internet_pending_cancel" => match token {
            "not_on" => "not_on",
            "store_unavailable" => "store_unavailable",
            "bad_payload" => "bad_payload",
            "unknown_pending" => "unknown_pending",
            "not_cancellable" => "not_cancellable",
            _ => "failed",
        },
        _ => "failed",
    }
}

#[cfg(test)]
pub(super) fn pending_error_for_test(op: &str, error: &str) -> &'static str {
    pending_error(op, error)
}

fn pending_command(bridge: &mut Bridge, op: &str, payload: &str) -> Outcome<Value> {
    let request = match op {
        "internet_pending_outgoing" => {
            let _: Empty = parse_strict(payload)?;
            Request::InternetPendingOutgoing
        }
        "internet_pending_finish" => {
            let PendingKey { public_key } = parse_strict(payload)?;
            Request::InternetPendingFinish { public_key }
        }
        "internet_pending_cancel" => {
            let PendingKey { public_key } = parse_strict(payload)?;
            Request::InternetPendingCancel { public_key }
        }
        _ => return Err(FAILED),
    };
    let host = bridge.host.as_ref().ok_or("not_running")?;
    let response = host.runtime.block_on(host.node.request(request));
    if response.ok {
        Ok(response.result.unwrap_or(json!({})))
    } else {
        Err(pending_error(op, response.error.as_deref().unwrap_or("")))
    }
}

/// The advertised relay list while Internet is switched on and usable for a
/// new pairing invite (contract `on` state). `None` for off, not enrolled,
/// no eligible relay, network not ok or the service not running yet.
pub(super) fn pair_relays_on(bridge: &super::Bridge, dir: &Path) -> Option<Vec<String>> {
    let host = bridge.host.as_ref()?.internet.as_ref()?;
    let p = Policy::load(&dir.join("internet")).ok()?;
    if !p.enabled || !p.enrolled {
        return None;
    }
    let facts = bridge.network.clone().unwrap_or_default();
    if facts.reason() != "ok" {
        return None;
    }
    let cache = host.shared.cache.lock().unwrap();
    if cache.invalid || p.eligible().is_empty() {
        return None;
    }
    if !(cache.service.enabled
        && cache.service.generation == p.revision
        && cache.network == facts.handle)
    {
        return None;
    }
    let relays = p.advertised();
    (!relays.is_empty()).then_some(relays)
}

/// Create a fresh 24 h signed internet invite with its dedicated inbox key and
/// non-zero secret, returning `(link text, invite id, expires)`.
pub(super) fn create_pair_invite(
    runtime: &Runtime,
    host: &InternetHost,
    relays: Vec<String>,
    ttl: u64,
) -> Result<(String, [u8; 32], u64), &'static str> {
    let created = runtime
        .block_on(host.store.invite_create(relays, ttl, now()))
        .map_err(|_| "store_failed")?;
    {
        let mut input = host.shared.inputs.blocking_lock();
        input.refresh_routes = true;
        input.changed = true;
    }
    host.shared.wake.notify_one();
    Ok((created.text.to_string(), created.id, created.expires))
}

/// Wake the internet worker after a pairing command changed an internet invite (for
/// example a new share link created by the node), so it refreshes routes and listens now.
pub(super) fn wake_pair_change(host: &InternetHost) {
    let mut input = host.shared.inputs.blocking_lock();
    input.refresh_routes = true;
    input.changed = true;
    drop(input);
    host.shared.wake.notify_one();
}

/// Close one on-screen invite's relay inbox and wake the internet worker so it
/// is unsubscribed on the next pass. Already-received requests stay approvable (D5).
pub(super) fn close_pair_invite(
    runtime: &Runtime,
    host: &InternetHost,
    invite_id: [u8; 32],
) -> Outcome<()> {
    runtime
        .block_on(host.store.close_invite_inboxes(&[invite_id], now()))
        .map_err(code)?;
    {
        let mut input = host.shared.inputs.blocking_lock();
        input.refresh_routes = true;
        input.changed = true;
    }
    host.shared.wake.notify_one();
    Ok(())
}

macro_rules! request{
    ($name:ident { $($field:ident:$kind:ty),* })=>{
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct $name { $($field:$kind),* }
    }
}
request!(Empty {});
// `mobile_data` is the removed switch (D-121): still accepted, never read.
request!(Configure{revision:u64,enabled:Option<bool>,mobile_data:Option<bool>,custom_only:Option<bool>});
request!(Edit {
    revision: u64,
    url: String
});
request!(Check { url: String });
request!(Reset { enroll: bool });
request!(Revoke { id: String });
request!(Inspect { text: String });
request!(Accept {
    text: String,
    public_key: PublicKey
});
request!(Decide {
    id: String,
    approve: bool
});
request!(Change {
    public_key: PublicKey,
    approve: bool
});
request!(Block {
    public_key: PublicKey,
    block: bool
});
request!(Unblock {
    public_key: PublicKey
});
request!(Setup {
    public_key: PublicKey
});

fn code(e: anyhow::Error) -> &'static str {
    match e.to_string().as_str() {
        "own invite" => "own_invite",
        "pin conflict or blocked" => "blocked_or_conflict",
        "blocked_or_conflict" | "blocked or conflict" => "blocked_or_conflict",
        "too_many_contacts" => "too_many_contacts",
        "pin conflict or existing exchange" | "existing exchange" => "already_connected",
        "unknown request" => "unknown_request",
        "unknown pin" | "no relay change" => "no_relay_change",
        "existing internet state"
        | "internet state unavailable; enrollment required"
        | "invalid internet enrollment" => "needs_enrollment",
        "busy" => "busy",
        _ => FAILED,
    }
}
fn preview(p: &Policy, v: &Preview) -> Value {
    let new: Vec<_> = v.relays.iter().filter(|url| !p.contains(url)).collect();
    json!({"public_key":v.identity,"contact":v.identity.node_id(),"code":v.verification_code,"relays":v.relays,"new_relays":new,"expires":v.expires})
}
fn add_unknown(p: &mut Policy, v: &Preview) -> Outcome<Vec<String>> {
    let mut added = vec![];
    for url in &v.relays {
        if !p.contains(url) {
            p.add(url.clone())?;
            added.push(url.clone())
        }
    }
    Ok(added)
}

pub(super) fn dispatch(bridge: &mut Bridge, dir: &Path, op: &str, payload: &str) -> Response {
    match command(bridge, dir, op, payload) {
        Ok(value) => Response::success(value),
        Err(reason) => Response::failure(format!("internet:{reason}")),
    }
}
fn command(bridge: &mut Bridge, dir: &Path, op: &str, payload: &str) -> Outcome<Value> {
    if payload.len() > 4096 {
        return Err("too_large");
    }
    if bridge.host.is_none() {
        let own = identity(dir).map_err(|_| FAILED)?;
        pathweft_node::storage::start_fresh_node_stores(&dir.join("control.sock"), own.id())
            .map_err(|_| FAILED)?;
    }
    let root = dir.join("internet");
    if op == "internet_reset" {
        let Reset { enroll } = parse(payload)?;
        Policy::load(&root)?;
        let own = identity(dir).map_err(|_| FAILED)?;
        if let Some(h) = bridge.host.as_mut()
            && let Some(old) = h.internet.take()
        {
            h.runtime.block_on(old.stop());
        }
        let result = (|| {
            let mut p = Policy::load(&root)?;
            let store = TransportStore::new(
                &root.join("auth"),
                Arc::new(identity(dir).map_err(|_| FAILED)?),
            )
            .with_pair_ledger(dir.join("control.sock.pair-invites.json"));
            let temp;
            let rt = if let Some(h) = &bridge.host {
                &h.runtime
            } else {
                temp = Builder::new_current_thread().build().map_err(|_| FAILED)?;
                &temp
            };
            rt.block_on(store.destroy()).map_err(code)?;
            match std::fs::remove_dir_all(root.join("journal")) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(FAILED),
                _ => {}
            }
            if enroll {
                rt.block_on(store.enroll()).map_err(code)?;
            }
            p.enabled = enroll;
            p.enrolled = enroll;
            if !enroll {
                std::fs::create_dir_all(&root).map_err(|_| FAILED)?;
                std::fs::write(root.join(FORGOTTEN), b"").map_err(|_| FAILED)?;
            }
            Ok(json!({"enrolled":enroll,"revision":p.save(&root)?}))
        })();
        let groups = bridge.groups_opt_in();
        if let Some(h) = bridge.host.as_mut() {
            let internet = InternetHost::start(
                &h.runtime,
                &h.node,
                dir,
                own,
                bridge.network.clone(),
                bridge.internet_limits.clone(),
                groups,
            );
            h.internet = Some(internet);
        }
        return result;
    }
    if matches!(
        op,
        "internet_pending_outgoing" | "internet_pending_finish" | "internet_pending_cancel"
    ) {
        return pending_command(bridge, op, payload);
    }
    let host = bridge.host.as_ref().and_then(|h| h.internet.as_ref());
    let fallback = Shared::default();
    let shared = host.map_or(&fallback, |h| h.shared.as_ref());
    let mut input = shared.inputs.blocking_lock();
    if !input.stopped_loaded {
        input.stopped_setup = stopped_file(&root);
        input.stopped_loaded = true;
    }
    let mut p = match Policy::load(&root) {
        Err("settings_newer") if matches!(op, "internet_status" | "internet_network") => {
            Policy::default()
        }
        result => result?,
    };
    let facts = bridge.network.clone().unwrap_or_default();
    match op {
        "internet_status" => {
            parse::<Empty>(payload)?;
            let cache = shared.cache.lock().unwrap();
            let mut answer = status(&p, bridge.network.as_ref(), host.map(|_| &*cache), &input);
            drop(cache);
            let on_screen = on_screen_invite_ids(&dir.join("control.sock.pair-invites.json"));
            if let Some(rows) = answer.get_mut("invites").and_then(Value::as_array_mut) {
                for row in rows {
                    let id = row.get("id").and_then(Value::as_str).unwrap_or("");
                    row["on_screen"] = json!(on_screen.contains(id));
                }
            }
            return Ok(answer);
        }
        "internet_network" => {
            let report: NetworkFacts = parse(payload)?;
            let reason = report.reason();
            bridge.network = Some(report.clone());
            input.facts = Some(report);
            input.changed = true;
            shared.wake.notify_one();
            return Ok(json!({"eligible":reason=="ok","reason":reason}));
        }
        "internet_relay_add" | "internet_relay_remove" => {
            let Edit { revision, url } = parse(payload)?;
            p.require(revision)?;
            if op == "internet_relay_add" {
                p.add(url)?
            } else {
                p.remove(&url)?;
                input.manual.retain(|v| v != &url);
            }
            let revision = p.save(&root)?;
            input.changed = true;
            shared.wake.notify_one();
            return Ok(json!({"revision":revision}));
        }
        "internet_relay_check" | "internet_sync" => {
            if op == "internet_sync" {
                parse::<Empty>(payload)?;
                input.sync = true;
            } else {
                let Check { url } = parse(payload)?;
                if !p.enabled {
                    return Err("off");
                }
                if facts.reason() != "ok" {
                    return Err("no_network");
                }
                if !p.relays.iter().any(|r| r.url == url && p.allowed(r)) {
                    return Err("no_relay");
                }
                if !input.manual.contains(&url)
                    && shared.cache.lock().unwrap().checking.as_ref() != Some(&url)
                {
                    input.manual.push_back(url);
                }
            }
            host.ok_or("stopped")?;
            input.changed = true;
            shared.wake.notify_one();
            return Ok(json!({"queued":true}));
        }
        "internet_invite_create"
        | "internet_invite_accept"
        | "internet_request_decide"
        | "internet_relay_change_decide" => {
            let cache = shared.cache.lock().unwrap();
            if state(&p, &facts, host.map(|_| &*cache), &input) != "on" {
                return Err("not_on");
            }
        }
        _ => {}
    }
    let temp;
    let (rt, store) = if let (Some(h), Some(internet)) = (&bridge.host, host) {
        (&h.runtime, internet.store.clone())
    } else {
        temp = Builder::new_current_thread().build().map_err(|_| FAILED)?;
        (
            &temp,
            TransportStore::new(
                &root.join("auth"),
                Arc::new(identity(dir).map_err(|_| FAILED)?),
            )
            .with_pair_ledger(dir.join("control.sock.pair-invites.json")),
        )
    };
    if op == "internet_configure" {
        let Configure {
            revision,
            enabled,
            custom_only,
            mobile_data: _old_switch,
        } = parse(payload)?;
        p.require(revision)?;
        if enabled.is_none() && custom_only.is_none() {
            return Err(FAILED);
        }
        if let Some(v) = enabled {
            if v && !p.enrolled {
                match rt.block_on(store.enroll()).map_err(code) {
                    Ok(()) => p.enrolled = true,
                    Err("needs_enrollment") => {}
                    Err(e) => return Err(e),
                }
            }
            p.enabled = v;
            if !v {
                input.manual.clear();
                input.sync = false;
            }
        }
        if let Some(v) = custom_only {
            p.custom_only = v
        }
        let revision = p.save(&root)?;
        input.changed = true;
        shared.wake.notify_one();
        return Ok(json!({"revision":revision}));
    }
    // D-122: internet chat turns on by itself once, for a person who never
    // chose. The host asks only after the person agreed to the terms.
    if op == "internet_default_on" {
        parse::<Empty>(payload)?;
        // Turning the switch off leaves `enrolled` set. "Forget internet setup"
        // does not: it leaves its mark, and before 0.3.24 only the relay check
        // results, which are written only while the switch is on. A revision
        // alone says nothing (other settings save it too). A settings file that
        // could not be read may have said off.
        if p.enabled
            || p.enrolled
            || p.was_checked()
            || root.join(FORGOTTEN).exists()
            || root.join("settings.json.bad").exists()
        {
            return Ok(json!({"turned_on":false}));
        }
        // Disk only, so it works without a network. The worker checks the
        // relays once there is one.
        match rt.block_on(store.enroll()).map_err(code) {
            Ok(()) => {}
            // An earlier attempt enrolled and could not save the settings.
            Err("needs_enrollment") if rt.block_on(store.invites(now())).is_ok() => {}
            Err("needs_enrollment") => return Ok(json!({"turned_on":false})),
            Err(e) => return Err(e),
        }
        p.enabled = true;
        p.enrolled = true;
        let revision = p.save(&root)?;
        #[cfg(not(test))]
        {
            let mut random = [0; 8];
            random.copy_from_slice(&pathweft_core::random_secret()[..8]);
            input.hold_checks =
                Some(Instant::now() + first_check_delay(u64::from_le_bytes(random)));
        }
        input.changed = true;
        shared.wake.notify_one();
        return Ok(json!({"turned_on":true,"revision":revision}));
    }
    let at = now();
    let inspect = |text: &str| {
        let offline = host.is_none() || !p.enrolled && !p.enabled;
        if offline {
            let i = pathweft_core::internet::records::InternetInvite::import(text, at)
                .map_err(|_| "bad_invite")?;
            let owner = identity(dir).map_err(|_| FAILED)?;
            if super::BlockList::open(&dir.join("control.sock"), owner.id())
                .map_err(|_| FAILED)?
                .contains(&i.identity.node_id())
            {
                return Err("blocked_or_conflict");
            }
        }
        if !p.enrolled && !p.enabled {
            let i = pathweft_core::internet::records::InternetInvite::import(text, at)
                .map_err(|_| "bad_invite")?;
            let owner = identity(dir).map_err(|_| FAILED)?.public_key();
            if owner == i.identity {
                return Err("own_invite");
            }
            return Ok(Preview {
                identity: i.identity,
                verification_code: pathweft_core::verification_code(&owner, &i.identity)
                    .map_err(|_| FAILED)?,
                relays: i.relays,
                expires: i.expires,
            });
        }
        rt.block_on(store.invite_inspect(text, at))
            .map_err(|e| match code(e) {
                FAILED => "bad_invite",
                other => other,
            })
    };
    let mut added = vec![];
    let mut work = None;
    let result = match op {
        "internet_invite_create" => {
            parse::<Empty>(payload)?;
            let relays = p.advertised();
            let invite = rt
                .block_on(store.invite_create(relays.clone(), 86400, at))
                .map_err(code)?;
            json!({"id":hex(&invite.id),"text":invite.text.as_str(),"qr":qr_rows(&invite.text).map_err(|_|FAILED)?,"expires":invite.expires,"relays":relays})
        }
        "internet_invite_revoke" => {
            let Revoke { id: key } = parse(payload)?;
            rt.block_on(store.invite_revoke(id(&key)?, at))
                .map_err(code)?;
            json!({"revoked":true})
        }
        "internet_invite_inspect" => {
            let Inspect { text } = parse(payload)?;
            preview(&p, &inspect(&text)?)
        }
        "internet_invite_accept" => {
            let Accept { text, public_key } = parse(payload)?;
            let v = inspect(&text)?;
            if v.identity != public_key {
                return Err("blocked_or_conflict");
            }
            input.reserve_control(public_key, at)?;
            added = add_unknown(&mut p, &v)?;
            work = Some((
                public_key,
                rt.block_on(store.invite_accept_with_consent(
                    &text,
                    public_key,
                    p.advertised(),
                    at,
                ))
                .map_err(code)?,
            ));
            clear_stopped(&root, &mut input, &store, public_key);
            json!({"contact":public_key.node_id(),"public_key":public_key,"added_relays":added})
        }
        "internet_requests" => {
            parse::<Empty>(payload)?;
            let rows: Vec<_> = rt
                .block_on(store.requests(at))
                .map_err(code)?
                .into_iter()
                .map(|r| {
                    let mut row = preview(&p, &r.preview);
                    row["id"] = json!(hex(&r.id));
                    row["invite"] = json!(hex(&r.invite));
                    row
                })
                .collect();
            json!({"requests":rows})
        }
        "internet_request_decide" => {
            let Decide { id: key, approve } = parse(payload)?;
            let key = id(&key)?;
            if approve {
                let v = rt
                    .block_on(store.requests(at))
                    .map_err(code)?
                    .into_iter()
                    .find(|r| r.id == key)
                    .ok_or("unknown_request")?
                    .preview;
                input.reserve_control(v.identity, at)?;
                added = add_unknown(&mut p, &v)?;
                work = Some((
                    v.identity,
                    rt.block_on(store.request_approve(key, at)).map_err(code)?,
                ));
                clear_stopped(&root, &mut input, &store, v.identity);
                json!({"approved":true,"contact":v.identity.node_id(),"public_key":v.identity,"added_relays":added})
            } else {
                rt.block_on(store.request_decide(key, None, at))
                    .map_err(code)?;
                json!({"approved":false,"added_relays":[]})
            }
        }
        "internet_relay_changes" => {
            parse::<Empty>(payload)?;
            let rows: Vec<_> = rt
                .block_on(store.relay_updates(at))
                .map_err(code)?
                .iter()
                .map(|v| preview(&p, v))
                .collect();
            json!({"changes":rows})
        }
        "internet_relay_change_decide" => {
            let Change {
                public_key,
                approve,
            } = parse(payload)?;
            if approve {
                let v = rt
                    .block_on(store.relay_updates(at))
                    .map_err(code)?
                    .into_iter()
                    .find(|v| v.identity == public_key)
                    .ok_or("no_relay_change")?;
                input.reserve_control(public_key, at)?;
                added = add_unknown(&mut p, &v)?;
            }
            work = rt
                .block_on(store.relay_update_decide(public_key, approve, at))
                .map_err(code)?
                .map(|w| (public_key, w));
            if approve && work.is_none() {
                return Err("no_relay_change");
            }
            if approve {
                clear_stopped(&root, &mut input, &store, public_key);
            }
            json!({"approved":approve,"added_relays":added})
        }
        "internet_contact_revoke" => {
            let Block { public_key, block } = parse(payload)?;
            rt.block_on(store.revoke_contact(public_key, block))
                .map_err(code)?;
            input.controls.retain(|c| c.pin != public_key);
            // Stop (and block) is remembered for automatic setup, in the
            // store and in the list that survives a Forget.
            if !input.stopped_setup.contains(&public_key) && input.stopped_setup.len() < 1024 {
                input.stopped_setup.push(public_key);
            }
            stopped_save(&root, &input.stopped_setup);
            let mut policy = store.offer_policy();
            if !policy.stopped.contains(&public_key) {
                policy.stopped.push(public_key);
            }
            store.set_offer_policy(policy);
            json!({"revoked":true})
        }
        "internet_contact_setup" => {
            let Setup { public_key } = parse(payload)?;
            if bridge.host.is_none() {
                let owner = identity(dir).map_err(|_| FAILED)?;
                if super::BlockList::open(&dir.join("control.sock"), owner.id())
                    .map_err(|_| FAILED)?
                    .contains(&public_key.node_id())
                {
                    return Err("blocked_or_conflict");
                }
            }
            // The user's explicit "set up": validate and clear the store stop
            // first (so a refused setup leaves `setup-stopped.json` intact),
            // then clear the local stopped list and ask for an attempt now.
            rt.block_on(store.setup_clear_stop(public_key))
                .map_err(code)?;
            clear_stopped(&root, &mut input, &store, public_key);
            let attempted = match bridge.host.as_ref() {
                Some(h) => rt
                    .block_on(h.node.internet_offer_setup_now(public_key))
                    .map_err(|_| FAILED)?,
                None => false,
            };
            json!({"public_key":public_key,"attempted":attempted})
        }
        "internet_contact_unblock" => {
            let Unblock { public_key } = parse(payload)?;
            rt.block_on(store.unblock(public_key)).map_err(code)?;
            json!({"unblocked":true})
        }
        _ => return Err(FAILED),
    };
    // The store change is committed: queue its confirmation even if saving
    // the added relays fails below.
    if let Some((pin, work)) = work {
        input.controls.retain(|c| c.pin != pin);
        input.controls.push_back(Pending {
            pin,
            work,
            expires: now().saturating_add(PENDING_TTL),
            receipt: None,
        });
    }
    if !added.is_empty() {
        p.save(&root)?;
    }
    if !matches!(
        op,
        "internet_invite_inspect" | "internet_requests" | "internet_relay_changes"
    ) {
        // Install newly authorized inboxes before sending immediate controls.
        input.refresh_routes = true;
        input.changed = true;
        shared.wake.notify_one();
    }
    Ok(result)
}

#[cfg(test)]
#[test]
fn summary_needed_includes_candidate_relays() {
    use pathweft_core::internet::nip59;
    use pathweft_node::internet::{core_adapter::CoreEventVerifier, relay_session::EventVerifier};
    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        const NOW: u64 = 1_800_000_000;
        let relays = vec!["wss://a.org/".to_string()];
        let cand = vec!["wss://cand.example.org/".to_string()];
        let root = std::env::temp_dir().join(format!("pw-android-e90r3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (ia, ib) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let apin = ia.public_key();
        let (sa, sb) = (
            TransportStore::new(&root, Arc::new(ia)),
            TransportStore::new(&root, Arc::new(ib)),
        );
        // Two stores share the root; identities differ, so directories differ.
        sa.enroll().await.unwrap();
        sb.enroll().await.unwrap();
        async fn deliver(store: &TransportStore, w: &ControlWork, at: u64) -> Option<ControlWork> {
            let (tx, mut rx) = tokio::sync::mpsc::channel(1);
            let v = CoreEventVerifier::live(store.clone(), tx);
            let gift = nip59::wrap(&w.signer, &w.recipient, &w.body, at).unwrap();
            let event: Value = serde_json::from_str(gift.event_json().unwrap()).unwrap();
            assert!(v.verify(event, at).await.unwrap().is_none());
            store
                .receive(rx.try_recv().unwrap(), false, at)
                .await
                .unwrap()
        }
        // Pair A-B.
        let invite = sa.invite_create(relays.clone(), 3600, NOW).await.unwrap();
        let intro = sb
            .invite_accept(&invite.text, apin, relays.clone(), NOW)
            .await
            .unwrap();
        deliver(&sa, &intro, NOW).await;
        let req = sa.requests(NOW).await.unwrap()[0].id;
        let approval = sa
            .request_decide(req, Some(relays.clone()), NOW)
            .await
            .unwrap()
            .unwrap();
        // Rule A (D-142): the verified Approval only stores ReadyToFinishInternet; a send-consent
        // request finishes automatically, while an old request waits for the explicit finish; nothing is
        // pinned or bound until the explicit finish call.
        assert!(deliver(&sb, &approval, NOW).await.is_none());
        assert!(sb.snapshot(NOW).await.unwrap().bindings.is_empty());
        assert_eq!(sb.pending_outgoing(NOW).await.unwrap().ready.len(), 1);
        sb.finish_pending(apin, NOW).await.unwrap();
        let confirm = sb.retries(NOW).await.unwrap();
        assert_eq!(confirm.len(), 1, "one confirmation after finish");
        deliver(&sa, &confirm[0], NOW).await;
        // Second invite: B advertises a candidate-only relay; approved, never delivered.
        let invite2 = sa.invite_create(relays.clone(), 60, NOW).await.unwrap();
        let intro2 = sb
            .invite_accept(&invite2.text, apin, cand.clone(), NOW)
            .await
            .unwrap();
        deliver(&sa, &intro2, NOW).await;
        let req2 = sa.requests(NOW).await.unwrap()[0].id;
        let _approval2 = sa
            .request_decide(req2, Some(relays.clone()), NOW)
            .await
            .unwrap()
            .unwrap();
        let now = invite2.expires + 10;
        sa.retries(now).await.unwrap(); // saved restore; candidate exists on A
        let snap = sa.snapshot(now).await.unwrap();
        assert_eq!(snap.candidate_relays, cand);
        assert_ne!(snap.bindings[0].remote.relays, cand);
        let sum = summary(&sa, now).await.unwrap();
        assert!(
            sum.needed.contains("wss://cand.example.org/"),
            "needed includes candidate relays"
        );
        let _ = std::fs::remove_dir_all(&root);
    });
}
