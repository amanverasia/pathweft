use super::*;
use internet_settings::Policy;
use pathweft_node::internet::{lab::LabRelay, qualify::Qualification};
use std::{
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
    fn network(&mut self, handle: &str, cellular: bool) {
        self.call("internet_network",json!({"available":true,"handle":handle,"validated":true,"captive":false,"blocked":false,"suspended":false,"roaming":false,"metered":false,"cellular":cellular}));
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
        let mut s = Self::new();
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
    assert_eq!(relays.len(), 4);
    assert!(relays.iter().all(|r| r["verdict"] == "unchecked"));
    assert!(!a.dir.join("internet/settings.json").exists());
}
#[test]
fn check_err_never_stores_ineligible() {
    let lab = Lab::new();
    lab.relays[0].refusals.store(4, Ordering::Relaxed);
    let mut a = Phone::setup(&lab, false);
    a.enable(true);
    wait(|| a.status()["relays"][4]["retry_after"].is_number());
    assert_eq!(a.status()["relays"][4]["verdict"], "unchecked");
}
#[test]
fn check_open_makes_relay_eligible() {
    let lab = Lab::new();
    let mut a = Phone::setup(&lab, false);
    a.enable(true);
    wait(|| a.status()["state"] == "on");
    let s = a.status();
    assert_eq!(s["relays"][4]["verdict"], "open");
    assert_eq!(s["relays"][4]["in_use"], true);
    // Each relay joining the eligible set is one revision: save, enable, two opens.
    wait(|| a.status()["relays"][5]["verdict"] == "open");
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
fn pair_phones(mut a: Phone, mut b: Phone) -> (Phone, Phone) {
    let invite = a.create();
    let preview = b.call("internet_invite_inspect", json!({"text":invite["text"]}));
    assert!(preview["public_key"] == a.own["public_key"]);
    b.call(
        "internet_invite_accept",
        json!({"text":invite["text"],"public_key":preview["public_key"]}),
    );
    wait(|| a.status()["requests"] == 1);
    let req = a.call("internet_requests", json!({}))["requests"][0].clone();
    assert!(req["code"] == preview["code"]);
    assert!(req["public_key"] == b.own["public_key"]);
    a.call(
        "internet_request_decide",
        json!({"id":req["id"],"approve":true}),
    );
    wait(|| {
        a.status()["contacts"][0]["state"] == "active"
            && b.status()["contacts"][0]["state"] == "active"
    });
    (a, b)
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
    assert!(rows[9..].iter().any(|r| r["in_use"] == true));
    assert!(rows[4..7].iter().all(|r| r["advertised"] == true));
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
    assert_eq!(s["network"]["reason"], "cellular");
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
    if let Some((refusing, accepting)) = isolated {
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
        wait(|| refusing.attempts() > 0 && receipt(&b).is_some());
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
        // If shutdown preceded the refusal commit, the persisted outstanding
        // write times out first (15s), then backs off (up to 36s). Allow
        // the worker polling intervals as well. No proposer can re-echo here.
        loop {
            if accepting
                .relays
                .iter()
                .any(|r| !r.events.lock().unwrap().is_empty())
            {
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
fn network_policy_precedence_and_mobile_opt_in() {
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
        ("cellular", "cellular"),
        ("metered", "metered"),
    ] {
        let report = a.call("internet_network", facts.clone());
        assert_eq!(report["reason"], reason);
        assert_eq!(report["eligible"], false);
        facts[key] = json!(!facts[key].as_bool().unwrap());
    }
    a.call(
        "internet_configure",
        json!({"mobile_data":true,"revision":0}),
    );
    facts["metered"] = json!(true);
    facts["cellular"] = json!(true);
    assert_eq!(a.call("internet_network", facts.clone())["eligible"], true);
    facts["roaming"] = json!(true);
    assert_eq!(a.call("internet_network", facts)["reason"], "roaming");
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
    assert_eq!(a.status()["relays"].as_array().unwrap().len(), 4);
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
    assert!(
        std::env::var_os("PW_LIVE_RELAYS").is_some(),
        "set PW_LIVE_RELAYS=1"
    );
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

fn assert_no_pin(phone: &mut Phone, peer: &Phone) {
    let result = phone
        .b
        .dispatch(
            &phone.dir,
            "request",
            &json!({
                "command":"queue","to":peer.own["id"],"message":"hello","ttl_ms":300000
            })
            .to_string(),
        )
        .unwrap();
    assert!(!result.ok);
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
    assert!(!queue(&mut a));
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
