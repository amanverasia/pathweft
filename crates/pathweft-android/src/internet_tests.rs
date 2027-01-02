use super::*;
use internet_settings::Policy;
use pathweft_node::internet::{
    checkpoint::{Partition, Scan},
    connector::{ConnectorMode, DirectConnector, RelayConnector},
    core_adapter::CoreAuthSigner,
    journal::{Delivery, IngressDispatcher, Pending, Store, VerifiedWork, WorkJournal},
    lab::LabRelay,
    qualify::Qualification,
    relay_pool::RelayPool,
    relay_session::{EventVerifier, Ingress, Limits, NostrSigner, Reply, Session},
    url_policy::ApprovedRelay,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::atomic::Ordering,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
#[track_caller]
fn wait(mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(50),
            "condition timed out"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}
/// One overall limit for a live run: a total deadline and caps on attempted
/// publications (non-direct, direct). The mock run passes `none()`, so its
/// behaviour is unchanged.
struct RunLimit {
    deadline: Option<Instant>,
    publications: Option<(usize, usize)>,
}

impl RunLimit {
    fn none() -> Self {
        Self {
            deadline: None,
            publications: None,
        }
    }
    /// Ten minutes for the whole live run, at most 120 non-direct attempted
    /// publications, and `direct_publication_cap(3, 3)` for one-to-one
    /// `Features` sends. Run 4 finished with 22 accepted sends in total
    /// (pairing included, before `Features` used the internet), so 120 leaves
    /// room for roughly five times that many attempts, retries and
    /// acknowledgements, while the separate direct cap bounds `Features`
    /// traffic without loosening the 120 cap. The cap covers the publisher's
    /// book only: the relay approval check writes one synthetic event per
    /// unchecked relay outside it (qualify.rs).
    fn live() -> Self {
        Self {
            deadline: Some(Instant::now() + Duration::from_secs(600)),
            publications: Some((120, direct_publication_cap(3, 3))),
        }
    }
    /// The seconds a step may wait: its own limit or what is left of the total.
    fn secs(&self, secs: u64) -> u64 {
        match self.deadline {
            Some(deadline) => {
                secs.min(deadline.saturating_duration_since(Instant::now()).as_secs())
            }
            None => secs,
        }
    }
    /// Whether a run limit asks for publication counts at all.
    fn counts(&self) -> bool {
        self.publications.is_some()
    }
    /// Panics, naming only the step, when the total deadline has passed.
    #[track_caller]
    fn check_time(&self, step: &str) {
        if let Some(deadline) = self.deadline {
            assert!(Instant::now() < deadline, "timed out waiting for {step}");
        }
    }
    /// Panics, naming only the step, when either publication cap is exceeded.
    #[track_caller]
    fn check_publications(&self, step: &str, counts: AttemptCounts) {
        if let Some((cap, direct_cap)) = self.publications
            && let Err(over) = check_publication_caps(counts, cap, direct_cap)
        {
            panic!("{over} waiting for {step}");
        }
    }
    #[track_caller]
    fn check(&self, step: &str, counts: AttemptCounts) {
        self.check_time(step);
        self.check_publications(step, counts);
    }
}

/// A bounded wait that names the step it is waiting for.
#[track_caller]
fn wait_step(step: &str, secs: u64, mut f: impl FnMut() -> bool) {
    wait_step_limited(&RunLimit::none(), step, secs, || {
        (f(), AttemptCounts::default())
    });
}

/// As `wait_step`, but the predicate also returns the publications so far, and
/// the run limit is checked on every pass.
#[track_caller]
fn wait_step_limited(
    limit: &RunLimit,
    step: &str,
    secs: u64,
    mut f: impl FnMut() -> (bool, AttemptCounts),
) {
    let start = Instant::now();
    let allowed = limit.secs(secs);
    loop {
        let (done, publications) = f();
        limit.check(step, publications);
        if done {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(allowed),
            "timed out after {allowed}s waiting for {step}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}
struct Lab {
    relays: Vec<LabRelay>,
    _rt: Runtime,
}
impl Lab {
    fn new() -> Self {
        let rt = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let relays = rt.block_on(async { vec![LabRelay::new().await, LabRelay::new().await] });
        Self { relays, _rt: rt }
    }
    fn attempts(&self) -> usize {
        self.relays
            .iter()
            .map(|r| r.attempts.load(Ordering::Relaxed))
            .sum()
    }
    fn active(&self) -> usize {
        self.relays
            .iter()
            .map(|r| r.active.load(Ordering::Relaxed))
            .sum()
    }
}
struct Phone {
    b: Bridge,
    dir: PathBuf,
    own: Value,
}
impl Drop for Phone {
    fn drop(&mut self) {
        let _ = self.b.dispatch(&self.dir, "stop", "{}");
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Phone {
    fn new() -> Self {
        let mut s = Self {
            dir: std::env::temp_dir().join(format!("pw-android-{}", Uuid::new_v4())),
            b: Bridge::default(),
            own: Value::Null,
        };
        s.own = s.call("identity", json!({}));
        let own_id = identity(&s.dir).unwrap().id();
        storage::start_fresh_node_stores(&s.dir.join("control.sock"), own_id).unwrap();
        s
    }
    fn call(&mut self, op: &str, v: Value) -> Value {
        let r = self.b.dispatch(&self.dir, op, &v.to_string()).unwrap();
        assert!(r.ok, "{op} failed");
        r.result.unwrap()
    }
    fn err(&mut self, op: &str, v: Value, expected: &str) {
        let r = self.b.dispatch(&self.dir, op, &v.to_string()).unwrap();
        assert!(r.error.unwrap() == format!("internet:{expected}"));
    }
    fn status(&mut self) -> Value {
        self.call("internet_status", json!({}))
    }
    fn network(&mut self, handle: &str, roaming: bool) {
        self.call("internet_network",json!({"available":true,"handle":handle,"validated":true,"captive":false,"blocked":false,"suspended":false,"roaming":roaming,"metered":false,"cellular":false}));
    }
    fn enable(&mut self, v: bool) {
        let rev = self.status()["revision"].clone();
        self.call("internet_configure", json!({"revision":rev,"enabled":v}));
    }
    fn start(&mut self) {
        self.call("start", json!({"listen":"127.0.0.1:0","discovery":false}));
    }
    fn setup(lab: &Lab, open: bool) -> Self {
        Self::setup_ordered(lab, open, 0..lab.relays.len())
    }
    fn setup_ordered(lab: &Lab, open: bool, order: impl IntoIterator<Item = usize>) -> Self {
        Self::setup_with(lab, open, order, false)
    }
    /// As `setup`, with the internet-groups features on (test-only opt-in, D-87).
    fn setup_groups(lab: &Lab, open: bool) -> Self {
        Self::setup_with(lab, open, 0..lab.relays.len(), true)
    }
    fn setup_with(
        lab: &Lab,
        open: bool,
        order: impl IntoIterator<Item = usize>,
        internet_groups: bool,
    ) -> Self {
        let mut s = Self::new();
        if internet_groups {
            s.b.internet_groups(true);
        }
        let root = s.dir.join("internet");
        let mut p = Policy::load(&root).unwrap();
        p.custom_only = true;
        let mut map = std::collections::HashMap::new();
        for i in order {
            let r = &lab.relays[i];
            let url = format!("wss://relay-{i}.example.org/");
            p.add(url.clone()).unwrap();
            if open {
                p.relays
                    .last_mut()
                    .unwrap()
                    .record(Some(Qualification::Open), now());
            }
            map.insert(url, r.port);
        }
        p.save(&root).unwrap();
        s.start();
        s.b.host
            .as_ref()
            .unwrap()
            .internet
            .as_ref()
            .unwrap()
            .lab(map);
        s.network("1", false);
        s
    }
    fn online(lab: &Lab) -> Self {
        let mut s = Self::setup(lab, true);
        s.enable(true);
        wait(|| s.status()["state"] == "on");
        s
    }
    fn create(&mut self) -> Value {
        self.call("internet_invite_create", json!({}))
    }
    fn rows(&mut self, peer: &Phone) -> Value {
        self.call("personal_messages", json!({"contact":peer.own["id"]}))["messages"].clone()
    }
    /// Test-only opt-in to internet groups; call before `start`.
    fn internet_groups(&mut self) {
        self.b.internet_groups(true);
    }
    /// A7: hold internet membership summary starts.
    fn hold_internet_starts(&self, hold: bool) {
        self.b.hold_internet_starts(hold);
    }
    /// Cancel the group control rows queued by local membership writes.
    fn cancel_group_logs(&self) -> usize {
        self.b.cancel_group_logs()
    }
}
#[test]
fn all_open_defaults_create_invite_in_canonical_order() {
    let lab = Lab::new();
    let mut phone = Phone::new();
    let root = phone.dir.join("internet");
    let mut policy = Policy::load(&root).unwrap();
    let mut map = std::collections::HashMap::new();
    for (i, relay) in policy.relays.iter_mut().enumerate() {
        relay.record(Some(Qualification::Open), now());
        map.insert(relay.url.clone(), lab.relays[i % lab.relays.len()].port);
    }
    policy.save(&root).unwrap();
    phone.start();
    phone
        .b
        .host
        .as_ref()
        .unwrap()
        .internet
        .as_ref()
        .unwrap()
        .lab(map);
    phone.network("1", false);
    phone.enable(true);
    wait(|| phone.status()["state"] == "on");
    let invite = phone.create();
    let mut expected = policy.eligible();
    expected.truncate(3);
    expected.sort();
    assert!(invite["relays"] == json!(expected));
    assert!(!invite["qr"].as_array().unwrap().is_empty());
}

#[test]
fn off_makes_no_connections() {
    let lab = Lab::new();
    let mut a = Phone::setup(&lab, false);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(a.status()["state"], "off");
    for r in &lab.relays {
        assert_eq!(r.connections.load(Ordering::Relaxed), 0);
    }
}
#[test]
fn turns_on_by_itself_once_and_without_a_network() {
    let mut a = Phone::new();
    a.start();
    // No network report at all: the switch goes on, saved, and waits.
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], true);
    let status = a.status();
    assert_eq!(status["enabled"], true);
    assert_eq!(status["state"], "waiting_network");
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], false);
    assert_eq!(a.status()["revision"], status["revision"]);
    // The network arrives later and the worker goes on from there. A test
    // build has no address for a default relay, so nothing is contacted.
    a.network("1", false);
    wait(|| a.status()["state"] == "checking");
}
#[test]
fn turned_off_by_choice_stays_off_after_restart_and_forgetting() {
    let mut a = Phone::new();
    a.start();
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], true);
    a.enable(false);
    a.call("stop", json!({}));
    a.start();
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], false);
    assert_eq!(a.status()["enabled"], false);
    // "Forget internet setup" leaves it off too, also after another start.
    a.call("internet_reset", json!({"enroll":false}));
    a.call("stop", json!({}));
    a.start();
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], false);
    assert_eq!(a.status()["enabled"], false);
}
#[test]
fn saved_off_settings_keep_their_choice() {
    let file = |enrolled, revision, check: &str| {
        format!(
            r#"{{"version":1,"revision":{revision},"enabled":false,"enrolled":{enrolled},"mobile_data":false,"custom_only":false,"relays":[{{"url":"wss://nos.lol/","source":"default","check":{check}}}]}}"#
        )
    };
    let unchecked = r#"{"verdict":"unchecked"}"#;
    let open = r#"{"verdict":"open","at":111}"#;
    // Turned off (still enrolled): stays off, and enrolls on start so switching on later works.
    let mut a = Phone::new();
    fs::create_dir_all(a.dir.join("internet")).unwrap();
    fs::write(a.dir.join("internet/settings.json"), file(true, 3, open)).unwrap();
    a.start();
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], false);
    assert_eq!(a.status()["enabled"], false);
    assert!(a.dir.join("internet/auth").exists());
    // Forgotten after use (check results left): no enrollment and stays off.
    let mut a = Phone::new();
    fs::create_dir_all(a.dir.join("internet")).unwrap();
    fs::write(a.dir.join("internet/settings.json"), file(false, 4, open)).unwrap();
    a.start();
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], false);
    assert_eq!(a.status()["enabled"], false);
    assert!(!a.dir.join("internet/auth").exists());
    // A revision from another setting is no choice: the switch was never on.
    let mut a = Phone::new();
    fs::create_dir_all(a.dir.join("internet")).unwrap();
    fs::write(
        a.dir.join("internet/settings.json"),
        file(false, 2, unchecked),
    )
    .unwrap();
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], true);
    // A file that cannot be read may have said off.
    let mut a = Phone::new();
    fs::create_dir_all(a.dir.join("internet")).unwrap();
    fs::write(a.dir.join("internet/settings.json"), "{").unwrap();
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], false);
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], false);
    assert_eq!(a.status()["enabled"], false);
    // Never turned on: 0.3.22 wrote no file at all.
    let mut a = Phone::new();
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], true);
    assert_eq!(a.status()["enabled"], true);
}
#[test]
fn turning_on_finishes_after_an_interrupted_save() {
    let mut a = Phone::new();
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], true);
    // Enrolled, but the settings never reached the disk.
    fs::remove_file(a.dir.join("internet/settings.json")).unwrap();
    assert_eq!(a.call("internet_default_on", json!({}))["turned_on"], true);
    assert_eq!(a.status()["enabled"], true);
}
#[test]
fn configure_saves_before_reply_and_rejects_stale() {
    use std::os::unix::fs::PermissionsExt;
    let mut a = Phone::new();
    a.enable(true);
    let file = a.dir.join("internet/settings.json");
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    a.err(
        "internet_configure",
        json!({"revision":0,"enabled":false}),
        "stale",
    );
    a.err(
        "internet_configure",
        json!({"revision":1,"unexpected":true}),
        "failed",
    );
    fs::write(&file, r#"{"version":2}"#).unwrap();
    a.err(
        "internet_configure",
        json!({"revision":0,"enabled":true}),
        "settings_newer",
    );
    assert_eq!(a.status()["state"], "off");
    assert_eq!(fs::read_to_string(file).unwrap(), r#"{"version":2}"#);
}
#[test]
fn missing_file_means_defaults_and_writes_nothing() {
    let mut a = Phone::new();
    let s = a.status();
    let relays = s["relays"].as_array().unwrap();
    assert_eq!(relays.len(), 3);
    assert!(relays.iter().all(|r| r["verdict"] == "unchecked"));
    assert!(!a.dir.join("internet/settings.json").exists());
}
#[test]
fn check_err_never_stores_ineligible() {
    let lab = Lab::new();
    lab.relays[0].refusals.store(4, Ordering::Relaxed);
    let mut a = Phone::setup(&lab, false);
    a.enable(true);
    wait(|| a.status()["relays"][3]["retry_after"].is_number());
    assert_eq!(a.status()["relays"][3]["verdict"], "unchecked");
}
#[test]
fn check_open_makes_relay_eligible() {
    let lab = Lab::new();
    let mut a = Phone::setup(&lab, false);
    a.enable(true);
    wait(|| a.status()["state"] == "on");
    let s = a.status();
    assert_eq!(s["relays"][3]["verdict"], "open");
    assert_eq!(s["relays"][3]["in_use"], true);
    // Each relay joining the eligible set is one revision: save, enable, two opens.
    wait(|| a.status()["relays"][4]["verdict"] == "open");
    assert_eq!(a.status()["revision"], 4);
}
#[test]
fn recheck_without_eligibility_change_keeps_revision() {
    let dir = std::env::temp_dir().join(format!("pw-android-{}", Uuid::new_v4()));
    let root = dir.join("internet");
    let mut p = Policy::load(&root).unwrap();
    p.enabled = true;
    let url = p.relays[0].url.clone();
    p.relays[0].record(Some(Qualification::Open), now());
    let rev = p.save(&root).unwrap();
    let shared = internet::Shared::default();
    internet::finish_check(
        &root,
        &shared,
        (url.clone(), rev, Some(Qualification::Open)),
    );
    assert_eq!(Policy::load(&root).unwrap().revision, rev);
    // A failed check only schedules a retry.
    internet::finish_check(&root, &shared, (url.clone(), rev, None));
    let p = Policy::load(&root).unwrap();
    assert_eq!(p.revision, rev);
    assert!(p.eligible() == vec![url.clone()]);
    // One NotStored from an open relay is doubted (Phase 4.1); a second decides.
    internet::finish_check(
        &root,
        &shared,
        (url.clone(), rev, Some(Qualification::NotStored)),
    );
    let p = Policy::load(&root).unwrap();
    assert_eq!(p.revision, rev);
    assert!(p.eligible() == vec![url.clone()]);
    internet::finish_check(&root, &shared, (url, rev, Some(Qualification::NotStored)));
    let p = Policy::load(&root).unwrap();
    assert_eq!(p.revision, rev + 1);
    assert!(p.eligible().is_empty());
    fs::remove_dir_all(dir).unwrap();
}
fn pair(lab: &Lab) -> (Phone, Phone) {
    pair_phones(Phone::online(lab), Phone::online(lab))
}
fn pair_phones(a: Phone, b: Phone) -> (Phone, Phone) {
    pair_within(a, b, 50)
}
/// Start pairing two bridges: the invite exchange is done. A valid Approval finishes a
/// send-consent request by itself (D-142).
fn pair_begin(a: Phone, b: Phone, secs: u64) -> (Phone, Phone) {
    pair_begin_limited(a, b, secs, &RunLimit::none(), AttemptCounts::default())
}

/// As `pair_begin`, with a run limit and the publications of any idle phones as
/// `base`, so the cap counts the whole run while only two phones are borrowed.
fn pair_begin_limited(
    mut a: Phone,
    mut b: Phone,
    secs: u64,
    limit: &RunLimit,
    base: AttemptCounts,
) -> (Phone, Phone) {
    let invite = a.create();
    let preview = b.call("internet_invite_inspect", json!({"text":invite["text"]}));
    assert!(preview["public_key"] == a.own["public_key"]);
    b.call(
        "internet_invite_accept",
        json!({"text":invite["text"],"public_key":preview["public_key"]}),
    );
    wait_step_limited(
        limit,
        "the invite request reaches the inviter",
        secs,
        || {
            let done = a.status()["requests"] == 1;
            let count = if limit.counts() {
                base.add(publication_count(&mut [&mut a, &mut b]))
            } else {
                AttemptCounts::default()
            };
            (done, count)
        },
    );
    let req = a.call("internet_requests", json!({}))["requests"][0].clone();
    assert!(req["code"] == preview["code"]);
    assert!(req["public_key"] == b.own["public_key"]);
    a.call(
        "internet_request_decide",
        json!({"id":req["id"],"approve":true}),
    );
    // The app saves the approving phone's contact at once and calls pair_saved.
    let saved = a.call("pair_saved", json!({"public_key": b.own["public_key"]}));
    assert_eq!(saved["saved"], true, "approver pair_saved: {saved}");
    // D-142: internet_invite_accept stored the person's send consent, so the valid Approval
    // finishes by itself: the requester is pinned without internet_pending_finish.
    wait_step_limited(
        limit,
        "the approval finishes the requester automatically",
        secs,
        || {
            let active = is_active(&mut b, &a);
            let count = if limit.counts() {
                base.add(publication_count(&mut [&mut a, &mut b]))
            } else {
                AttemptCounts::default()
            };
            (active, count)
        },
    );
    let ready = b.call("internet_pending_outgoing", json!({}))["ready"].clone();
    assert!(
        ready.as_array().is_some_and(|rows| rows.is_empty()),
        "automatic finish leaves no ready row: {ready}"
    );
    // The app saves the requester's contact after finishing and calls pair_saved.
    let saved = b.call("pair_saved", json!({"public_key": a.own["public_key"]}));
    assert_eq!(saved["saved"], true, "requester pair_saved: {saved}");
    (a, b)
}
/// Pair two bridges, waiting at most `secs` for each step.
fn pair_within(a: Phone, b: Phone, secs: u64) -> (Phone, Phone) {
    let (mut a, mut b) = pair_begin(a, b, secs);
    wait_step("both contacts become active", secs, || {
        contacts_active(&mut a, &mut b)
    });
    (a, b)
}
fn contacts_active(a: &mut Phone, b: &mut Phone) -> bool {
    is_active(a, b) && is_active(b, a)
}
fn is_active(p: &mut Phone, peer: &Phone) -> bool {
    p.status()["contacts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["public_key"] == peer.own["public_key"] && c["state"] == "active")
}
/// A bridge on the lab relays with internet groups on and the A7 start hold set before internet
/// is enabled.
fn online_groups(lab: &Lab) -> Phone {
    let mut s = Phone::setup_groups(lab, true);
    s.hold_internet_starts(true);
    s.enable(true);
    wait(|| s.status()["state"] == "on");
    s
}
#[test]
fn invite_and_receipt_beyond_first_five_custom_relays() {
    let mut lab = Lab::new();
    while lab.relays.len() < 8 {
        lab.relays.push(lab._rt.block_on(LabRelay::new()));
    }
    let mut a = Phone::setup_ordered(&lab, true, [7, 6, 5, 0, 1, 2]);
    a.enable(true);
    wait(|| a.status()["state"] == "on");
    let (a, mut b) = pair_phones(a, Phone::online(&lab));
    let status = b.status();
    let rows = status["relays"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|r| r["in_use"] == true).count(), 5);
    assert!(rows[8..].iter().any(|r| r["in_use"] == true));
    assert!(rows[3..6].iter().all(|r| r["advertised"] == true));
    let sent = b.call(
        "request",
        json!({"command":"queue","to":a.own["id"],"message":"hello","ttl_ms":300000}),
    );
    let id = sent["message_id"].as_str().unwrap();
    wait(|| b.status()["messages"][id] == "delivered");
    for relay in &lab.relays[3..5] {
        assert_eq!(relay.connections.load(Ordering::Relaxed), 0);
    }
}
fn waiting(lab: &Lab) -> (Phone, Phone, String) {
    let (mut a, mut b) = pair(lab);
    b.enable(false);
    wait(|| lab.active() <= 2);
    let sent = a.call(
        "request",
        json!({"command":"queue","to":b.own["id"],"message":"hello","ttl_ms":300000}),
    );
    let id = sent["message_id"].as_str().unwrap().to_string();
    wait(|| a.status()["messages"][&id] == "waiting_for_recipient");
    (a, b, id)
}
#[test]
fn two_bridges_invite_to_receipt() {
    let lab = Lab::new();
    let (mut a, mut b, id) = waiting(&lab);
    assert!(a.rows(&b)[0]["message_id"] == id);
    b.enable(true);
    wait(|| a.status()["messages"][&id] == "delivered");
    let rows = b.rows(&a);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert!(rows[0]["text"] == "hello");
}
#[test]
fn message_ids_match_personal_messages() {
    let lab = Lab::new();
    let (mut a, b, id) = waiting(&lab);
    assert!(a.rows(&b)[0]["message_id"] == id);
}
#[test]
fn network_change_keeps_generation() {
    let lab = Lab::new();
    let (mut a, _b, id) = waiting(&lab);
    let before = lab.attempts();
    let revision = a.status()["revision"].clone();
    a.network("2", false);
    wait(|| a.status()["state"] == "on");
    a.call("internet_sync", json!({}));
    wait(|| a.status()["messages"][&id] == "waiting_for_recipient");
    assert_eq!(revision, a.status()["revision"]);
    assert_eq!(before, lab.attempts());
}
#[test]
fn ineligible_network_closes_sockets() {
    let lab = Lab::new();
    let mut a = Phone::online(&lab);
    a.create();
    wait(|| lab.active() > 0);
    a.network("2", true);
    wait(|| lab.active() == 0);
    let s = a.status();
    assert_eq!(s["state"], "waiting_network");
    assert_eq!(s["network"]["reason"], "roaming");
}
#[test]
fn stop_stops_internet_first() {
    let lab = Lab::new();
    let mut a = Phone::online(&lab);
    a.create();
    wait(|| lab.active() > 0);
    let t = Instant::now();
    a.call("stop", json!({}));
    assert!(t.elapsed() < Duration::from_secs(7));
    wait(|| lab.active() == 0);
    assert_eq!(a.status()["state"], "stopped");
}
#[test]
fn errors_never_echo_input() {
    let mut a = Phone::new();
    a.err(
        "internet_invite_inspect",
        json!({"text":"marker-private"}),
        "bad_invite",
    );
}
#[test]
fn old_internet_invite_token_form_is_refused() {
    let mut a = Phone::new();
    a.err(
        "internet_invite_inspect",
        json!({"text": "pathweft:internet-invite/1/AQJk9xQ2testbody0123456789"}),
        "bad_invite",
    );
}
#[test]
fn needs_enrollment_after_lost_state() {
    let mut a = Phone::new();
    a.enable(true);
    let file = fs::read_dir(a.dir.join("internet/auth"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("authorization");
    fs::remove_file(&file).unwrap();
    a.start();
    wait(|| a.status()["state"] == "needs_enrollment");
    assert!(!file.exists());
    a.call("internet_reset", json!({"enroll":true}));
    assert!(file.exists());
    wait(|| a.status()["state"] == "waiting_network");
    a.call("internet_reset", json!({"enroll":false}));
    assert!(!file.exists());
    assert_eq!(a.status()["state"], "off");
}
#[test]
fn second_invite_for_saved_contact_accepts_approves_and_rows_carry_invite() {
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    // b already has a as a saved contact; a fresh invite from a still works.
    let invite = a.create();
    let preview = b.call("internet_invite_inspect", json!({"text":invite["text"]}));
    assert!(preview["public_key"] == a.own["public_key"]);
    b.call(
        "internet_invite_accept",
        json!({"text":invite["text"],"public_key":preview["public_key"]}),
    );
    wait(|| a.status()["requests"] == 1);
    let rows = a.call("internet_requests", json!({}))["requests"].clone();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert!(
        rows[0]["invite"] == invite["id"],
        "request rows carry the invite ID: {rows}"
    );
    assert!(rows[0]["invite"] != rows[0]["id"]);
    // The requester is already a saved contact on a; approval still works.
    a.call(
        "internet_request_decide",
        json!({"id":rows[0]["id"],"approve":true}),
    );
    wait_step("both active again", 50, || contacts_active(&mut a, &mut b));
}

#[test]
fn stop_is_remembered_through_forget_until_setup_is_tapped() {
    let lab = Lab::new();
    let (mut a, b) = pair(&lab);
    let bk = b.own["public_key"].as_str().unwrap().to_string();
    a.call(
        "internet_contact_revoke",
        json!({"public_key":b.own["public_key"],"block":false}),
    );
    wait_step("the stopped state reaches status", 50, || {
        a.status()["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["public_key"] == b.own["public_key"] && c["state"] == "stopped")
    });
    let stopped_path = a.dir.join("internet/setup-stopped.json");
    assert!(stopped_path.exists(), "stop remembered outside the store");
    // Forget internet setup: keys and bindings go, the stop stays and still
    // shows as stopped in status.
    a.call("internet_reset", json!({"enroll":true}));
    wait(|| a.status()["state"] != "off");
    let kept: Vec<String> = serde_json::from_slice(&fs::read(&stopped_path).unwrap()).unwrap();
    assert_eq!(kept, vec![bk.clone()], "stopped survives Forget");
    wait_step("stopped still shows after Forget", 50, || {
        a.status()["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["public_key"] == b.own["public_key"] && c["state"] == "stopped")
    });
    // An explicit Set up clears it.
    let reply = a.call(
        "internet_contact_setup",
        json!({"public_key":b.own["public_key"]}),
    );
    assert_eq!(reply["public_key"], b.own["public_key"]);
    let kept: Vec<String> = serde_json::from_slice(&fs::read(&stopped_path).unwrap()).unwrap();
    assert!(kept.is_empty(), "setup cleared the remembered stop");
    wait_step("stopped cleared from status", 50, || {
        !a.status()["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["state"] == "stopped")
    });
}

#[test]
fn block_revokes_and_unblock_allows_new_invite() {
    let lab = Lab::new();
    let mut a = Phone::online(&lab);
    let mut b = Phone::new();
    b.enable(true);
    b.call(
        "internet_contact_revoke",
        json!({"public_key":a.own["public_key"],"block":true}),
    );
    let invite = a.create();
    b.err(
        "internet_invite_inspect",
        json!({"text":invite["text"]}),
        "blocked_or_conflict",
    );
    b.call(
        "internet_contact_unblock",
        json!({"public_key":a.own["public_key"]}),
    );
    b.call("internet_invite_inspect", json!({"text":invite["text"]}));
}
#[test]
fn too_large_payload_rejected() {
    Phone::new().err(
        "internet_invite_inspect",
        json!({"text":"x".repeat(4096)}),
        "too_large",
    );
}

#[test]
fn relay_change_confirmation_is_published() {
    relay_change_confirmation(false)
}
#[test]
fn relay_change_confirmation_survives_restart() {
    relay_change_confirmation(true)
}
fn relay_change_confirmation(restart: bool) {
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    let pin: PublicKey = serde_json::from_value(b.own["public_key"].clone()).unwrap();
    let host = a.b.host.as_ref().unwrap();
    let store = host.internet.as_ref().unwrap().store.clone();
    host.runtime
        .block_on(store.renew(pin, vec!["wss://relay-1.example.org/".into()], true, now()))
        .unwrap();
    // Restart the proposer to immediately submit its durable update.
    a.network("3", false);
    wait(|| b.status()["relay_changes"] == 1);
    // Keep the proposer and its stored updates on the original sockets.
    // Replaying an update could generate a fresh echo instead of a retry.
    let isolated = restart.then(|| {
        let refusing = Lab::new();
        let accepting = Lab::new();
        for r in &refusing.relays {
            r.refusals.store(1, Ordering::Relaxed);
        }
        switch_lab(&mut b, &refusing, "4");
        (refusing, accepting)
    });
    let before = lab.attempts();
    let start = Instant::now();
    b.call(
        "internet_relay_change_decide",
        json!({"public_key":a.own["public_key"],"approve":true}),
    );
    if let Some((_refusing, accepting)) = isolated {
        let proposer = serde_json::from_value(a.own["public_key"].clone()).unwrap();
        let receipt = |phone: &Phone| {
            phone
                .b
                .host
                .as_ref()
                .unwrap()
                .internet
                .as_ref()
                .unwrap()
                .pending_receipt(proposer)
        };
        // `refusing.attempts() > 0` alone proves only that some item reached
        // the refusing relays: another pending control aimed at the
        // proposer's old relay pair can be served first, and this
        // confirmation may not have been attempted yet. A replica that was
        // never attempted has no stored deadline (`next` is 0), so the next
        // worker rightly writes it at once; only a stored refusal creates
        // the deadline the restart must honour. Wait for exactly that: the
        // confirmation's own schedule (its only replica is relay-1) shows a
        // counted failure with the retry time still ahead, and no other
        // replica is due within the hand-off window checked below, so the
        // zero-attempt assertion there cannot trip on another item's write.
        let book = |phone: &Phone| {
            let host = phone.b.host.as_ref().unwrap();
            let journal = host.internet.as_ref().unwrap().journal();
            host.runtime
                .block_on(pathweft_node::internet::publisher::book_report(
                    &journal,
                    now(),
                    &BTreeMap::new(),
                ))
                .unwrap()
        };
        let confirmation = |phone: &Phone, f: &dyn Fn(&Value) -> bool| {
            book(phone)["schedules"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|s| s["kind"] == "control")
                .filter_map(|s| s["detail"]["replicas"].as_array())
                .any(|r| r.len() == 1 && r[0]["host"] == "relay-1.example.org" && f(&r[0]))
        };
        wait(|| {
            confirmation(&b, &|r| {
                r["failures"].as_u64().is_some_and(|f| f >= 1)
                    && r["until_next"].as_u64().is_some_and(|n| n > 0)
                    && !r["outstanding"].as_bool().unwrap_or(false)
                    && !r["accepted"].as_bool().unwrap_or(false)
            }) && receipt(&b).is_some()
                && book(&b)["schedules"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|s| s["detail"]["replicas"].as_array().unwrap().iter())
                    .all(|r| {
                        r["accepted"].as_bool().unwrap_or(false)
                            || r["blocked"].as_bool().unwrap_or(false)
                            || r["outstanding"].as_bool().unwrap_or(false)
                            || r["until_next"].as_u64().is_some_and(|n| n >= 16)
                    })
        });
        let old = receipt(&b).unwrap();
        assert!(!*old.borrow());
        switch_lab(&mut b, &accepting, "5");
        // A fresh worker must own the pending confirmation even while the
        // persisted retry deadline prevents any new socket write.
        wait(|| {
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "restart missed the confirmation"
            );
            assert_eq!(accepting.attempts(), 0, "restart bypassed retry delay");
            receipt(&b).is_some_and(|new| !new.same_channel(&old))
        });
        assert!(old.has_changed().is_err() && !*old.borrow());
        // The deadline above was stored before the switch, so the retry is
        // due 30s after the refusal, plus or minus 20% jitter. Judge the
        // confirmation's own acceptance, not any relay traffic: another
        // item's replica may legitimately become due on its own earlier
        // deadline, and its write presses no relay that refused it.
        loop {
            if confirmation(&b, &|r| {
                r["accepted"].as_bool().unwrap_or(false)
                    && r["failures"].as_u64().is_some_and(|f| f >= 1)
            }) {
                // 30s minus 20% jitter and one second for clock rounding.
                assert!(
                    start.elapsed() >= Duration::from_secs(23),
                    "confirmation retried too soon"
                );
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(90),
                "confirmation never published"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            accepting
                .relays
                .iter()
                .any(|r| !r.events.lock().unwrap().is_empty()),
            "confirmation never published"
        );
    } else {
        wait(|| {
            lab.attempts() > before && lab._rt.block_on(store.retries(now())).unwrap().is_empty()
        });
    }
    assert!(start.elapsed() < Duration::from_secs(if restart { 95 } else { 30 }));
}

fn switch_lab(phone: &mut Phone, lab: &Lab, handle: &str) {
    let map = lab
        .relays
        .iter()
        .enumerate()
        .map(|(i, r)| (format!("wss://relay-{i}.example.org/"), r.port))
        .collect();
    phone
        .b
        .host
        .as_ref()
        .unwrap()
        .internet
        .as_ref()
        .unwrap()
        .lab(map);
    phone.network(handle, false);
    wait(|| phone.status()["state"] == "on");
}

#[test]
fn network_policy_precedence_and_mobile_data_allowed() {
    let mut a = Phone::new();
    assert_eq!(a.status()["network"]["known"], false);
    let mut facts = json!({"available":false,"handle":"1","blocked":true,"validated":false,"captive":true,"suspended":true,"roaming":true,"cellular":true,"metered":true});
    for (key, reason) in [
        ("available", "no_network"),
        ("blocked", "blocked"),
        ("captive", "captive"),
        ("validated", "not_validated"),
        ("suspended", "suspended"),
        ("roaming", "roaming"),
    ] {
        let report = a.call("internet_network", facts.clone());
        assert_eq!(report["reason"], reason);
        assert_eq!(report["eligible"], false);
        facts[key] = json!(!facts[key].as_bool().unwrap());
    }
    // D-121: mobile data and metered Wi-Fi count like any other network,
    // each alone and both together.
    for (cellular, metered) in [(true, false), (false, true)] {
        facts["cellular"] = json!(cellular);
        facts["metered"] = json!(metered);
        assert_eq!(a.call("internet_network", facts.clone())["reason"], "ok");
    }
    facts["cellular"] = json!(true);
    facts["metered"] = json!(true);
    assert_eq!(a.call("internet_network", facts.clone())["eligible"], true);
    facts["roaming"] = json!(true);
    assert_eq!(a.call("internet_network", facts)["reason"], "roaming");
}
#[test]
fn an_old_configure_payload_with_mobile_data_still_applies() {
    let mut a = Phone::new();
    a.call(
        "internet_configure",
        json!({"revision":0,"mobile_data":false,"enabled":true}),
    );
    assert_eq!(a.status()["enabled"], true);
    // Alone it changes nothing: it is not a switch any more.
    let revision = a.status()["revision"].clone();
    a.err(
        "internet_configure",
        json!({"revision":revision,"mobile_data":false}),
        "failed",
    );
}
#[test]
fn relay_edits_are_offline_and_revision_guarded() {
    let mut a = Phone::new();
    let url = "wss://relay.example.org/";
    a.err(
        "internet_relay_add",
        json!({"url":"wss://127.0.0.1/","revision":0}),
        "bad_relay_url",
    );
    a.call("internet_relay_add", json!({"url":url,"revision":0}));
    a.err("internet_relay_check", json!({"url":url}), "off");
    a.err(
        "internet_relay_add",
        json!({"url":url,"revision":1}),
        "relay_exists",
    );
    a.err(
        "internet_relay_remove",
        json!({"url":url,"revision":0}),
        "stale",
    );
    a.err(
        "internet_relay_remove",
        json!({"url":"wss://nos.lol/","revision":1}),
        "default_relay",
    );
    a.call("internet_relay_remove", json!({"url":url,"revision":1}));
    assert_eq!(a.status()["relays"].as_array().unwrap().len(), 3);
}

#[test]
fn removing_an_advertised_relay_moves_the_contact_after_their_consent() {
    // Phase 4.1 (R3): A stops using a relay that its descriptor names. A's
    // bridge moves the contact by itself; B's owner approves the change.
    let mut lab = Lab::new();
    lab.relays.push(lab._rt.block_on(LabRelay::new()));
    let (mut a, mut b) = pair(&lab);
    let url = |i: usize| format!("wss://relay-{i}.example.org/");
    let remote = |phone: &Phone| {
        let host = phone.b.host.as_ref().unwrap();
        let store = host.internet.as_ref().unwrap().store.clone();
        let snap = host.runtime.block_on(store.snapshot(now())).unwrap();
        snap.bindings[0].remote.relays.clone()
    };
    assert_eq!(remote(&b), vec![url(0), url(1), url(2)]);
    let revision = a.status()["revision"].clone();
    a.call(
        "internet_relay_remove",
        json!({"url":url(0),"revision":revision}),
    );
    wait_long(90, || b.status()["relay_changes"] == 1);
    let changes = b.call("internet_relay_changes", json!({}));
    assert_eq!(
        changes["changes"][0]["relays"],
        json!([url(1), url(2)]),
        "{changes}"
    );
    assert_eq!(
        remote(&b),
        vec![url(0), url(1), url(2)],
        "nothing moves before consent"
    );
    b.call(
        "internet_relay_change_decide",
        json!({"public_key":a.own["public_key"],"approve":true}),
    );
    assert_eq!(remote(&b), vec![url(1), url(2)]);
    let id = queue(&mut b, &a, "over the relays A still uses");
    wait(|| b.status()["messages"][&id] == "delivered");
    assert_eq!(settled(&mut a, &b), vec!["over the relays A still uses"]);
}

#[test]
fn default_relay_growth_is_silent_but_custom_only_still_asks() {
    // D-90: paired on one relay, two more defaults become usable on both
    // phones. Both end up with the longer list with no decision command.
    let lab = Lab::new();
    let mut a = Phone::setup_ordered(&lab, true, [0]);
    a.enable(true);
    wait(|| a.status()["state"] == "on");
    let mut b = Phone::setup_ordered(&lab, true, [0]);
    b.enable(true);
    wait(|| b.status()["state"] == "on");
    let (mut a, mut b) = pair_phones(a, b);
    let custom = "wss://relay-0.example.org/".to_string();
    let remote = |phone: &Phone| {
        let host = phone.b.host.as_ref().unwrap();
        let store = host.internet.as_ref().unwrap().store.clone();
        host.runtime
            .block_on(store.snapshot(now()))
            .unwrap()
            .bindings[0]
            .remote
            .relays
            .clone()
    };
    let retries_empty = |phone: &Phone| {
        let host = phone.b.host.as_ref().unwrap();
        let store = host.internet.as_ref().unwrap().store.clone();
        host.runtime
            .block_on(store.retries(now()))
            .unwrap()
            .is_empty()
    };
    assert_eq!(remote(&a), vec![custom.clone()]);
    assert_eq!(remote(&b), vec![custom.clone()]);
    let defaults = ["wss://nos.lol/", "wss://relay.primal.net/"];
    let mut expected = vec![custom.clone()];
    expected.extend(defaults.iter().map(|d| d.to_string()));
    expected.sort();
    for phone in [&mut a, &mut b] {
        let mut map = std::collections::HashMap::new();
        map.insert(custom.clone(), lab.relays[0].port);
        map.insert(defaults[0].to_string(), lab.relays[0].port);
        map.insert(defaults[1].to_string(), lab.relays[1].port);
        phone
            .b
            .host
            .as_ref()
            .unwrap()
            .internet
            .as_ref()
            .unwrap()
            .lab(map);
        let root = phone.dir.join("internet");
        let mut p = Policy::load(&root).unwrap();
        p.custom_only = false;
        for r in &mut p.relays {
            if defaults.contains(&r.url.as_str()) {
                r.record(Some(Qualification::Open), now());
            }
        }
        p.save(&root).unwrap();
    }
    wait_long(120, || remote(&a) == expected && remote(&b) == expected);
    assert_eq!(a.status()["relay_changes"], 0);
    assert_eq!(b.status()["relay_changes"], 0);
    wait_long(60, || retries_empty(&a) && retries_empty(&b));
    // The message path afterwards uses the new relays.
    let id = queue(&mut b, &a, "over the longer list");
    wait(|| b.status()["messages"][&id] == "delivered");
    assert_eq!(settled(&mut a, &b), vec!["over the longer list"]);
    // Custom-only on B still asks, even for another default relay.
    let root = b.dir.join("internet");
    let mut p = Policy::load(&root).unwrap();
    p.custom_only = true;
    p.save(&root).unwrap();
    wait(|| b.status()["custom_only"] == true);
    let third = "wss://nostr.mom/";
    let mut map = std::collections::HashMap::new();
    map.insert(custom.clone(), lab.relays[0].port);
    for d in defaults {
        map.insert(d.to_string(), lab.relays[0].port);
    }
    map.insert(third.to_string(), lab.relays[1].port);
    a.b.host
        .as_ref()
        .unwrap()
        .internet
        .as_ref()
        .unwrap()
        .lab(map);
    let root = a.dir.join("internet");
    let mut p = Policy::load(&root).unwrap();
    for r in &mut p.relays {
        if r.url == third {
            r.record(Some(Qualification::Open), now());
        }
    }
    p.save(&root).unwrap();
    let mut four = expected.clone();
    four.push(third.to_string());
    four.sort();
    let pin: PublicKey = serde_json::from_value(b.own["public_key"].clone()).unwrap();
    let host = a.b.host.as_ref().unwrap();
    let store = host.internet.as_ref().unwrap().store.clone();
    host.runtime
        .block_on(store.renew(pin, four.clone(), false, now()))
        .unwrap();
    a.network("6", false);
    wait_long(60, || b.status()["relay_changes"] == 1);
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(b.status()["relay_changes"], 1, "custom-only still asks");
    assert_eq!(remote(&b), expected, "nothing moved before consent");
    let changes = b.call("internet_relay_changes", json!({}));
    assert_eq!(changes["changes"][0]["relays"], json!(four));
}

#[track_caller]
fn wait_long(secs: u64, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(secs),
            "condition timed out"
        );
        std::thread::sleep(Duration::from_millis(500));
    }
}
/// Two bridges through the default public relays: throwaway identities,
/// one message each way. Opt-in only:
/// `PW_LIVE_RELAYS=1 cargo test -p pathweft-android live_two_bridges -- --ignored`
#[test]
#[ignore]
fn live_two_bridges_through_default_relays() {
    assert!(internet::live_relays(), "set PW_LIVE_RELAYS=1");
    let mut phones = [Phone::new(), Phone::new()];
    for p in &mut phones {
        p.start();
        p.network("1", false);
        p.enable(true);
    }
    let [a, b] = &mut phones;
    wait_long(300, || {
        a.status()["state"] == "on" && b.status()["state"] == "on"
    });
    let invite = a.create();
    let preview = b.call("internet_invite_inspect", json!({"text":invite["text"]}));
    b.call(
        "internet_invite_accept",
        json!({"text":invite["text"],"public_key":preview["public_key"]}),
    );
    wait_long(300, || a.status()["requests"] == 1);
    let req = a.call("internet_requests", json!({}))["requests"][0].clone();
    assert!(req["code"] == preview["code"]);
    a.call(
        "internet_request_decide",
        json!({"id":req["id"],"approve":true}),
    );
    wait_long(300, || {
        a.status()["contacts"][0]["state"] == "active"
            && b.status()["contacts"][0]["state"] == "active"
    });
    let send = |from: &mut Phone, to: &mut Phone, text: &str| {
        let sent = from.call(
            "request",
            json!({"command":"queue","to":to.own["id"],"message":text,"ttl_ms":600000}),
        );
        let id = sent["message_id"].as_str().unwrap().to_string();
        wait_long(300, || from.status()["messages"][&id] == "delivered");
        let rows = to.rows(from);
        assert!(
            rows.as_array().unwrap().iter().any(|r| r["text"] == text),
            "receiver did not store the message"
        );
    };
    send(a, b, "live check a to b");
    send(b, a, "live check b to a");
}

// Failure recovery: network loss, relay outages and restarts with a message
// queued. Each message must arrive exactly once.
fn queue(from: &mut Phone, to: &Phone, text: &str) -> String {
    let sent = from.call(
        "request",
        json!({"command":"queue","to":to.own["id"],"message":text,"ttl_ms":300000}),
    );
    sent["message_id"].as_str().unwrap().to_string()
}
fn received(p: &mut Phone, peer: &Phone) -> Vec<String> {
    p.rows(peer)
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["author"] == peer.own["id"])
        .filter_map(|r| r["text"].as_str().map(String::from))
        .collect()
}
fn no_network(p: &mut Phone) {
    p.call("internet_network",json!({"available":false,"handle":"0","validated":false,"captive":false,"blocked":false,"suspended":false,"roaming":false,"metered":true,"cellular":false}));
}
/// What `p` shows from `peer` a while after delivery: a late second copy would show up here.
fn settled(p: &mut Phone, peer: &Phone) -> Vec<String> {
    std::thread::sleep(Duration::from_secs(3));
    received(p, peer)
}
fn stored_events(lab: &Lab) -> Vec<usize> {
    lab.relays
        .iter()
        .map(|r| r.events.lock().unwrap().len())
        .collect()
}
/// Restart both workers so new connections see the relays' current state.
fn reconnect(lab: &Lab, a: &mut Phone, b: &mut Phone, round: u32) {
    switch_lab(a, lab, &format!("a{round}"));
    switch_lab(b, lab, &format!("b{round}"));
}
#[test]
fn sender_network_loss_then_return_delivers_once() {
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    no_network(&mut a);
    wait(|| a.status()["state"] == "waiting_network");
    let id = queue(&mut a, &b, "while offline");
    std::thread::sleep(Duration::from_secs(3));
    assert_ne!(a.status()["messages"][&id], "delivered");
    assert!(received(&mut b, &a).is_empty());
    a.network("2", false);
    wait(|| a.status()["messages"][&id] == "delivered");
    assert_eq!(settled(&mut b, &a), vec!["while offline"]);
}
#[test]
fn one_relay_down_still_delivers_once() {
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    // Relay 0 now drops every new connection.
    lab.relays[0].refusals.store(4, Ordering::Relaxed);
    reconnect(&lab, &mut a, &mut b, 1);
    let up = stored_events(&lab)[1];
    let id = queue(&mut a, &b, "one relay left");
    wait(|| a.status()["messages"][&id] == "delivered");
    assert_eq!(settled(&mut b, &a), vec!["one relay left"]);
    // And the reply goes the other way through the same relay.
    let back = queue(&mut b, &a, "reply");
    wait(|| b.status()["messages"][&back] == "delivered");
    assert_eq!(settled(&mut a, &b), vec!["reply"]);
    assert!(
        stored_events(&lab)[1] >= up + 2,
        "relay 1 carried the message and the reply"
    );
}
#[test]
fn all_relays_down_then_recover_delivers_once() {
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    for r in &lab.relays {
        r.refusals.store(4, Ordering::Relaxed);
    }
    reconnect(&lab, &mut a, &mut b, 1);
    let id = queue(&mut a, &b, "after the outage");
    std::thread::sleep(Duration::from_secs(5));
    assert_ne!(a.status()["messages"][&id], "delivered");
    assert!(received(&mut b, &a).is_empty());
    for r in &lab.relays {
        r.refusals.store(0, Ordering::Relaxed);
    }
    // Retries back off; allow their full schedule rather than forcing a restart.
    wait_long(180, || a.status()["messages"][&id] == "delivered");
    assert_eq!(settled(&mut b, &a), vec!["after the outage"]);
}
#[test]
fn sender_restart_with_queued_message_delivers_once() {
    // The message never reached a relay before the restart, so only A's saved outbox can send it.
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    for r in &lab.relays {
        r.refusals.store(4, Ordering::Relaxed);
    }
    reconnect(&lab, &mut a, &mut b, 1);
    let before = stored_events(&lab);
    let id = queue(&mut a, &b, "queued before restart");
    std::thread::sleep(Duration::from_secs(3));
    assert_ne!(a.status()["messages"][&id], "delivered");
    assert_eq!(stored_events(&lab), before, "nothing reached a relay");
    a.call("stop", json!({}));
    a.start();
    for r in &lab.relays {
        r.refusals.store(0, Ordering::Relaxed);
    }
    switch_lab(&mut a, &lab, "after-restart");
    switch_lab(&mut b, &lab, "b-after-restart");
    wait_long(120, || a.status()["messages"][&id] == "delivered");
    assert_eq!(settled(&mut b, &a), vec!["queued before restart"]);
}

fn assert_no_pin(phone: &mut Phone, _peer: &Phone) {
    // E-121: approving an internet request pins the person as a contact until the
    // owner deletes them, so a block, forget or expiry only withdraws the internet
    // binding (no bindings, subscriptions or pending import).
    let host = phone.b.host.as_ref().unwrap();
    let snap = host
        .runtime
        .block_on(host.internet.as_ref().unwrap().store.snapshot(now()))
        .unwrap();
    assert!(snap.bindings.is_empty() && snap.subscriptions.is_empty() && snap.pending.is_empty());
}

#[test]
fn node_block_withdraws_and_unblock_needs_another_invite() {
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    let invite = b.create();
    a.call("contact_block", json!({"contact":b.own["id"]}));
    a.err(
        "internet_invite_inspect",
        json!({"text":invite["text"]}),
        "blocked_or_conflict",
    );
    a.call("contact_unblock", json!({"contact":b.own["id"]}));
    assert_no_pin(&mut a, &b);
    a.call("internet_invite_inspect", json!({"text":invite["text"]}));
}

#[test]
fn node_forget_withdraws_without_blocking() {
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    a.call(
        "request",
        json!({"command":"contact_forget","contact":b.own["id"]}),
    );
    assert_no_pin(&mut a, &b);
    let invite = b.create();
    a.call("internet_invite_inspect", json!({"text":invite["text"]}));
}

#[test]
fn saved_block_is_reconciled_on_offline_restart() {
    let lab = Lab::new();
    let (mut a, b) = pair(&lab);
    a.enable(false);
    a.call("stop", json!({}));
    let id = serde_json::from_value(b.own["id"].clone()).unwrap();
    BlockList::open(&a.dir.join("control.sock"), identity(&a.dir).unwrap().id())
        .unwrap()
        .block(id)
        .unwrap();
    a.start();
    let host = a.b.host.as_ref().unwrap();
    let store = &host.internet.as_ref().unwrap().store;
    wait(|| store.revision() > 0);
    a.call("contact_unblock", json!({"contact":id}));
    assert_no_pin(&mut a, &b);
}

#[test]
fn stopped_block_then_unblock_cannot_revive_a_binding() {
    let lab = Lab::new();
    let (mut a, b) = pair(&lab);
    a.enable(false);
    a.call("stop", json!({}));
    for op in ["contact_block", "contact_unblock"] {
        a.call(op, json!({"contact":b.own["id"]}));
    }
    a.start();
    assert_no_pin(&mut a, &b);
}

#[test]
fn local_unblock_survives_unreadable_internet_store() {
    let lab = Lab::new();
    let (mut a, b) = pair(&lab);
    let local = Phone::new();
    a.enable(false);
    for peer in [&local, &b] {
        a.call("contact_block", json!({"contact":peer.own["id"]}));
    }
    a.call("stop", json!({}));
    let second = Phone::new();
    a.call("contact_block", json!({"contact":second.own["id"]}));
    let auth = fs::read_dir(a.dir.join("internet/auth"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("authorization");
    fs::write(auth, b"corrupt").unwrap();
    assert!(
        !a.b.dispatch(
            &a.dir,
            "contact_unblock",
            &json!({"contact":b.own["id"]}).to_string()
        )
        .is_ok_and(|r| r.ok)
    );
    assert_eq!(
        a.call("contact_unblock", json!({"contact":local.own["id"]}))["removed"],
        true
    );
    a.start();
    assert_eq!(
        a.call("contact_unblock", json!({"contact":second.own["id"]}))["removed"],
        true
    );
}

#[test]
fn future_snapshot_preserves_live_pin() {
    let lab = Lab::new();
    let (mut a, b) = pair(&lab);
    a.enable(false);
    let host = a.b.host.as_ref().unwrap();
    let store = &host.internet.as_ref().unwrap().store;
    let expires = host
        .runtime
        .block_on(store.snapshot(now()))
        .unwrap()
        .bindings[0]
        .remote
        .expires;
    assert!(
        host.runtime
            .block_on(store.snapshot(expires))
            .unwrap()
            .bindings
            .is_empty()
    );
    let queue = |a: &mut Phone| {
        a.b.dispatch(
            &a.dir,
            "request",
            &json!({
                "command":"queue","to":b.own["id"],"message":"hello","ttl_ms":300000
            })
            .to_string(),
        )
        .unwrap()
        .ok
    };
    assert!(queue(&mut a));
    let host = a.b.host.as_ref().unwrap();
    let store = &host.internet.as_ref().unwrap().store;
    host.runtime.block_on(store.refresh_pins(expires)).unwrap();
    // E-121: Maya's approval pinned the contact itself until deletion, so the
    // expired internet binding does not unpin the person.
    assert!(queue(&mut a));
}

#[test]
fn declined_request_creates_no_node_contact() {
    let lab = Lab::new();
    let mut a = Phone::online(&lab);
    let mut b = Phone::online(&lab);
    let invite = a.create();
    b.call(
        "internet_invite_accept",
        json!({"text":invite["text"],"public_key":a.own["public_key"]}),
    );
    wait(|| a.status()["requests"] == 1);
    let req = a.call("internet_requests", json!({}))["requests"][0].clone();
    a.call(
        "internet_request_decide",
        json!({"id":req["id"],"approve":false}),
    );
    assert_no_pin(&mut a, &b);
}

/// Block sync review, finding 2B: after a restart the internet-only contact is
/// pinned again at start, with the internet switch off.
#[test]
fn a_restart_with_internet_off_pins_internet_contacts_without_a_status_poll() {
    let lab = Lab::new();
    let (mut a, b) = pair(&lab);
    a.enable(false);
    a.call("stop", json!({}));
    a.start();
    let queue = json!({
        "command":"queue","to":b.own["id"],"message":"hello","ttl_ms":300000
    })
    .to_string();
    let dir = a.dir.clone();
    wait(|| a.b.dispatch(&dir, "request", &queue).unwrap().ok);
}

// ---- Group copies and receipts over internet relays (opt-in) ----

const PHONE_NAMES: [&str; 3] = ["A", "B", "C"];

/// One member's copy: its outbox state and its internet_status group_deliveries status, each as
/// a timeline of changes since the send.
#[derive(Default)]
struct CopyTrace {
    member: String,
    member_id: String,
    outbox: Vec<(Duration, String)>,
    status: Vec<(Duration, String)>,
    delivered: Option<Duration>,
}

fn note(change: &mut Vec<(Duration, String)>, at: Duration, value: String) {
    if change.last().map(|(_, last)| last) != Some(&value) {
        change.push((at, value));
    }
}

fn timeline(change: &[(Duration, String)]) -> String {
    if change.is_empty() {
        return "-".into();
    }
    change
        .iter()
        .map(|(at, value)| format!("{value}@{:.1}s", at.as_secs_f64()))
        .collect::<Vec<_>>()
        .join(" -> ")
}

fn at_time(at: Option<Duration>) -> String {
    at.map_or_else(|| "-".into(), |at| format!("{:.1}s", at.as_secs_f64()))
}

fn phone_index(phones: &[&mut Phone], member: &Value) -> Option<usize> {
    (0..phones.len()).find(|&i| phones[i].own["id"] == *member)
}

/// Every nonzero number in an object, dropping zero and empty entries (no ids are added).
fn nonzero(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, value) in map {
                let value = nonzero(value);
                let keep = match &value {
                    Value::Null => false,
                    Value::Object(inner) => !inner.is_empty(),
                    Value::Array(inner) => !inner.is_empty(),
                    Value::Number(n) => n.as_u64() != Some(0),
                    Value::String(s) => !s.is_empty(),
                    Value::Bool(b) => *b,
                };
                if keep {
                    out.insert(key.clone(), value);
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Internet counters the node status carries at the top level, only the nonzero ones.
fn internet_counters(status: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(map) = status.as_object() {
        for (key, value) in map {
            if let Some(n) = value.as_u64().filter(|n| *n != 0) {
                out.insert(key.clone(), json!(n));
            }
        }
    }
    Value::Object(out)
}

/// Event names only, with counts.
fn event_counts(events: &Value) -> Value {
    let mut counts = std::collections::BTreeMap::new();
    for event in events.as_array().into_iter().flatten() {
        if let Some(name) = event["event"].as_str() {
            *counts.entry(name.to_string()).or_insert(0u64) += 1;
        }
    }
    json!(counts)
}

fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
        .to_string()
}

fn public_of(p: &Phone) -> PublicKey {
    serde_json::from_value(p.own["public_key"].clone()).unwrap()
}

fn node_of(p: &Phone) -> NodeId {
    serde_json::from_value(p.own["id"].clone()).unwrap()
}

fn names_by_key(phones: &[&mut Phone]) -> BTreeMap<PublicKey, &'static str> {
    phones
        .iter()
        .enumerate()
        .map(|(i, p)| (public_of(p), PHONE_NAMES[i]))
        .collect()
}

fn names_by_node(phones: &[&mut Phone]) -> BTreeMap<NodeId, &'static str> {
    phones
        .iter()
        .enumerate()
        .map(|(i, p)| (node_of(p), PHONE_NAMES[i]))
        .collect()
}

fn book_of(phones: &mut [&mut Phone], i: usize, nodes: &BTreeMap<NodeId, &'static str>) -> Value {
    let host = phones[i].b.host.as_ref().unwrap();
    let journal = host.internet.as_ref().unwrap().journal();
    host.runtime
        .block_on(pathweft_node::internet::publisher::book_report(
            &journal,
            now(),
            nodes,
        ))
        .unwrap()
}

fn number(value: &Value) -> String {
    value.as_u64().map_or_else(|| "-".into(), |n| n.to_string())
}

/// Attempted publications in book transitions, split between non-direct rows
/// (group copies, receipts, hellos, control, ...), one-to-one `"direct"` rows
/// (`Features` / reactions), and refused handshakes (deferred handshakes send
/// no event, so they are not publications).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct AttemptCounts {
    publications: usize,
    direct: usize,
    refused: usize,
}

impl AttemptCounts {
    fn add(self, other: Self) -> Self {
        Self {
            publications: self.publications + other.publications,
            direct: self.direct + other.direct,
            refused: self.refused + other.refused,
        }
    }
}

fn attempt_counts(rows: &[Value]) -> AttemptCounts {
    let mut counts = AttemptCounts::default();
    for row in rows {
        let outcome = row["outcome"].as_str().unwrap_or("");
        let detail = row["detail"].as_str().unwrap_or("");
        if outcome == "deferred" && detail.contains("handshake") {
            counts.refused += 1;
        } else if row["kind"].as_str() == Some("direct") {
            counts.direct += 1;
        } else {
            counts.publications += 1;
        }
    }
    counts
}

/// The publication check, pure so both bounds can be shown to fail in a unit test.
fn check_publication_caps(
    counts: AttemptCounts,
    cap: usize,
    direct_cap: usize,
) -> Result<(), String> {
    if counts.publications > cap {
        Err(format!(
            "{} publications, over the cap of {cap}",
            counts.publications
        ))
    } else if counts.direct > direct_cap {
        Err(format!(
            "{} direct publications, over the cap of {direct_cap}",
            counts.direct
        ))
    } else {
        Ok(())
    }
}

/// Every phone's book transitions, in order.
fn transitions_of(phones: &mut [&mut Phone]) -> Vec<Vec<Value>> {
    let nodes = names_by_node(phones);
    (0..phones.len())
        .map(|i| {
            book_of(phones, i, &nodes)["transitions"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

/// Every phone's transitions after its baseline, still grouped by phone.
fn transitions_since(phones: &mut [&mut Phone], baseline: &[usize]) -> Vec<Vec<Value>> {
    transitions_of(phones)
        .into_iter()
        .enumerate()
        .map(|(i, rows)| rows.into_iter().skip(baseline[i]).collect())
        .collect()
}

/// Attempted publications across all phones, from the start of their books.
fn publication_count(phones: &mut [&mut Phone]) -> AttemptCounts {
    transitions_of(phones)
        .iter()
        .map(|rows| attempt_counts(rows))
        .fold(AttemptCounts::default(), AttemptCounts::add)
}

/// Relay traffic for the group sends, from the book transitions: a row the
/// relay accepted, or a "deadline" row (the relay stored the event but its
/// answer came after the 15 s attempt limit). A deadline row counts only
/// because every copy is asserted delivered first.
#[derive(Default, Debug, PartialEq, Eq)]
struct GroupTraffic {
    copy_pairs: BTreeSet<(usize, String)>,
    receipt_phones: BTreeSet<usize>,
    accepted_copies: usize,
    deadline_copies: usize,
    accepted_receipts: usize,
    deadline_receipts: usize,
}

impl GroupTraffic {
    fn receipt_rows(&self) -> usize {
        self.accepted_receipts + self.deadline_receipts
    }
}

/// How a transition row counts as relay traffic: "accepted", or "deadline".
fn traffic_word(row: &Value) -> Option<&'static str> {
    match row["outcome"].as_str() {
        Some("accepted") => Some("accepted"),
        Some("transient") if row["detail"] == "deadline" => Some("deadline"),
        _ => None,
    }
}

/// Collect relay traffic per phone index. Copy rows name their member; receipt
/// rows do not, so receipts are only known per phone. A deadline row counts
/// only when `delivered` says every copy was proven delivered.
fn group_traffic(rows_by_phone: &[Vec<Value>], delivered: bool) -> GroupTraffic {
    let mut traffic = GroupTraffic::default();
    for (phone, rows) in rows_by_phone.iter().enumerate() {
        for row in rows {
            let Some(word) = traffic_word(row) else {
                continue;
            };
            if word == "deadline" && !delivered {
                continue;
            }
            match row["kind"].as_str() {
                Some("group copy") => {
                    if word == "accepted" {
                        traffic.accepted_copies += 1;
                    } else {
                        traffic.deadline_copies += 1;
                    }
                    traffic
                        .copy_pairs
                        .insert((phone, row["member"].as_str().unwrap_or("-").to_string()));
                }
                Some("group receipt") => {
                    if word == "accepted" {
                        traffic.accepted_receipts += 1;
                    } else {
                        traffic.deadline_receipts += 1;
                    }
                    traffic.receipt_phones.insert(phone);
                }
                _ => {}
            }
        }
    }
    traffic
}

/// What the traffic does not prove yet: copy pairs with no row, receipt phones
/// with no row, and receipt rows short of the expected total.
#[derive(Debug, Default, PartialEq, Eq)]
struct GroupGaps {
    copy_pairs: Vec<(usize, String)>,
    receipt_phones: Vec<usize>,
    receipt_rows: usize,
}

impl GroupGaps {
    fn is_empty(&self) -> bool {
        self.copy_pairs.is_empty() && self.receipt_phones.is_empty() && self.receipt_rows == 0
    }
}

fn group_gaps(
    traffic: &GroupTraffic,
    expected_copy_pairs: &BTreeSet<(usize, String)>,
    expected_receipt_phones: &BTreeSet<usize>,
    expected_receipts: usize,
) -> GroupGaps {
    GroupGaps {
        copy_pairs: expected_copy_pairs
            .difference(&traffic.copy_pairs)
            .cloned()
            .collect(),
        receipt_phones: expected_receipt_phones
            .difference(&traffic.receipt_phones)
            .copied()
            .collect(),
        receipt_rows: expected_receipts.saturating_sub(traffic.receipt_rows()),
    }
}

/// A deadline row counts as relay traffic, because its copy was delivered.
#[test]
fn a_deadline_row_proves_relay_traffic() {
    let rows = vec![vec![
        json!({"kind":"group copy","member":"B","outcome":"transient","detail":"deadline"}),
    ]];
    let traffic = group_traffic(&rows, true);
    assert_eq!((traffic.accepted_copies, traffic.deadline_copies), (0, 1));
    let expected = BTreeSet::from([(0, "B".to_string())]);
    assert!(group_gaps(&traffic, &expected, &BTreeSet::new(), 0).is_empty());
    // The same row proves nothing when the copy is not known to be delivered.
    assert_eq!(group_traffic(&rows, false).deadline_copies, 0);
}

/// Enough rows in total do not hide one copy pair with no row at all.
#[test]
fn enough_rows_do_not_hide_a_missing_copy_pair() {
    let rows = vec![vec![
        json!({"kind":"group copy","member":"B","outcome":"accepted","detail":""}),
        json!({"kind":"group copy","member":"B","outcome":"accepted","detail":""}),
        json!({"kind":"group copy","member":"B","outcome":"accepted","detail":""}),
    ]];
    let traffic = group_traffic(&rows, true);
    let expected = BTreeSet::from([(0, "B".to_string()), (0, "C".to_string())]);
    let gaps = group_gaps(&traffic, &expected, &BTreeSet::new(), 0);
    assert_eq!(gaps.copy_pairs, vec![(0, "C".to_string())]);
}

#[test]
fn a_missing_receipt_phone_or_total_fails() {
    let rows = vec![vec![
        json!({"kind":"group receipt","outcome":"accepted","detail":""}),
        json!({"kind":"group receipt","outcome":"transient","detail":"deadline"}),
    ]];
    let traffic = group_traffic(&rows, true);
    let phones = BTreeSet::from([0, 1]);
    let gaps = group_gaps(&traffic, &BTreeSet::new(), &phones, 4);
    assert_eq!(gaps.receipt_phones, vec![1]);
    assert_eq!(gaps.receipt_rows, 2);
}

/// The publication cap for the two group sends.
///
/// Four copies and their four receipts are eight packets. A packet's schedule
/// keeps at most three relays and completes after two accepted writes, so
/// allow three attempts per packet for the first round. Add one retry per
/// packet, and 16 for hellos, session acknowledgements, membership control rows
/// and a second retry. The mock run has two relays and the live run up to three
/// replicas: `packets * relays.clamp(1, 3) + packets + 16`, so 40 there and 48
/// live.
fn group_publication_cap(copies: usize, relays: usize) -> usize {
    let packets = 2 * copies;
    packets * relays.clamp(1, 3) + packets + 16
}

/// The publication cap for one-to-one `"direct"` rows (`Features` frames) in
/// the three-phone relay checks.
///
/// The three phones form `pairs` (3) contact pairs in both directions (6
/// directed links), and no reactions are sent. In `node/features.rs`, each
/// direction asks with `ASK_PAUSES_MS = [15 s, 60 s, 10 min]` (1st at 0 s,
/// 2nd after 15 s, 3rd after +60 s = 75 s; a 4th waits +10 min = 675 s, past
/// both the mock run and the 600 s live deadline), so at most 3 asks per
/// direction can fire within the test. Answers are suppressed for
/// `ANSWER_QUIET_MS = 12 h`, except for the one-time rise of a peer's version
/// to 3, so at most 1 answer per direction can fire within the test. That is
/// at most `2 * pairs * (3 + 1)` = 24 packets. Each packet's schedule keeps at
/// most three relays plus one retry: `packets * relays.clamp(1, 3) + packets`,
/// so 72 on two mock relays and 96 on three live relays.
fn direct_publication_cap(pairs: usize, relays: usize) -> usize {
    let packets = 2 * pairs * (3 + 1);
    packets * relays.clamp(1, 3) + packets
}

#[test]
fn the_group_publication_cap_can_fail() {
    let rows = vec![
        json!({"kind":"group copy","outcome":"accepted","detail":""}),
        json!({"kind":"group copy","outcome":"deferred","detail":"connect handshake http 403"}),
        json!({"kind":"group receipt","outcome":"transient","detail":"publish rate-limited"}),
        json!({"kind":"direct","outcome":"accepted","detail":""}),
        json!({"kind":"direct","outcome":"deferred","detail":"connect handshake http 403"}),
    ];
    assert_eq!(
        attempt_counts(&rows),
        AttemptCounts {
            publications: 2,
            direct: 1,
            refused: 2,
        }
    );
    assert_eq!(group_publication_cap(4, 2), 40);
    assert_eq!(group_publication_cap(4, 3), 48);
    assert_eq!(direct_publication_cap(3, 2), 72);
    assert_eq!(direct_publication_cap(3, 3), 96);
    let cap = group_publication_cap(1, 1);
    let direct_cap = direct_publication_cap(1, 1);
    let at_cap = AttemptCounts {
        publications: cap,
        direct: direct_cap,
        refused: 0,
    };
    assert!(check_publication_caps(at_cap, cap, direct_cap).is_ok());
    assert!(
        check_publication_caps(
            AttemptCounts {
                publications: cap + 1,
                ..at_cap
            },
            cap,
            direct_cap
        )
        .is_err()
    );
    assert!(
        check_publication_caps(
            AttemptCounts {
                direct: direct_cap + 1,
                ..at_cap
            },
            cap,
            direct_cap
        )
        .is_err()
    );
}

/// Everything a phone can say about one moment: relays and bindings, the publisher book, the
/// return queue and counters. No ids, keys, message text or URLs beyond relay hosts.
fn print_phones(phones: &mut [&mut Phone], tag: &str) {
    let by_key = names_by_key(phones);
    let by_node = names_by_node(phones);
    eprintln!("---- phones {tag} ----");
    for i in 0..phones.len() {
        let internet = phones[i].status();
        let report = book_of(phones, i, &by_node);
        let mut budgets: BTreeMap<String, u64> = report["budgets"]
            .as_object()
            .map(|map| {
                map.iter()
                    .map(|(host, pause)| (host.clone(), pause.as_u64().unwrap_or(0)))
                    .collect()
            })
            .unwrap_or_default();
        eprintln!(
            "phone {}: internet state {} reason {} degraded {} relay_changes {}",
            PHONE_NAMES[i],
            internet["state"],
            internet["network"]["reason"],
            internet["degraded"],
            internet["relay_changes"]
        );
        // How each relay's publications went, from the recorded transitions:
        // accepted on a fresh connection, reused, redialled, or a refused handshake.
        let mut uses: BTreeMap<String, [u64; 4]> = BTreeMap::new();
        for row in report["transitions"].as_array().into_iter().flatten() {
            let host = row["host"].as_str().unwrap_or("?");
            let outcome = row["outcome"].as_str().unwrap_or("");
            let detail = row["detail"].as_str().unwrap_or("");
            let slot = if outcome == "deferred" && detail.contains("handshake") {
                3
            } else if outcome == "accepted" {
                if detail.contains("redialled") {
                    2
                } else if detail.contains("reused") {
                    1
                } else {
                    0
                }
            } else {
                continue;
            };
            uses.entry(host.to_string()).or_default()[slot] += 1;
        }
        for relay in internet["relays"].as_array().into_iter().flatten() {
            let host = relay["host"].as_str().unwrap_or("?");
            eprintln!(
                "  relay {host}: in_use {} verdict {} retry_after {} budget_pause {}s",
                relay["in_use"],
                relay["verdict"],
                number(&relay["retry_after"]),
                budgets.remove(host).unwrap_or(0)
            );
            if let Some(n) = uses.get(host) {
                eprintln!(
                    "    accepted fresh {} reused {} redialled {} paused (429/503) {}",
                    n[0], n[1], n[2], n[3]
                );
            }
        }
        for (host, pause) in budgets {
            eprintln!("  relay {host}: budget_pause {pause}s");
        }
        let (snap, updates) = {
            let host = phones[i].b.host.as_ref().unwrap();
            let store = host.internet.as_ref().unwrap().store.clone();
            (
                host.runtime.block_on(store.snapshot(now())).unwrap(),
                host.runtime.block_on(store.relay_updates(now())).unwrap(),
            )
        };
        if snap.bindings.is_empty() {
            eprintln!("  bindings: none");
        }
        for binding in &snap.bindings {
            let name = by_key.get(&binding.remote.identity).copied().unwrap_or("?");
            let local: Vec<_> = binding
                .local
                .relays
                .iter()
                .map(|url| host_of(url))
                .collect();
            let remote: Vec<_> = binding
                .remote
                .relays
                .iter()
                .map(|url| host_of(url))
                .collect();
            let proposed: Option<Vec<_>> = updates
                .iter()
                .find(|update| update.identity == binding.remote.identity)
                .map(|update| update.relays.iter().map(|url| host_of(url)).collect());
            eprintln!(
                "  binding {name}: local relays {local:?} remote relays {remote:?} proposed {proposed:?}"
            );
        }
        for schedule in report["schedules"].as_array().into_iter().flatten() {
            let detail = &schedule["detail"];
            let replicas = detail["replicas"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|replica| {
                    format!(
                        "{} accepted={} blocked={} failures={} next={}s",
                        replica["host"],
                        replica["accepted"],
                        replica["blocked"],
                        replica["failures"],
                        number(&replica["until_next"])
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            eprintln!(
                "  schedule {} {}: status {} query_in {}s redelivery_in {}s; {replicas}",
                schedule["kind"],
                schedule["member"],
                detail["status"],
                number(&detail["query_in"]),
                number(&detail["redelivery_in"])
            );
        }
        let waiting = {
            let host = phones[i].b.host.as_ref().unwrap();
            let journal = host.internet.as_ref().unwrap().journal();
            host.runtime
                .block_on(pathweft_node::internet::endpoint::returns_waiting(&journal))
                .unwrap()
        };
        eprintln!("  returns waiting: {waiting}");
        let status = phones[i].call("request", json!({"command":"status"}));
        eprintln!("  group_network {}", nonzero(&status["group_network"]));
        eprintln!("  group_messages {}", nonzero(&status["group_messages"]));
        eprintln!("  internet counters {}", internet_counters(&status));
        let events = phones[i].call("events", json!({}));
        eprintln!("  events {}", event_counts(&events["events"]));
    }
    eprintln!(
        "  relay readers: connected is relay in_use; read errors, back-off, live subscription and last scan are not exposed"
    );
}

/// Transitions since the send: relay outcomes from each phone's book, then stored and delivered.
#[allow(clippy::needless_range_loop)]
fn send_transitions(
    phones: &mut [&mut Phone],
    sender: usize,
    sent_at: u64,
    traces: &[CopyTrace],
    stored: &[Option<Duration>; 3],
) -> Vec<(Duration, String)> {
    let nodes = names_by_node(phones);
    let mut out = vec![];
    for i in 0..phones.len() {
        let report = book_of(phones, i, &nodes);
        for row in report["transitions"].as_array().into_iter().flatten() {
            let at = row["at"].as_u64().unwrap_or(0);
            if at < sent_at {
                continue;
            }
            let kind = row["kind"].as_str().unwrap_or("?");
            let member = row["member"].as_str().unwrap_or("-");
            let host = row["host"].as_str().unwrap_or("?");
            let outcome = row["outcome"].as_str().unwrap_or("?");
            let detail = row["detail"].as_str().unwrap_or("");
            let suffix = if detail.is_empty() {
                String::new()
            } else {
                format!(" [{detail}]")
            };
            let text = match kind {
                "group copy" => format!(
                    "{} copy to {member} {outcome} by {host}{suffix}",
                    PHONE_NAMES[i]
                ),
                "group receipt" => {
                    format!("{} receipt {outcome} by {host}{suffix}", PHONE_NAMES[i])
                }
                _ => format!("{} {kind} {outcome} by {host}{suffix}", PHONE_NAMES[i]),
            };
            out.push((Duration::from_secs(at.saturating_sub(sent_at)), text));
        }
    }
    for trace in traces {
        if let Some(at) = trace.delivered {
            out.push((
                at,
                format!(
                    "{} marked delivered for {}",
                    PHONE_NAMES[sender], trace.member
                ),
            ));
        }
    }
    for (i, at) in stored.iter().enumerate() {
        if let Some(at) = at {
            out.push((*at, format!("{} stored it", PHONE_NAMES[i])));
        }
    }
    out.sort_by_key(|(at, _)| *at);
    out
}

/// One compact diagnostic block, with no ids, keys, URLs beyond relay hosts, or message text.
fn print_group_send(
    phones: &mut [&mut Phone],
    sender: usize,
    step: &str,
    elapsed: Duration,
    sent_at: u64,
    traces: &[CopyTrace],
    stored: &[Option<Duration>; 3],
) {
    eprintln!(
        "---- group send {step}: sender {}, {:.1}s ----",
        PHONE_NAMES[sender],
        elapsed.as_secs_f64()
    );
    for trace in traces {
        eprintln!(
            "copy to {}: outbox {} (delivered at {})",
            trace.member,
            timeline(&trace.outbox),
            at_time(trace.delivered)
        );
        eprintln!(
            "copy to {}: group_deliveries {}",
            trace.member,
            timeline(&trace.status)
        );
    }
    for i in 0..3 {
        if i != sender {
            eprintln!(
                "recipient {}: stored {} at {}",
                PHONE_NAMES[i],
                stored[i].is_some(),
                at_time(stored[i])
            );
        }
    }
    print_phones(phones, "after the send");
    eprintln!("---- transitions since the send ----");
    for (at, text) in send_transitions(phones, sender, sent_at, traces, stored) {
        eprintln!("  {:.1}s {text}", at.as_secs_f64());
    }
}

/// A group message, sent by the owner, with the per-copy delivery times. On success and on a
/// timeout it prints the state of each copy, each recipient and each phone.
#[allow(clippy::too_many_arguments)]
fn send_group_message(
    a: &mut Phone,
    b: &mut Phone,
    c: &mut Phone,
    sender: usize,
    group: &Value,
    text: &str,
    members: usize,
    secs: u64,
    step: &str,
    limit: &RunLimit,
) -> (String, Vec<Duration>) {
    let mut phones = [a, b, c];
    // Start the event record at the send.
    for phone in phones.iter_mut() {
        phone.call("events", json!({}));
    }
    let sent = phones[sender].call(
        "request",
        json!({"command":"group_message_send","group":group,"text":text}),
    );
    assert_eq!(
        sent["fanout_copies"].as_u64(),
        Some(members as u64),
        "{step}: wrong fan-out"
    );
    let id = sent["message_id"].as_str().unwrap().to_string();
    let sent_at = now();
    let start = Instant::now();
    let allowed = limit.secs(secs);
    let mut traces: Vec<CopyTrace> = (0..members).map(|_| CopyTrace::default()).collect();
    let mut at: Vec<Option<Duration>> = vec![None; members];
    let mut stored: [Option<Duration>; 3] = [None; 3];
    let mut last_count: Option<Instant> = None;
    loop {
        let elapsed = start.elapsed();
        if let Some(rec) = outbox_record(&mut *phones[sender], group, &id) {
            let deliveries = rec["deliveries"].as_array().unwrap();
            assert_eq!(deliveries.len(), members, "{step}: one copy per member");
            for (i, delivery) in deliveries.iter().enumerate() {
                if traces[i].member.is_empty() {
                    let member = phone_index(&phones, &delivery["member"])
                        .expect("a copy is addressed to one of the three phones");
                    traces[i].member = PHONE_NAMES[member].to_string();
                    traces[i].member_id = delivery["member"].as_str().unwrap_or_default().into();
                }
                note(
                    &mut traces[i].outbox,
                    elapsed,
                    delivery["state"].as_str().unwrap_or("?").into(),
                );
                if delivery["state"] == "delivered" && at[i].is_none() {
                    at[i] = Some(elapsed);
                    traces[i].delivered = Some(elapsed);
                }
            }
        }
        let status = phones[sender].status();
        let deliveries = status.get("group_deliveries").and_then(|map| map.get(&id));
        for trace in traces.iter_mut() {
            if trace.member_id.is_empty() {
                continue;
            }
            let state = deliveries
                .and_then(|map| map.get(&trace.member_id))
                .and_then(Value::as_str)
                .unwrap_or("none");
            note(&mut trace.status, elapsed, state.into());
        }
        for recipient in 0..3 {
            if recipient == sender || stored[recipient].is_some() {
                continue;
            }
            let rows = phones[recipient]
                .call("request", json!({"command":"group_messages","group":group}));
            let has = rows["messages"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["message_id"].as_str() == Some(id.as_str()))
            });
            if has {
                stored[recipient] = Some(elapsed);
            }
        }
        if at.iter().all(Option::is_some) {
            print_group_send(
                &mut phones,
                sender,
                step,
                elapsed,
                sent_at,
                &traces,
                &stored,
            );
            break;
        }
        limit.check_time(step);
        // Counting clones the books, so at most once a second, and only when
        // the run has a cap.
        if limit.counts()
            && last_count.is_none_or(|last: Instant| last.elapsed() >= Duration::from_secs(1))
        {
            limit.check_publications(step, publication_count(&mut phones));
            last_count = Some(Instant::now());
        }
        if elapsed >= Duration::from_secs(allowed) {
            print_group_send(
                &mut phones,
                sender,
                step,
                elapsed,
                sent_at,
                &traces,
                &stored,
            );
            panic!("timed out after {allowed}s waiting for {step}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    (id, at.into_iter().map(Option::unwrap).collect())
}

fn outbox_record(p: &mut Phone, group: &Value, id: &str) -> Option<Value> {
    let out = p.call(
        "request",
        json!({"command":"group_message_outbox","group":group}),
    );
    out["records"]
        .as_array()?
        .iter()
        .find(|r| r["message_id"].as_str() == Some(id))
        .cloned()
}

fn stored_once(p: &mut Phone, group: &Value, id: &str) {
    let rows = p.call("request", json!({"command":"group_messages","group":group}));
    let count = rows["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["message_id"].as_str() == Some(id))
        .count();
    assert_eq!(count, 1, "a recipient did not store the copy exactly once");
}

struct RelayCheck {
    relays: Vec<String>,
    pairing: Duration,
    copy_times: Vec<Duration>,
    wraps: Vec<usize>,
    copies: usize,
    publications: usize,
    direct: usize,
    refused: usize,
    cap: usize,
    direct_cap: usize,
    accepted_copies: usize,
    deadline_copies: usize,
    accepted_receipts: usize,
    deadline_receipts: usize,
    summaries: Vec<u64>,
    cancelled: usize,
}

/// The live relay check body, shared by the mock and the live test. It pairs three already
/// online bridges (all with internet groups on and the A7 start hold set), makes a 3-person
/// group locally, sends a short and a near-maximum text, and checks the delivery result.
fn group_relay_check(
    a: Phone,
    b: Phone,
    mut c: Phone,
    secs: u64,
    lab: Option<&Lab>,
    default_only: bool,
    limit: &RunLimit,
) -> RelayCheck {
    let pairing = Instant::now();
    // Start all three exchanges first; their active confirmations then overlap.
    // The idle phone's publications are passed as the base, so the cap counts
    // the whole run while a pairing borrows only two phones.
    let base = publication_count(&mut [&mut c]);
    let (a, mut b) = pair_begin_limited(a, b, secs, limit, base);
    let base = publication_count(&mut [&mut b]);
    let (mut a, c) = pair_begin_limited(a, c, secs, limit, base);
    let base = publication_count(&mut [&mut a]);
    let (mut b, mut c) = pair_begin_limited(b, c, secs, limit, base);
    wait_step_limited(limit, "all three contacts become active", secs, || {
        let done = is_active(&mut a, &b)
            && is_active(&mut b, &a)
            && is_active(&mut a, &c)
            && is_active(&mut c, &a)
            && is_active(&mut b, &c)
            && is_active(&mut c, &b);
        let count = if limit.counts() {
            publication_count(&mut [&mut a, &mut b, &mut c])
        } else {
            AttemptCounts::default()
        };
        (done, count)
    });
    let pairing = pairing.elapsed();
    print_phones(&mut [&mut a, &mut b, &mut c], "after pairing");

    let mut relays: Vec<String> = a.status()["relays"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["in_use"] == true)
        .filter_map(|r| r["host"].as_str().map(str::to_owned))
        .collect();
    relays.sort();
    relays.dedup();
    assert!(!relays.is_empty(), "no relay is in use");
    assert!(
        !relays.iter().any(|h| h.contains("damus")),
        "the excluded relay is in use"
    );
    if default_only {
        assert_eq!(
            a.status()["custom_only"],
            false,
            "the live run uses the default relays"
        );
    }

    // A 3-person group made locally: the membership log is handed over by export and ingest,
    // so no membership packet needs a relay. Internet is off meanwhile, so the control rows the
    // local membership writes queue can be cancelled before any of them reaches a relay.
    for p in [&mut a, &mut b, &mut c] {
        p.enable(false);
    }
    wait_step_limited(
        limit,
        "internet is off while the group is made",
        secs,
        || {
            let done = [&mut a, &mut b, &mut c]
                .into_iter()
                .all(|p| p.status()["state"] == "off");
            let count = if limit.counts() {
                publication_count(&mut [&mut a, &mut b, &mut c])
            } else {
                AttemptCounts::default()
            };
            (done, count)
        },
    );
    let group = a.call(
        "request",
        json!({"command":"group_create","name":"Relay check","channel":"test.groups"}),
    )["group"]
        .clone();
    for p in [&mut b, &mut c] {
        a.call(
            "request",
            json!({"command":"group_add","group":group,"contact":p.own["id"],"label":""}),
        );
    }
    let events =
        a.call("request", json!({"command":"group_export","group":group}))["events"].clone();
    for p in [&mut b, &mut c] {
        for event in events.as_array().unwrap() {
            p.call(
                "request",
                json!({"command":"group_ingest","group":group,"contact":a.own["id"],
                    "events":[event.clone()]}),
            );
        }
    }
    let cancelled: usize = [&a, &b, &c].into_iter().map(Phone::cancel_group_logs).sum();
    assert!(
        cancelled > 0,
        "no membership row was waiting to be cancelled"
    );
    for p in [&mut a, &mut b, &mut c] {
        p.enable(true);
    }
    wait_step_limited(limit, "internet is on again", secs, || {
        let done = [&mut a, &mut b, &mut c]
            .into_iter()
            .all(|p| p.status()["state"] == "on");
        let count = if limit.counts() {
            publication_count(&mut [&mut a, &mut b, &mut c])
        } else {
            AttemptCounts::default()
        };
        (done, count)
    });
    print_phones(&mut [&mut a, &mut b, &mut c], "before the send");
    for p in [&mut b, &mut c] {
        p.call("request", json!({"command":"group_messages","group":group}));
    }

    let baseline: Vec<usize> = lab
        .map(|l| {
            l.relays
                .iter()
                .map(|r| r.events.lock().unwrap().len())
                .collect()
        })
        .unwrap_or_default();
    // The book transitions before the group send: only later rows are counted.
    let transition_baseline: Vec<usize> = transitions_of(&mut [&mut a, &mut b, &mut c])
        .iter()
        .map(Vec::len)
        .collect();

    let (short, short_times) = send_group_message(
        &mut a,
        &mut b,
        &mut c,
        0,
        &group,
        "short group text",
        2,
        secs,
        "A's short copy",
        limit,
    );
    let (long, long_times) = send_group_message(
        &mut a,
        &mut b,
        &mut c,
        1,
        &group,
        &"b".repeat(511),
        2,
        secs,
        "B's near-maximum copy",
        limit,
    );

    // A's copy is stored once by B and C; B's by A and C.
    stored_once(&mut b, &group, &short);
    stored_once(&mut c, &group, &short);
    stored_once(&mut a, &group, &long);
    stored_once(&mut c, &group, &long);

    // Each sender's outbox shows delivered for both members. A delivered copy
    // is answered with one receipt, so the receipt total equals the copy total
    // and is not counted separately.
    let member_index: BTreeMap<String, usize> = [&a, &b, &c]
        .into_iter()
        .enumerate()
        .map(|(i, p)| (p.own["id"].as_str().unwrap_or_default().to_string(), i))
        .collect();
    let mut copies = 0;
    let mut expected_copy_pairs = BTreeSet::new();
    let mut expected_receipt_phones = BTreeSet::new();
    for (sender, p, id) in [(0, &mut a, &short), (1, &mut b, &long)] {
        let rec = outbox_record(p, &group, id).expect("the sent record is in the outbox");
        let deliveries = rec["deliveries"].as_array().unwrap();
        assert_eq!(deliveries.len(), 2, "a sender has one copy per member");
        assert!(
            deliveries.iter().all(|d| d["state"] == "delivered"),
            "a sender's outbox is not delivered for both members"
        );
        for delivery in deliveries {
            let member = member_index
                .get(delivery["member"].as_str().unwrap_or_default())
                .copied()
                .expect("a copy is addressed to one of the three phones");
            expected_copy_pairs.insert((sender, PHONE_NAMES[member].to_string()));
            expected_receipt_phones.insert(member);
        }
        copies += deliveries.len();
    }
    assert_eq!(copies, 4);
    // Wait up to 10 s for the books to prove the traffic: every copy pair and
    // receipt phone has a row, and the receipt rows reach their total. A copy
    // row counts when accepted or when its answer came after the 15 s attempt
    // limit ("deadline"), because every copy above is delivered. Receipt rows
    // cannot name their pair, so receipts are checked per phone.
    let evidence = Instant::now();
    let (rows_by_phone, traffic) = loop {
        let rows_by_phone = transitions_since(&mut [&mut a, &mut b, &mut c], &transition_baseline);
        let traffic = group_traffic(&rows_by_phone, true);
        let gaps = group_gaps(
            &traffic,
            &expected_copy_pairs,
            &expected_receipt_phones,
            copies,
        );
        if gaps.is_empty() {
            break (rows_by_phone, traffic);
        }
        limit.check_time("the group relay transitions");
        assert!(
            evidence.elapsed() < Duration::from_secs(10),
            "after 10s, group relay traffic is missing: {gaps:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    // The publication count is read after that wait, from its final rows.
    let rows: Vec<Value> = rows_by_phone.into_iter().flatten().collect();
    let counts = attempt_counts(&rows);
    let cap = group_publication_cap(copies, relays.len());
    let direct_cap = direct_publication_cap(3, relays.len());
    if let Err(over) = check_publication_caps(counts, cap, direct_cap) {
        panic!(
            "the group send made {over} (publications {}/{cap}, direct {}/{direct_cap}, refused handshakes {})",
            counts.publications, counts.direct, counts.refused
        );
    }

    // No group summary may be left: the A7 hold suppresses every start.
    let mut summaries = vec![];
    for p in [&mut a, &mut b, &mut c] {
        let status = p.call("request", json!({"command":"status"}));
        summaries.push(
            status["group_network"]["summaries_sent"]
                .as_u64()
                .unwrap_or(0),
        );
    }
    assert!(
        summaries.iter().all(|&n| n == 0),
        "a group summary was sent: {summaries:?}"
    );

    // Wrap sizes and relay event count, where a lab relay can be read.
    let wraps: Vec<usize> = lab
        .map(|l| {
            l.relays
                .iter()
                .enumerate()
                .flat_map(|(i, r)| {
                    let events = r.events.lock().unwrap();
                    events
                        .iter()
                        .skip(baseline[i])
                        .map(|e| serde_json::to_string(e).unwrap().len())
                        .collect::<Vec<_>>()
                })
                .collect()
        })
        .unwrap_or_default();
    if lab.is_some() {
        // Informational only: these events also include personal traffic (hello and
        // session acknowledgements), which is why the packet budget is counted above.
        eprintln!("relay events after the sends: {}", wraps.len());
    }
    let mut copy_times = short_times;
    copy_times.extend(long_times);
    RelayCheck {
        relays,
        pairing,
        copy_times,
        wraps,
        copies,
        publications: counts.publications,
        direct: counts.direct,
        refused: counts.refused,
        cap,
        direct_cap,
        accepted_copies: traffic.accepted_copies,
        deadline_copies: traffic.deadline_copies,
        accepted_receipts: traffic.accepted_receipts,
        deadline_receipts: traffic.deadline_receipts,
        summaries,
        cancelled,
    }
}

fn report(check: &RelayCheck) {
    eprintln!("relay hosts used: {}", check.relays.join(", "));
    eprintln!("pairing: {:?}", check.pairing);
    for (i, at) in check.copy_times.iter().enumerate() {
        eprintln!("copy {} delivered: {:?}", i + 1, at);
    }
    if check.wraps.is_empty() {
        eprintln!("wrap sizes: not available");
    } else {
        eprintln!("wrap sizes: {:?}", check.wraps);
    }
    eprintln!(
        "group packets: {} copies, each delivered with a receipt",
        check.copies
    );
    eprintln!(
        "group publications: {} (cap {}), direct {} (cap {}), refused handshakes {}",
        check.publications, check.cap, check.direct, check.direct_cap, check.refused
    );
    eprintln!(
        "group traffic rows: copies accepted {} deadline {}; receipts accepted {} deadline {} (a deadline row counts only because every copy is delivered)",
        check.accepted_copies,
        check.deadline_copies,
        check.accepted_receipts,
        check.deadline_receipts
    );
    eprintln!(
        "group summaries sent: {:?}; membership rows cancelled: {}",
        check.summaries, check.cancelled
    );
}

/// The live check on the mock relays: the same body as the live test, so its logic runs in
/// every test run.
#[test]
fn group_copies_and_receipts_through_mock_relays() {
    let lab = Lab::new();
    let (a, b, c) = (
        online_groups(&lab),
        online_groups(&lab),
        online_groups(&lab),
    );
    let started = Instant::now();
    // 120 s per step, not 50: about 35 s is the whole test alone and a single
    // copy takes 1 to 9 s, but under the suite's load a step can pass 60 s
    // only after counted 30 s retries.
    let check = group_relay_check(a, b, c, 120, Some(&lab), false, &RunLimit::none());
    report(&check);
    eprintln!("mock group relay check took: {:?}", started.elapsed());
}

/// Three bridges through the default public relays: throwaway identities, a 3-person group made
/// locally, a short and a near-maximum text. Opt-in only:
/// `PW_LIVE_RELAYS=1 cargo test -p pathweft-android --lib live_group_through_default_relays -- --ignored`
#[test]
#[ignore]
fn live_group_through_default_relays() {
    assert!(internet::live_relays(), "set PW_LIVE_RELAYS=1");
    assert!(
        !internet_settings::DEFAULT_RELAYS
            .iter()
            .any(|url| url.contains("relay.damus.io")),
        "the excluded relay must not be a default relay"
    );
    let limit = RunLimit::live();
    let mut phones = [Phone::new(), Phone::new(), Phone::new()];
    for p in &mut phones {
        p.internet_groups();
        p.start();
        p.network("1", false);
        // A7: before internet is enabled.
        p.hold_internet_starts(true);
        p.enable(true);
    }
    wait_step_limited(&limit, "all three internet services are on", 300, || {
        let done = phones.iter_mut().all(|p| p.status()["state"] == "on");
        let count = if limit.counts() {
            let mut refs: Vec<&mut Phone> = phones.iter_mut().collect();
            publication_count(&mut refs)
        } else {
            AttemptCounts::default()
        };
        (done, count)
    });
    let [a, b, c] = phones;
    let check = group_relay_check(a, b, c, 300, None, true, &limit);
    report(&check);
}

// ---- Publication failure detail and one-relay probe ----

#[derive(Default)]
struct ProbeVerifier {
    seen: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ids: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl EventVerifier for ProbeVerifier {
    async fn verify(&self, event: Value, _now: u64) -> anyhow::Result<Option<VerifiedWork>> {
        // A relay may send the same stored event on the live and the history
        // subscription; count each event once.
        let id = event["id"].as_str().unwrap_or_default().to_string();
        if self.ids.lock().unwrap().insert(id) {
            self.seen.fetch_add(1, Ordering::Relaxed);
        }
        Ok(None)
    }
}

struct ProbeDispatcher;

impl IngressDispatcher for ProbeDispatcher {
    async fn completed(&self, _pending: &Pending) -> anyhow::Result<bool> {
        Ok(false)
    }
    async fn dispatch(&self, _pending: &Pending) -> anyhow::Result<Delivery> {
        Ok(Delivery::Delivered)
    }
}

fn fixed_error(error: &anyhow::Error) -> String {
    error
        .to_string()
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(48)
        .collect()
}

fn probe_event(secret: &[u8; 32], recipient: &[u8; 32], at: u64) -> Value {
    let gift = pathweft_core::internet::nip59::wrap(
        secret,
        recipient,
        &pathweft_core::internet::records::Body::Data(vec![0x5a; 96]),
        at,
    )
    .unwrap();
    serde_json::from_str(gift.event_json().unwrap()).unwrap()
}

/// The recorded publication detail: an HTTP handshake status, an OK=false prefix, no prefix, and
/// a relay close code.
#[test]
fn publication_failure_details_are_recorded() {
    let lab = Lab::new();
    let dir = std::env::temp_dir().join(format!("pw-detail-{}", Uuid::new_v4()));
    let _guard = ProbeDir(dir.clone());
    let secret = loop {
        let secret = pathweft_core::random_secret();
        if pathweft_core::internet::keys::public_key(&secret).is_ok() {
            break secret;
        }
    };
    let wrap_secret = *secret;
    let signer = CoreAuthSigner::new(secret).unwrap();
    let recipient_secret = loop {
        let secret = pathweft_core::random_secret();
        if pathweft_core::internet::keys::public_key(&secret).is_ok() {
            break secret;
        }
    };
    let recipient = pathweft_core::internet::keys::public_key(&recipient_secret).unwrap();
    let store = Store::new(&dir, [1; 32]);
    let journal = WorkJournal::new(store);
    let verifier = ProbeVerifier::default();
    let dispatcher = ProbeDispatcher;
    let relay = ApprovedRelay::lab(lab.relays[0].port);
    let pool = RelayPool::new(ConnectorMode::Direct, 1, "lab".into());
    let run = |mode: usize| {
        lab.relays[0].refusals.store(mode, Ordering::Relaxed);
        let event = probe_event(&wrap_secret, &recipient, now());
        lab._rt.block_on(async {
            let connection = match DirectConnector
                .connect(&relay, signer.pubkey(), pool.token())
                .await
            {
                Ok(connection) => connection,
                Err(error) => return (Err(error.to_string()), String::new()),
            };
            let mut session = Session::new(connection);
            let input = Ingress {
                verifier: &verifier,
                journal: &journal,
                dispatcher: &dispatcher,
                clock: now,
            };
            let reply = session.publish(event, &signer, &input).await;
            (
                reply.map_err(|error| error.to_string()),
                session.failure_detail(),
            )
        })
    };

    {
        let mut handshake = lab.relays[0].handshake.lock().unwrap();
        handshake.remaining = 1;
        handshake.status = 403;
        handshake.retry_after = None;
    }
    let (reply, _) = run(0);
    assert!(
        reply.unwrap_err().contains("handshake http 403"),
        "handshake status is not recorded"
    );

    let (reply, detail) = run(1);
    assert_eq!(reply.unwrap(), Reply::Transient);
    assert_eq!(detail, "error");

    let (reply, detail) = run(5);
    assert_eq!(reply.unwrap(), Reply::Transient);
    assert_eq!(detail, "rate-limited");

    let (reply, detail) = run(9);
    assert_eq!(reply.unwrap(), Reply::Transient);
    assert_eq!(detail, "no-prefix len=0");

    let (reply, detail) = run(10);
    assert!(reply.is_err(), "a relay close ends the publish");
    assert!(
        detail.contains("close=1008"),
        "close code not recorded: {detail}"
    );
}

/// Removes a probe's scratch folder when it goes out of scope, panic included.
struct ProbeDir(PathBuf);

impl Drop for ProbeDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What one run of the shared probe body measured.
struct ProbeOutcome {
    publishes: Vec<anyhow::Result<Reply>>,
    reads: Vec<usize>,
    dir: PathBuf,
}

/// One publish on a fresh connection, with one honest line: round, stage, result, failure
/// detail, frame kinds, and elapsed time from before the connect. Never says "ok" for an error.
async fn probe_publish(
    relay: &ApprovedRelay,
    pool: &RelayPool,
    signer: &CoreAuthSigner,
    secret: &[u8; 32],
    recipient: &[u8; 32],
    dir: &std::path::Path,
    round: usize,
) -> anyhow::Result<Reply> {
    let event = probe_event(secret, recipient, now());
    let store = Store::new(&dir.join(format!("write{round}")), [1; 32]);
    let journal = WorkJournal::new(store);
    let verifier = ProbeVerifier::default();
    let dispatcher = ProbeDispatcher;
    let input = Ingress {
        verifier: &verifier,
        journal: &journal,
        dispatcher: &dispatcher,
        clock: now,
    };
    let start = Instant::now();
    let connection = match DirectConnector
        .connect(relay, signer.pubkey(), pool.token())
        .await
    {
        Ok(connection) => connection,
        Err(error) => {
            println!(
                "publish {round}: stage connect result {} detail - frames - time_ms {}",
                fixed_error(&error),
                start.elapsed().as_millis()
            );
            return Err(error);
        }
    };
    let mut session = Session::new(connection);
    let reply = session.publish(event, signer, &input).await;
    let detail = session.failure_detail();
    let frames = session.frame_log();
    let result = match &reply {
        Ok(Reply::Accepted) => "Accepted".to_string(),
        Ok(Reply::Transient) => "Transient".to_string(),
        Ok(Reply::Permanent) => "Permanent".to_string(),
        Ok(other) => format!("{other:?}"),
        Err(error) => fixed_error(error),
    };
    println!(
        "publish {round}: stage publish result {result} detail {} frames {} time_ms {}",
        if detail.is_empty() { "-" } else { &detail },
        if frames.is_empty() { "-" } else { &frames },
        start.elapsed().as_millis()
    );
    reply
}

/// The probe body shared by the live check and the lab test: 4 publishes, then 3 read
/// connections that each count stored events by `#p` and stay held while 2 more events are
/// published. At most 6 events and 4 connections at once. The scratch folder is removed on
/// every path and its path is returned so a test can assert it is gone.
fn probe_relay(relay: &ApprovedRelay, wait: Duration) -> ProbeOutcome {
    let pool = RelayPool::new(ConnectorMode::Direct, 1, "probe".into());
    let secret = loop {
        let secret = pathweft_core::random_secret();
        if pathweft_core::internet::keys::public_key(&secret).is_ok() {
            break secret;
        }
    };
    let wrap_secret = *secret;
    let signer = CoreAuthSigner::new(secret).unwrap();
    let recipient_secret = loop {
        let secret = pathweft_core::random_secret();
        if pathweft_core::internet::keys::public_key(&secret).is_ok() {
            break secret;
        }
    };
    let recipient = pathweft_core::internet::keys::public_key(&recipient_secret).unwrap();
    let dir = std::env::temp_dir().join(format!("pw-probe-{}", Uuid::new_v4()));
    let guard = ProbeDir(dir.clone());
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (publishes, reads) = runtime.block_on(async {
        let mut publishes = vec![];
        for round in 1..=4 {
            publishes.push(
                probe_publish(relay, &pool, &signer, &wrap_secret, &recipient, &dir, round).await,
            );
            if round < 4 {
                tokio::time::sleep(wait).await;
            }
        }
        tokio::time::sleep(wait).await;

        // Three read connections: fetch our own events by #p and hold them open.
        let mut readers = vec![];
        let mut reads = vec![];
        for r in 0..3 {
            let store = Store::new(&dir.join(format!("read{r}")), [2 + r as u8; 32]);
            let journal = WorkJournal::new(store.clone());
            let verifier = ProbeVerifier::default();
            let seen = verifier.seen.clone();
            let dispatcher = ProbeDispatcher;
            let input = Ingress {
                verifier: &verifier,
                journal: &journal,
                dispatcher: &dispatcher,
                clock: now,
            };
            let connection = match DirectConnector
                .connect(relay, signer.pubkey(), pool.token())
                .await
            {
                Ok(connection) => connection,
                Err(error) => {
                    println!("read {r}: connect failed: {}", fixed_error(&error));
                    reads.push(0);
                    continue;
                }
            };
            let mut session = Session::new(connection);
            let partition = Partition {
                relay: relay.approved_url().to_string(),
                keys: vec![recipient],
                mode: ConnectorMode::Direct,
                generation: pool.token().number(),
                key_mode: "probe".into(),
            };
            let mut scan =
                match Scan::begin(&store, partition, pool.token(), now(), true, true, 8192).await {
                    Ok(scan) => scan,
                    Err(error) => {
                        println!("read {r}: scan failed: {}", fixed_error(&error));
                        reads.push(0);
                        continue;
                    }
                };
            let limits = Limits {
                slots: 2,
                bytes: 8192,
                page: 256,
                suspect_cap: None,
            };
            if let Err(error) = session
                .catch_up(&mut scan, &store, limits, &signer, &input)
                .await
            {
                println!("read {r}: catch-up failed: {}", fixed_error(&error));
                reads.push(0);
                continue;
            }
            let stored = seen.load(Ordering::Relaxed);
            println!("read {r}: {stored} of 4 stored");
            reads.push(stored);
            readers.push(session);
        }
        println!("holding {} read connections", readers.len());
        for round in 5..=6 {
            publishes.push(
                probe_publish(relay, &pool, &signer, &wrap_secret, &recipient, &dir, round).await,
            );
            if round < 6 {
                tokio::time::sleep(wait).await;
            }
        }
        drop(readers);
        (publishes, reads)
    });
    drop(guard);
    ProbeOutcome {
        publishes,
        reads,
        dir,
    }
}

/// One owner-approved relay, synthetic wraps only: 6 publishes in all (4 on separate
/// connections 5 s apart, then 2 more while read connections are held), and 3 read connections
/// that each count their own stored events by `#p`. At most 6 events and 4 connections at once.
/// `PW_LIVE_RELAYS=1 PW_PROBE_RELAY=nos.lol cargo test -p pathweft-android --lib live_probe_one_relay -- --ignored --nocapture`
#[test]
#[ignore]
fn live_probe_one_relay() {
    assert!(internet::live_relays(), "set PW_LIVE_RELAYS=1");
    let host = std::env::var("PW_PROBE_RELAY").expect("set PW_PROBE_RELAY=<host>");
    let host = host.trim();
    assert!(
        internet_settings::DEFAULT_RELAYS
            .iter()
            .any(|url| host_of(url) == host),
        "PW_PROBE_RELAY must be one of the default relay hosts"
    );
    assert!(!host.contains("damus"), "never relay.damus.io");
    let url = format!("wss://{host}/");
    let relay = ApprovedRelay::new(&url, std::slice::from_ref(&url), "probe".into(), None).unwrap();
    let outcome = probe_relay(&relay, Duration::from_secs(5));
    println!(
        "probe finished: {} publishes, {} read connections",
        outcome.publishes.len(),
        outcome.reads.len()
    );
}

/// The same probe body against a local lab relay with a short wait: every publish is accepted
/// and each reader gets the 4 events stored before it connected. The lab relay cannot send an
/// AUTH challenge, so that path is not exercised here.
#[test]
fn probe_relay_against_the_lab() {
    let lab = Lab::new();
    let port = lab.relays[0].port;
    let url = format!("ws://127.0.0.1:{port}/");
    let relay = ApprovedRelay::lab_on(&url, port, "probe".into());
    let outcome = probe_relay(&relay, Duration::from_millis(50));
    assert_eq!(outcome.publishes.len(), 6);
    for (round, reply) in outcome.publishes.iter().enumerate() {
        assert_eq!(
            reply.as_ref().expect("a publish failed"),
            &Reply::Accepted,
            "publish {}",
            round + 1
        );
    }
    assert_eq!(
        outcome.reads,
        vec![4, 4, 4],
        "each reader saw 4 stored events"
    );
    assert!(!outcome.dir.exists(), "temp folder left behind");
}

/// delivery check (D-94): a probe between two paired phones travels over the internet (there
/// is no local route between them), is recorded `over: "internet"` by the sender and as an
/// arrival by the receiver, and never appears as a chat message or an app event.
#[test]
fn delivery_check_probe_travels_over_the_internet() {
    fn today_ms(secs: u64) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        (now - now % 86_400 + secs) * 1000
    }
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    for phone in [&mut a, &mut b] {
        phone
            .b
            .host
            .as_ref()
            .unwrap()
            .node
            .check_set_owner_key_for_test([9; 32]);
        phone
            .b
            .host
            .as_ref()
            .unwrap()
            .node
            .check_set_now_for_test(today_ms(43_000));
        let on = phone.call(
            "check_set",
            json!({"on": true, "utc_offset": 0, "phone_model": "lab phone",
                   "android_version": "17", "app_version": "0.3.15", "delete_results": false}),
        );
        assert_eq!(on["on"], true);
    }
    let (a_id, b_id) = (
        a.own["id"].as_str().unwrap().to_owned(),
        b.own["id"].as_str().unwrap().to_owned(),
    );
    // The pair forms over the internet: `on` exchanges and the answer.
    wait(|| {
        a.call("check_next_upload", json!({}));
        b.call("check_next_upload", json!({}));
        let status = a.call("check_status", json!({}));
        status["taking_part"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r == &json!(b_id)))
    });
    // Let today's probe be queued, delivered over the mock relays, and finalised before
    // advancing the fake clock to tomorrow (otherwise the fake clock passes expires_at_ms
    // while the probe is still in flight over the internet).
    wait(|| {
        a.call("check_next_upload", json!({}));
        b.call("check_next_upload", json!({}));
        a.b.host
            .as_ref()
            .unwrap()
            .node
            .check_has_delivered_probe_for_test()
    });
    // One more pass at today's time so A's finalised sent row records the receipt and `over`.
    a.call("check_next_upload", json!({}));
    b.call("check_next_upload", json!({}));
    // Tomorrow's report on A records the delivered probe over the internet; B's records the
    // arrival. Neither phone ever showed a chat event for it.
    for phone in [&mut a, &mut b] {
        phone
            .b
            .host
            .as_ref()
            .unwrap()
            .node
            .check_set_now_for_test(today_ms(43_000) + 86_400_000);
    }
    wait(|| {
        let next = a.call("check_next_upload", json!({}));
        next["action"] == "put"
            && next["bytes_base64"]
                .as_str()
                .is_some_and(|s| s.len() < 90_000)
    });
    let report_a = a.call("check_status", json!({}))["last_report"].clone();
    let sent = report_a["sent"].as_array().unwrap();
    assert!(
        sent.iter()
            .any(|r| r["to"] == report_a["tester"] || r["result"] == "delivered"),
        "{report_a}"
    );
    assert!(
        sent.iter()
            .any(|r| r["result"] == "delivered" && r["over"] == "internet"),
        "no probe recorded over the internet: {report_a}"
    );
    wait(|| {
        let next = b.call("check_next_upload", json!({}));
        next["action"] == "put"
    });
    let report_b = b.call("check_status", json!({}))["last_report"].clone();
    let got = report_b["got"].as_array().unwrap();
    assert!(
        got.iter().any(|r| r["from"] == report_a["tester"]),
        "B recorded no arrival: {report_b}"
    );
    assert_eq!(a.rows(&b), json!([]), "a check row reached A's chat");
    assert_eq!(b.rows(&a), json!([]), "a check row reached B's chat");
    for phone in [&mut a, &mut b] {
        let inbox = phone.call("request", json!({"command": "inbox"}));
        assert_eq!(
            inbox["entries"],
            json!([]),
            "a check row stayed in the inbox"
        );
    }
    let _ = a_id;
}

// --- iroh trial (D-97), step 3: T1 and T2 -------------------------------------
//
// The literal direct example of step3-spec section 4.1, copied into T2
// (Rust) and T13 (Kotlin): a rename on either side fails a test.
const DIRECT_EXAMPLE: &str = r#"{"available":true,"handle":"432","validated":true,"captive":false,"suspended":false,"blocked":false,"cellular":true,"metered":true,"roaming":false,"direct":{"wifi":false,"vpn":false,"v4":true,"v6":true,"operator":"airtel","network":7}}"#;

fn direct_report(mutate: impl Fn(&mut serde_json::Value)) -> internet::NetworkFacts {
    let mut value: serde_json::Value = serde_json::from_str(DIRECT_EXAMPLE).unwrap();
    mutate(&mut value);
    serde_json::from_value(value).unwrap()
}

fn direct_policy_dir(enabled: bool) -> PathBuf {
    let root = std::env::temp_dir().join(format!("pw-direct-{}", Uuid::new_v4()));
    let mut policy = Policy::load(&root.join("internet")).unwrap();
    policy.enabled = enabled;
    policy.save(&root.join("internet")).unwrap();
    root
}

#[test]
fn direct_facts_map_every_field() {
    use pathweft_node::{DirectNetKind, DirectOperator};
    let dir = direct_policy_dir(true);
    let facts = |report: &internet::NetworkFacts| {
        internet::direct_facts(Some(report), &dir).expect("facts")
    };
    let base = direct_report(|_| {});
    let got = facts(&base);
    assert_eq!(got.kind, DirectNetKind::Mobile);
    assert_eq!(got.operator, Some(DirectOperator::Airtel));
    assert!(got.validated && got.internet_chat);
    assert!(got.metered && !got.roaming && !got.vpn && !got.captive);
    assert!(got.v4 && got.v6);
    assert_eq!(got.network, 7);
    // validated = available && validated && !blocked && !suspended: one row
    // per factor.
    for key in ["available", "validated"] {
        let report = direct_report(|v| {
            v[key] = serde_json::json!(false);
        });
        assert!(!facts(&report).validated, "{key} off must unvalidate");
    }
    for key in ["blocked", "suspended"] {
        let report = direct_report(|v| {
            v[key] = serde_json::json!(true);
        });
        assert!(!facts(&report).validated, "{key} on must unvalidate");
    }
    let captive = direct_report(|v| v["captive"] = serde_json::json!(true));
    assert!(facts(&captive).captive);
    let roaming = direct_report(|v| v["roaming"] = serde_json::json!(true));
    assert!(facts(&roaming).roaming);
    let unmetered = direct_report(|v| v["metered"] = serde_json::json!(false));
    assert!(!facts(&unmetered).metered);
    let vpn = direct_report(|v| v["direct"]["vpn"] = serde_json::json!(true));
    assert!(facts(&vpn).vpn);
    let v4off = direct_report(|v| v["direct"]["v4"] = serde_json::json!(false));
    assert!(!facts(&v4off).v4 && facts(&v4off).v6);
    // Kind: cellular wins, then Wi-Fi, then other. The operator word is
    // kept only on mobile data (C1: mapped in Kotlin, word only here).
    let wifi = direct_report(|v| {
        v["cellular"] = serde_json::json!(false);
        v["direct"]["wifi"] = serde_json::json!(true);
    });
    let got = facts(&wifi);
    assert_eq!(got.kind, DirectNetKind::Wifi);
    assert_eq!(got.operator, None);
    let other = direct_report(|v| {
        v["cellular"] = serde_json::json!(false);
        v["direct"]["wifi"] = serde_json::json!(false);
    });
    assert_eq!(facts(&other).kind, DirectNetKind::Other);
    let no_operator = direct_report(|v| {
        v["direct"].as_object_mut().unwrap().remove("operator");
    });
    assert_eq!(facts(&no_operator).operator, Some(DirectOperator::Other));
    let bumped = direct_report(|v| v["direct"]["network"] = serde_json::json!(9));
    assert_eq!(facts(&bumped).network, 9);
    // Internet chat comes from the saved policy.
    let off = direct_policy_dir(false);
    assert!(
        !internet::direct_facts(Some(&base), &off)
            .unwrap()
            .internet_chat
    );
    let _ = fs::remove_dir_all(&off);
    // No `direct` object, or no network at all: no facts (so the direct test stays off
    // on older phones), but the top-level Wi-Fi report still feeds loading ahead.
    let plain = direct_report(|v| {
        v.as_object_mut().unwrap().remove("direct");
        v["wifi"] = serde_json::json!(true);
        v["metered"] = serde_json::json!(false);
        v["cellular"] = serde_json::json!(false);
    });
    assert!(internet::direct_facts(Some(&plain), &dir).is_none());
    assert!(plain.unmetered_wifi());
    let old_metered = direct_report(|v| {
        v.as_object_mut().unwrap().remove("direct");
        v["wifi"] = serde_json::json!(true);
        v["metered"] = serde_json::json!(true);
        v["cellular"] = serde_json::json!(false);
    });
    assert!(!old_metered.unmetered_wifi());
    let old_mobile = direct_report(|v| {
        v.as_object_mut().unwrap().remove("direct");
        v["wifi"] = serde_json::json!(false);
        v["metered"] = serde_json::json!(false);
    });
    assert!(!old_mobile.unmetered_wifi());
    assert!(!base.unmetered_wifi(), "mobile data is not unmetered Wi-Fi");
    let wifi_unmetered = direct_report(|v| {
        v["cellular"] = serde_json::json!(false);
        v["metered"] = serde_json::json!(false);
        v["direct"]["wifi"] = serde_json::json!(true);
    });
    assert!(wifi_unmetered.unmetered_wifi());
    assert!(internet::direct_facts(None, &dir).is_none());
    // An unreadable policy counts as the default, which allows nothing:
    // a directory where the settings file belongs cannot be read.
    let broken = direct_policy_dir(true);
    let settings = broken.join("internet/settings.json");
    let _ = fs::remove_file(&settings);
    let _ = fs::remove_dir_all(&settings);
    fs::create_dir_all(&settings).unwrap();
    let got = internet::direct_facts(Some(&base), &broken).unwrap();
    assert!(!got.internet_chat);
    let _ = fs::remove_dir_all(&broken);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn direct_reports_are_strict() {
    let parse = |text: &str| serde_json::from_str::<internet::NetworkFacts>(text);
    // The section 4.1 example parses.
    assert!(parse(DIRECT_EXAMPLE).is_ok());
    // A report without `direct` is accepted (older phones, no network).
    let mut value: serde_json::Value = serde_json::from_str(DIRECT_EXAMPLE).unwrap();
    value.as_object_mut().unwrap().remove("direct");
    assert!(serde_json::from_value::<internet::NetworkFacts>(value).is_ok());
    let bad = |mutate: &dyn Fn(&mut serde_json::Value)| -> String {
        let mut value: serde_json::Value = serde_json::from_str(DIRECT_EXAMPLE).unwrap();
        mutate(&mut value);
        serde_json::from_value::<internet::NetworkFacts>(value)
            .err()
            .expect("the report must be refused")
            .to_string()
    };
    // An unknown operator word refuses the report, and the error text
    // does not repeat the value.
    let err = bad(&|v| v["direct"]["operator"] = serde_json::json!("Airtel IN"));
    assert!(
        !err.contains("Airtel IN"),
        "error repeated the value: {err}"
    );
    let err = bad(&|v| v["direct"]["operator"] = serde_json::json!("AIRTEL"));
    assert!(!err.contains("AIRTEL"), "error repeated the value: {err}");
    // An extra field anywhere in the direct object refuses it.
    let err = bad(&|v| v["direct"]["bogus"] = serde_json::json!(1));
    assert!(err.contains("bogus") || err.contains("unknown"), "{err}");
    // A missing field refuses it.
    let err = bad(&|v| {
        v["direct"].as_object_mut().unwrap().remove("vpn");
    });
    assert!(err.contains("vpn"), "{err}");
}

/// delivery check (D-101): `check_test_now` sends a real probe over the lab internet relay,
/// reports `internet_set_up: true` and `stage: "arrived"` with `over: "internet"` in
/// `check_status`, marks the report row `"by": "button"`, and never leaks into chat or inbox
/// or exposes the upload key.
/// The way of a test is known as soon as the first relay took it, not when all have answered:
/// a receipt can come in between.
#[test]
fn delivery_check_test_is_at_a_relay_once_the_first_one_took_it() {
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    let today = (now() - now() % 86_400 + 1_000) * 1000;
    for phone in [&mut a, &mut b] {
        let node = &phone.b.host.as_ref().unwrap().node;
        node.check_set_owner_key_for_test([9; 32]);
        node.check_set_now_for_test(today);
        phone.call(
            "check_set",
            json!({"on": true, "utc_offset": 0, "phone_model": "lab phone",
                   "android_version": "17", "app_version": "0.3.18", "delete_results": false}),
        );
    }
    let state = |phone: &mut Phone| {
        phone.call("check_next_upload", json!({}));
        phone.call("check_status", json!({}))["people"][0].clone()
    };
    wait(|| state(&mut a)["state"] == "taking_part" && state(&mut b)["state"] == "taking_part");
    // Nobody confirms, and the relay that is asked last does not answer. A phone asks them in the
    // order of their names, and `Phone::online` names them relay-0 and relay-1 by their place in
    // the lab (the lab's own local ports are random and say nothing about the order).
    b.call("stop", json!({}));
    let relays = &lab.relays;
    let taken = || relays[0].events.lock().unwrap().len();
    // What is left of the pairing goes before the test and would wait for the silent relay too,
    // or use up the answering relay's allowance for the moment. The check passes are run here, so
    // that no note is queued only later, and the quiet outlasts the allowance's four-second step.
    let mut quiet = (taken(), Instant::now());
    wait(|| {
        state(&mut a);
        if taken() != quiet.0 {
            quiet = (taken(), Instant::now());
        }
        quiet.1.elapsed() > Duration::from_secs(8)
    });
    relays[1].silent.store(1_000, Ordering::Relaxed);
    let before = taken();
    let reply = a.call("check_test_now", json!({}));
    assert_eq!(reply["sent"].as_array().unwrap().len(), 1, "{reply}");
    wait(|| taken() > before);
    let since = Instant::now();
    wait(|| state(&mut a)["test"]["stage"] == "at_relay");
    // The silent relay is given up after 5 seconds at the earliest.
    assert!(
        since.elapsed() < Duration::from_secs(4),
        "{:?}",
        since.elapsed()
    );
}

/// delivery check (D-101): `check_test_now` sends a real probe over the lab internet relay,
/// reports `internet_set_up: true` and `stage: "arrived"` with `over: "internet"` in
/// `check_status`, marks the report row `"by": "button"`, and never leaks into chat or inbox
/// or exposes the upload key.
#[test]
fn delivery_check_test_now_travels_over_the_internet() {
    fn today_ms(secs: u64) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        (now - now % 86_400 + secs) * 1000
    }
    let lab = Lab::new();
    let (mut a, mut b) = pair(&lab);
    for phone in [&mut a, &mut b] {
        phone
            .b
            .host
            .as_ref()
            .unwrap()
            .node
            .check_set_owner_key_for_test([9; 32]);
        phone
            .b
            .host
            .as_ref()
            .unwrap()
            .node
            .check_set_now_for_test(today_ms(1_000));
        let on = phone.call(
            "check_set",
            json!({"on": true, "utc_offset": 0, "phone_model": "lab phone",
                   "android_version": "17", "app_version": "0.3.18", "delete_results": false}),
        );
        assert_eq!(on["on"], true);
    }
    let b_id = b.own["id"].as_str().unwrap().to_owned();
    // Wait for pairing over the lab relay. Setting time at 1_000 s (before 02:30 window) keeps
    // daily probes from firing so only the button probe runs.
    wait(|| {
        a.call("check_next_upload", json!({}));
        b.call("check_next_upload", json!({}));
        let status = a.call("check_status", json!({}));
        status["people"].as_array().is_some_and(|people| {
            people.iter().any(|p| {
                p["id"] == json!(b_id)
                    && p["state"] == "taking_part"
                    && p["internet_set_up"] == true
            })
        })
    });
    let reply = a.call("check_test_now", json!({}));
    assert_eq!(reply["sent"], json!([b_id]), "{reply}");
    assert_eq!(reply["later"], json!([]));
    assert_eq!(reply["still_waiting"], json!([]));
    assert_eq!(reply["not_sent"], json!([]));
    assert!(reply["next_press_ms"].as_u64().is_some(), "{reply}");
    assert!(
        !reply.to_string().contains("upload_key"),
        "upload_key leaked in check_test_now: {reply}"
    );
    // Wait until A sees the button probe arrive over the internet (checking live status too).
    wait(|| {
        a.call("check_next_upload", json!({}));
        b.call("check_next_upload", json!({}));
        let status = a.call("check_status", json!({}));
        status["people"].as_array().is_some_and(|people| {
            people.iter().any(|p| {
                p["id"] == json!(b_id)
                    && p["test"]["stage"] == "arrived"
                    && p["test"]["over"] == "internet"
                    && p["test"]["took_ms"].as_u64().is_some()
            })
        })
    });
    // Advance to tomorrow so A writes its report and confirm `"by": "button"` is present.
    for phone in [&mut a, &mut b] {
        phone
            .b
            .host
            .as_ref()
            .unwrap()
            .node
            .check_set_now_for_test(today_ms(1_000) + 86_400_000);
    }
    wait(|| {
        let next = a.call("check_next_upload", json!({}));
        next["action"] == "put"
    });
    let status_after = a.call("check_status", json!({}));
    let report_a = &status_after["last_report"];
    let sent = report_a["sent"].as_array().unwrap();
    assert!(
        sent.iter()
            .any(|r| r["by"] == "button" && r["result"] == "delivered" && r["over"] == "internet"),
        "missing button internet row in report: {report_a}"
    );
    assert!(
        !status_after.to_string().contains("upload_key"),
        "upload_key leaked in check_status"
    );
    assert_eq!(a.rows(&b), json!([]), "a button probe reached A's chat");
    assert_eq!(b.rows(&a), json!([]), "a button probe reached B's chat");
}

fn write_029_private(path: &std::path::Path, bytes: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
fn mkdir_029_private(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
/// The one enrolled authorization file and its parsed JSON.
fn authorization_file(internet: &std::path::Path) -> (PathBuf, Value) {
    let owner = fs::read_dir(internet.join("auth"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let path = owner.join("authorization");
    let value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    (path, value)
}
const OLD_029_INTERNET_SETTINGS: &[u8] = br#"{"version":1,"revision":4,"enabled":true,"enrolled":true,"mobile_data":true,"custom_only":true,"relays":[{"url":"wss://custom.example.org/","source":"custom","check":{"verdict":"open","at":111}}]}"#;

/// E-132 review: a complete 0.3.29 folder (feeds keep version 1/2, internet settings version 1,
/// old node stores, no marker) starts cleanly: chats and contacts go, identity, feed key,
/// follows, internet settings and custom relay stay. Internet links and their journal go too;
/// chat stays enabled and enrolled again with a new seed.
#[test]
fn a_complete_0_3_29_folder_starts_with_chats_gone_and_feeds_and_internet_kept() {
    use pathweft_node::feeds::{FeedPublisher, Following};
    let lab = Lab::new();
    let (mut phone, peer) = pair(&lab);
    let peer_key = peer.own["public_key"].as_str().unwrap().to_owned();
    phone.call("stop", json!({}));
    phone.b.network = None;
    let dir = phone.dir.clone();
    let own_id = identity(&dir).unwrap().id();
    fs::remove_file(dir.join("control.sock.format")).unwrap();
    let write_private = write_029_private;
    let mkdir_private = mkdir_029_private;

    let owner = own_id;
    let mut old_files = Vec::new();
    for (name, bytes) in [
        (
            "control.sock.outbox.json",
            format!(r#"{{"version":15,"owner":"{owner}","entries":[]}}"#),
        ),
        (
            "control.sock.inbox.json",
            format!(r#"{{"version":7,"owner":"{owner}","messages":[],"forgotten":[]}}"#),
        ),
        (
            "control.sock.discovery.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.apps.json",
            format!(r#"{{"version":1,"owner":"{owner}","grants":[]}}"#),
        ),
        (
            "control.sock.mailbox.json",
            format!(r#"{{"version":2,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.mailbox-client.json",
            format!(r#"{{"version":2,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.blocks.json",
            format!(r#"{{"version":1,"owner":"{owner}","blocked":[]}}"#),
        ),
        (
            "control.sock.blocks-local.json",
            format!(r#"{{"owner":"{owner}","local_only":[]}}"#),
        ),
        (
            "control.sock.mailbox-drops.json",
            format!(r#"{{"version":3,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.mailbox-advertisements.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.group-routes.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.reached.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.groupstate.json",
            format!(r#"{{"version":2,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.nearby.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.item-keys.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.group-receipts",
            format!(r#"{{"version":2,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.chat-deletion.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.pair-invites.json",
            format!(r#"{{"version":1,"owner":"{owner}","entries":[]}}"#),
        ),
        (
            "control.sock.pair-pending.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.pair-finishing.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.pair-declines.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
        (
            "control.sock.pair-forgotten.json",
            format!(r#"{{"version":1,"owner":"{owner}"}}"#),
        ),
    ] {
        write_private(&dir.join(name), bytes.as_bytes());
        old_files.push((name, bytes));
    }
    let old_contact = pathweft_core::Identity::generate().unwrap().id();
    let sessions = dir.join("control.sock.sessions");
    mkdir_private(&sessions);
    write_private(
        &sessions.join(format!("{old_contact}.json")),
        format!(r#"{{"version":6,"owner":"{owner}"}}"#).as_bytes(),
    );
    let old_group = pathweft_core::Identity::generate().unwrap().id();
    for name in [
        "groups",
        "group-messages",
        "group-outbox",
        "chat-extras",
        "outbox-history",
        "inbox-history",
        "items",
    ] {
        mkdir_private(&dir.join(format!("control.sock.{name}")));
    }
    let check = dir.join("control.sock.check");
    mkdir_private(&check);
    write_private(
        &check.join("state.json"),
        format!(r#"{{"version":1,"owner":"{owner}"}}"#).as_bytes(),
    );
    write_private(
        &dir.join("control.sock.groups")
            .join(format!("{old_group}.json")),
        format!(r#"{{"version":1,"owner":"{owner}"}}"#).as_bytes(),
    );
    write_private(
        &dir.join(format!("control.sock.group-invite-{old_group}.json")),
        br#"{"version":2,"group":"old"}"#,
    );
    write_private(
        &dir.join(format!(
            "control.sock.group-offer-{old_group}-{}.json",
            Uuid::new_v4()
        )),
        br#"{"version":2,"group":"old"}"#,
    );

    // Feeds as Android leaves them in 0.3.29: feed key/counter version 1, following version 2.
    let feeds_dir = dir.join("feeds");
    mkdir_private(&feeds_dir);
    let signing = pathweft_core::SigningKey::generate().unwrap();
    let feed = pathweft_core::FeedPublicKey::from_bytes(signing.public_bytes());
    let seed: String = signing
        .seed_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    write_private(
        &feeds_dir.join("feed.key"),
        format!(r#"{{"version":1,"seed":"{seed}"}}"#).as_bytes(),
    );
    write_private(
        &feeds_dir.join("feed.counter"),
        format!(r#"{{"version":1,"feed":"{feed}","next":1,"name":"news"}}"#).as_bytes(),
    );
    write_private(
        &feeds_dir.join("following.json"),
        format!(
            r#"{{"version":2,"feeds":[{{"key":"{feed}","name":"news","floor":0,"conflicts":[],"items":[]}}]}}"#
        )
        .as_bytes(),
    );

    // Internet: the lab pairing left an enrolled store with one active link and journal state.
    // Settings are exactly as 0.3.29 wrote them: version 1 with a custom relay and custom-only.
    let internet_dir = dir.join("internet");
    let (old_auth_path, old_auth) = authorization_file(&internet_dir);
    let old_seed = old_auth["master"].clone();
    assert!(
        old_auth["contacts"]
            .as_object()
            .is_some_and(|contacts| !contacts.is_empty()),
        "pairing left the active link in the old store"
    );
    let journal_entry = internet_dir
        .join("journal")
        .join(own_id.to_string())
        .join("old-entry");
    mkdir_private(journal_entry.parent().unwrap());
    write_private(&journal_entry, b"old journal entry");
    write_private(
        &internet_dir.join("setup-stopped.json"),
        &serde_json::to_vec(&vec![peer_key.clone()]).unwrap(),
    );
    write_private(
        &internet_dir.join("settings.json"),
        OLD_029_INTERNET_SETTINGS,
    );

    phone.start();

    // Chats and contacts are gone with every old node store (some empty stores are rewritten
    // with the present format, so each old file is either gone or no longer the old bytes).
    for (name, old_bytes) in &old_files {
        let path = dir.join(name);
        if path.exists() {
            assert_ne!(
                &fs::read(&path).unwrap(),
                old_bytes.as_bytes(),
                "{name} still holds the old store"
            );
        }
    }
    for gone in [
        "control.sock.outbox.json",
        "control.sock.inbox.json",
        "control.sock.blocks.json",
        "control.sock.groupstate.json",
        "control.sock.pair-invites.json",
        "control.sock.pair-forgotten.json",
        &format!("control.sock.sessions/{old_contact}.json"),
        &format!("control.sock.groups/{old_group}.json"),
        &format!("control.sock.group-invite-{old_group}.json"),
        "control.sock.check/state.json",
    ] {
        assert!(!dir.join(gone).exists(), "{gone} is gone");
    }
    assert!(
        !fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".group-")),
        "invite and offer stages are gone"
    );
    // Identity stays.
    assert_eq!(identity(&dir).unwrap().id(), own_id);
    assert_eq!(phone.own["id"], json!(own_id.to_string()));
    // Feed key and follows stay and the node opened them.
    assert!(FeedPublisher::open(&feeds_dir).is_ok());
    let following = Following::open(&feeds_dir, 0).unwrap();
    assert!(
        following
            .followed()
            .iter()
            .any(|(key, name)| *key == feed && name.as_deref() == Some("news"))
    );
    assert_eq!(
        phone.call("request", json!({"command":"feed_list"}))[0]["key"],
        json!(feed.to_string())
    );
    // Internet settings, custom relay and custom-only stay; old links and journal are gone.
    let policy = Policy::load(&internet_dir).unwrap();
    assert!(policy.enabled && policy.enrolled && policy.custom_only);
    assert_eq!(policy.revision, 4);
    assert!(policy.contains("wss://custom.example.org/"));
    assert!(!internet_dir.join("settings.json.bad").exists());
    assert_eq!(phone.status()["enabled"], true);
    assert!(
        !internet_dir.join("setup-stopped.json").exists(),
        "the stopped-setup list names a person and goes"
    );
    assert!(!journal_entry.exists(), "the old journal entry is gone");
    // Enrolled again silently with a new seed and no old contact.
    let (new_auth_path, new_auth) = authorization_file(&internet_dir);
    assert_eq!(new_auth_path, old_auth_path);
    assert_ne!(new_auth["master"], old_seed, "a new enrollment seed");
    assert!(
        new_auth["contacts"]
            .as_object()
            .is_some_and(|contacts| contacts.is_empty()),
        "no old internet contact remains"
    );
    let host = phone.b.host.as_ref().unwrap();
    let store = &host.internet.as_ref().unwrap().store;
    let snap = host.runtime.block_on(store.snapshot(now())).unwrap();
    assert!(snap.bindings.is_empty(), "no old link stays active");
    wait(|| phone.status()["state"] == "waiting_network");
    wait(|| phone.status()["contacts"] == json!([]));
}

/// Same 0.3.29 folder with an enrolled internet store and active link, but the previous run
/// stopped after the deletion and before internet could enroll again (marker already written).
#[test]
fn a_stop_between_internet_deletion_and_enrollment_enrolls_on_next_start() {
    let lab = Lab::new();
    let (mut phone, peer) = pair(&lab);
    let peer_key = peer.own["public_key"].as_str().unwrap().to_owned();
    phone.call("stop", json!({}));
    phone.b.network = None;
    let dir = phone.dir.clone();
    let own_id = identity(&dir).unwrap().id();
    let internet_dir = dir.join("internet");
    let (_, old_auth) = authorization_file(&internet_dir);
    let old_seed = old_auth["master"].clone();
    let journal_entry = internet_dir
        .join("journal")
        .join(own_id.to_string())
        .join("old-entry");
    mkdir_029_private(journal_entry.parent().unwrap());
    write_029_private(&journal_entry, b"old journal entry");
    write_029_private(
        &internet_dir.join("setup-stopped.json"),
        &serde_json::to_vec(&vec![peer_key]).unwrap(),
    );
    write_029_private(
        &internet_dir.join("settings.json"),
        OLD_029_INTERNET_SETTINGS,
    );
    // The first start after the update deleted the stores, wrote the marker and stopped before
    // InternetHost::start could enroll.
    fs::remove_file(dir.join("control.sock.format")).unwrap();
    storage::start_fresh_node_stores(&dir.join("control.sock"), own_id).unwrap();
    assert!(
        !internet_dir.join("auth").exists(),
        "the deletion removed the internet authorization folder"
    );
    assert!(!journal_entry.exists());
    assert!(!internet_dir.join("setup-stopped.json").exists());

    phone.start();

    let policy = Policy::load(&internet_dir).unwrap();
    assert!(policy.enabled && policy.enrolled && policy.custom_only);
    assert_eq!(policy.revision, 4);
    assert!(policy.contains("wss://custom.example.org/"));
    assert_eq!(phone.status()["enabled"], true);
    let (_, new_auth) = authorization_file(&internet_dir);
    assert_ne!(
        new_auth["master"], old_seed,
        "enrolled again on the next start"
    );
    assert!(
        new_auth["contacts"]
            .as_object()
            .is_some_and(|contacts| contacts.is_empty())
    );
    let host = phone.b.host.as_ref().unwrap();
    let store = &host.internet.as_ref().unwrap().store;
    let snap = host.runtime.block_on(store.snapshot(now())).unwrap();
    assert!(snap.bindings.is_empty());
    wait(|| phone.status()["state"] == "waiting_network");
}

#[test]
fn switched_off_enrolled_start_reenrolls_and_switching_on_has_no_link() {
    let mut a = Phone::new();
    fs::create_dir_all(a.dir.join("internet")).unwrap();
    fs::write(
        a.dir.join("internet/settings.json"),
        br#"{"version":1,"revision":3,"enabled":false,"enrolled":true,"mobile_data":true,"custom_only":true,"relays":[{"url":"wss://custom.example.org/","source":"custom","check":{"verdict":"open","at":111}}]}"#,
    )
    .unwrap();
    a.start();
    assert_eq!(a.status()["enabled"], false);
    assert!(a.dir.join("internet/auth").exists(), "enrolled on start");
    a.enable(true);
    assert_eq!(a.status()["enabled"], true);
    let policy = Policy::load(&a.dir.join("internet")).unwrap();
    assert!(policy.enabled && policy.enrolled && policy.custom_only);
    assert!(policy.contains("wss://custom.example.org/"));
    wait(|| a.status()["state"] == "waiting_network");
    let host = a.b.host.as_ref().unwrap();
    let store = &host.internet.as_ref().unwrap().store;
    let snap = host.runtime.block_on(store.snapshot(now())).unwrap();
    assert!(snap.bindings.is_empty(), "no link to anyone");
    assert_eq!(a.status()["contacts"], json!([]));
}

/// An internet auth folder that exists but is damaged keeps today's behaviour: needs_enrollment,
/// with no silent re-enrollment and the damaged file untouched.
#[test]
fn a_damaged_internet_auth_folder_still_needs_enrollment() {
    let mut phone = Phone::new();
    let dir = phone.dir.clone();
    let own_id = identity(&dir).unwrap().id();
    let internet_dir = dir.join("internet");
    mkdir_029_private(&internet_dir);
    write_029_private(
        &internet_dir.join("settings.json"),
        OLD_029_INTERNET_SETTINGS,
    );
    let auth_dir = internet_dir.join("auth").join(own_id.to_string());
    mkdir_029_private(&auth_dir);
    let damaged = auth_dir.join("authorization");
    write_029_private(&damaged, b"damaged authorization");

    phone.start();

    assert_eq!(phone.status()["enabled"], true);
    wait(|| phone.status()["state"] == "needs_enrollment");
    assert_eq!(fs::read(&damaged).unwrap(), b"damaged authorization");
    assert_eq!(
        fs::read_dir(internet_dir.join("auth")).unwrap().count(),
        1,
        "no new enrollment folder was made"
    );
}
