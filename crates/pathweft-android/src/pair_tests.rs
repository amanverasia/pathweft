use super::*;
use internet_settings::Policy;
use pathweft_core::{Identity, internet::records::InternetInvite, pair::NearbyInvite};
use pathweft_node::{
    internet::{lab::LabRelay, qualify::Qualification},
    storage,
};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::runtime::Builder;

const CLOCK: u64 = 1_900_000_000_000;

fn real_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn wait_until(mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "condition timed out"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(25));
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
        let relays = rt.block_on(async { vec![LabRelay::new().await] });
        Self { relays, _rt: rt }
    }
}

struct Phone {
    b: Bridge,
    dir: PathBuf,
    own: Value,
    started: bool,
}
impl Drop for Phone {
    fn drop(&mut self) {
        if self.started {
            let _ = self.b.dispatch(&self.dir, "stop", "{}");
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Phone {
    fn new(clock_ms: Option<u64>) -> Self {
        let dir = std::env::temp_dir().join(format!("pw-e121-jni-{}", Uuid::new_v4()));
        let mut b = Bridge::default();
        if let Some(ms) = clock_ms {
            b.pair_clock_ms = Some(ms);
        }
        let mut p = Self {
            b,
            dir,
            own: Value::Null,
            started: false,
        };
        p.own = p.ok("identity", json!({}));
        p
    }
    fn dispatch(&mut self, op: &str, payload: Value) -> Response {
        self.b
            .dispatch(&self.dir, op, &payload.to_string())
            .unwrap()
    }
    fn ok(&mut self, op: &str, payload: Value) -> Value {
        let r = self.dispatch(op, payload);
        assert!(r.ok, "{op} failed: {:?}", r.error);
        r.result.unwrap()
    }
    fn err(&mut self, op: &str, payload: Value) -> String {
        let text = payload.to_string();
        let r = self.dispatch(op, payload);
        assert!(
            !r.ok,
            "{op} unexpectedly succeeded for {text}: {:?}",
            r.result
        );
        r.error.unwrap_or_default()
    }
    fn start(&mut self, name: &str) {
        self.start_with(json!({"listen":"127.0.0.1:0","discovery":false,"name":name}));
    }
    fn start_with(&mut self, settings: Value) {
        let r = self
            .b
            .dispatch(&self.dir, "start", &settings.to_string())
            .unwrap();
        assert!(r.ok, "start failed: {:?}", r.error);
        self.started = true;
        // The app sets the pairing card name right after every node start; existing flow
        // tests use the configured name for that card name.
        if let Some(name) = settings["name"].as_str() {
            let set = self
                .b
                .dispatch(
                    &self.dir,
                    "pair_set_own_name",
                    &json!({"name": name}).to_string(),
                )
                .unwrap();
            assert!(set.ok, "pair_set_own_name failed: {:?}", set.error);
        }
    }
    fn status(&mut self) -> Value {
        self.ok("request", json!({"command":"status"}))
    }
    fn stop(&mut self) {
        self.b.dispatch(&self.dir, "stop", "{}").unwrap();
        self.started = false;
    }
    fn online(lab: &Lab, name: &str, clock_ms: u64) -> Self {
        Self::online_with(lab, name, clock_ms, false)
    }
    fn online_with(lab: &Lab, name: &str, clock_ms: u64, discovery: bool) -> Self {
        let mut p = Self::new(Some(clock_ms));
        let root = p.dir.join("internet");
        let mut policy = Policy::load(&root).unwrap();
        policy.custom_only = true;
        let url = "wss://relay-pair.example.org/".to_string();
        policy.add(url.clone()).unwrap();
        policy
            .relays
            .last_mut()
            .unwrap()
            .record(Some(Qualification::Open), real_now());
        let mut map = HashMap::new();
        map.insert(url, lab.relays[0].port);
        policy.save(&root).unwrap();
        p.start_with(json!({
            "listen":"127.0.0.1:0","discovery":discovery,"name":name
        }));
        p.b.host
            .as_ref()
            .unwrap()
            .internet
            .as_ref()
            .unwrap()
            .lab(map);
        p.ok(
            "internet_network",
            json!({"available":true,"handle":"1","validated":true,"captive":false,"blocked":false,"suspended":false,"roaming":false,"metered":false,"cellular":false}),
        );
        let rev = p.ok("internet_status", json!({}))["revision"].clone();
        p.ok("internet_configure", json!({"revision":rev,"enabled":true}));
        wait_until(|| p.ok("internet_status", json!({}))["state"] == "on");
        p
    }
    fn invite_closed(&mut self, id: &str) -> bool {
        let own = self.own["id"].as_str().unwrap().to_owned();
        let path = self
            .dir
            .join("internet/auth")
            .join(own)
            .join("authorization");
        let Ok(bytes) = fs::read(&path) else {
            return false;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            return false;
        };
        value
            .get("invites")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    let row_id: Option<String> =
                        row.get("id").and_then(Value::as_array).map(|bytes| {
                            bytes.iter().filter_map(Value::as_u64).fold(
                                String::new(),
                                |mut out, b| {
                                    use std::fmt::Write;
                                    let _ = write!(out, "{b:02x}");
                                    out
                                },
                            )
                        });
                    row_id.as_deref() == Some(id) && row["closed"] == true
                })
            })
    }
    fn store_invite_ids(&mut self) -> Vec<String> {
        let at = real_now();
        let host = self.b.host.as_ref().unwrap();
        let internet = host.internet.as_ref().unwrap();
        host.runtime
            .block_on(internet.store.invites(at))
            .unwrap()
            .into_iter()
            .map(|i| {
                i.id.iter().fold(String::new(), |mut s, b| {
                    use std::fmt::Write;
                    let _ = write!(s, "{b:02x}");
                    s
                })
            })
            .collect()
    }
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("pw-e121-jni-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_private(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn nearby_text(identity: &Identity, name: &str, seed: [u8; 32]) -> String {
    let now = real_now();
    let invite = NearbyInvite {
        identity: identity.public_key(),
        invite_id: seed,
        created: now,
        expires: now + 3600,
        secret: pathweft_core::internet::keys::Secret::default(),
        name: name.to_owned(),
    };
    let mut invite = invite;
    invite.secret[0] = 9;
    invite.export(identity).unwrap().to_string()
}

fn internet_token(
    identity: &Identity,
    name: &str,
    seed: [u8; 32],
    secret: bool,
) -> (String, [u8; 32]) {
    let now = real_now();
    let inbox = pathweft_core::internet::keys::public_key(&[7u8; 32]).unwrap();
    let secret = if secret {
        let mut s = pathweft_core::internet::keys::Secret::default();
        s[0] = 7;
        Some(s)
    } else {
        None
    };
    let invite = InternetInvite {
        identity: identity.public_key(),
        invite_id: seed,
        dedicated_inbox_key: inbox,
        relays: vec!["wss://a.org/".to_owned()],
        capabilities: 1,
        created: now,
        expires: now + 3600,
        secret,
    };
    let token = invite.export(identity, now).unwrap().to_string();
    let body = token.strip_prefix("pathweft:internet-invite/1/").unwrap();
    let link = if name.is_empty() {
        format!("https://pathweft.com/i#i={body}")
    } else {
        format!("https://pathweft.com/i#n={name}&i={body}")
    };
    (link, seed)
}

fn hex_id(id: &[u8; 32]) -> String {
    id.iter().fold(String::new(), |mut s, b| {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
        s
    })
}

// ---- PairContract field checks ---------------------------------------------

fn need_str<'a>(v: &'a Value, key: &str, who: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{who}: {key} missing or not a string in {v}"))
}

fn need_hex(v: &Value, key: &str, len: usize, who: &str) -> String {
    let s = need_str(v, key, who);
    assert!(
        s.len() == len
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{who}: {key} is not {len} lowercase hex: {s:?}"
    );
    s.to_owned()
}

fn need_opt_str(v: &Value, key: &str, who: &str) -> Option<String> {
    match v.get(key) {
        Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => panic!("{who}: {key} missing or not string/null in {v}"),
    }
}

fn need_bool(v: &Value, key: &str, who: &str) -> bool {
    v.get(key)
        .and_then(Value::as_bool)
        .unwrap_or_else(|| panic!("{who}: {key} missing or not bool in {v}"))
}

fn need_u64(v: &Value, key: &str, who: &str) -> u64 {
    v.get(key)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("{who}: {key} missing or not unsigned int in {v}"))
}

fn need_array<'a>(v: &'a Value, key: &str, who: &str) -> &'a Vec<Value> {
    v.get(key)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{who}: {key} missing or not array in {v}"))
}

fn check_qr_rows(rows: &[Value], who: &str) {
    assert!(!rows.is_empty(), "{who}: qr rows empty");
    let width = rows[0].as_str().map(str::len).unwrap_or(0);
    assert!(width >= 21, "{who}: qr width {width}");
    assert_eq!(rows.len(), width, "{who}: qr rows not square");
    for row in rows {
        let s = row
            .as_str()
            .unwrap_or_else(|| panic!("{who}: qr row not string"));
        assert_eq!(s.len(), width, "{who}: qr row width");
        assert!(
            s.bytes().all(|b| b == b'0' || b == b'1'),
            "{who}: qr row chars"
        );
    }
}

/// Every field PairContract.kt `parseQr` reads.
fn check_pair_qr(qr: &Value, full: bool, who: &str) {
    assert!(qr.is_object(), "{who}: qr not object");
    need_hex(qr, "invite_id", 64, who);
    assert!(!need_str(qr, "text", who).is_empty(), "{who}: empty text");
    need_opt_str(qr, "name", who);
    let kind = need_str(qr, "kind", who);
    assert!(
        matches!(kind, "on_screen" | "offline_only"),
        "{who}: kind {kind}"
    );
    need_u64(qr, "expires", who);
    check_qr_rows(need_array(qr, "qr", who), who);
    if full {
        need_bool(qr, "accepting", who);
        need_bool(qr, "foreground", who);
        need_u64(qr, "grace_remaining_ms", who);
        need_u64(qr, "foreground_remaining_ms", who);
    }
}

/// Every field PairContract.kt `PairOutgoing.parse` reads.
fn check_pair_outgoing(row: &Value, state: &str, who: &str) -> Value {
    assert_eq!(need_str(row, "state", who), state, "{who}: state");
    need_hex(row, "invite_id", 64, who);
    need_hex(row, "public_key", 128, who);
    need_hex(row, "contact", 64, who);
    need_opt_str(row, "name", who);
    let code = need_str(row, "code", who);
    assert_eq!(code.replace(' ', "").len(), 30, "{who}: code {code:?}");
    assert!(code.replace(' ', "").bytes().all(|b| b.is_ascii_digit()));
    let session = need_opt_str(row, "session_id", who);
    if let Some(session) = &session {
        assert!(
            session.len() == 128
                && session
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "{who}: session_id"
        );
    }
    let match_code = need_opt_str(row, "match_code", who);
    if let Some(m) = &match_code {
        let digits = m.replace(' ', "");
        assert_eq!(digits.len(), 6, "{who}: match_code {m:?}");
        assert!(digits.bytes().all(|b| b.is_ascii_digit()));
        assert!(
            m.len() == 7 && m.as_bytes()[3] == b' ',
            "{who}: match_code format {m:?}"
        );
    }
    let visible = need_bool(row, "digits_visible", who);
    let remaining = need_u64(row, "digits_remaining_ms", who);
    need_bool(row, "also_internet", who);
    need_bool(row, "checking_can_fallback", who);
    need_bool(row, "checking_expired", who);
    need_bool(row, "contact_saved", who);
    let hashes = need_u64(row, "req_hash_count", who);
    assert!(need_u64(row, "expires_in_ms", who) > 0 || state == "completed");
    match state {
        "checking" => {
            assert!(session.is_none() && match_code.is_none() && !visible && remaining == 0);
            assert!(hashes >= 1, "{who}: req_hash_count {hashes}");
        }
        "challenged" => {
            assert!(session.is_some(), "{who}: challenged session_id");
            assert!(match_code.is_some(), "{who}: challenged match_code");
            assert!(visible && remaining > 0, "{who}: challenged digits");
        }
        "completed" => {
            assert!(
                match_code.is_none(),
                "{who}: completed match_code must be null"
            );
            assert!(!visible && remaining == 0, "{who}: completed digits hidden");
            if session.is_none() {
                // Far-apart completed rows carry no PWP1 session or req hashes.
                assert_eq!(hashes, 0, "{who}: far-apart completed req_hash_count");
            } else {
                assert!(hashes >= 1, "{who}: completed req_hash_count {hashes}");
            }
        }
        _ => {}
    }
    row.clone()
}

/// Every field PairContract.kt `PairIncoming.parse` reads.
fn check_pair_incoming(row: &Value, who: &str) {
    need_hex(row, "session_id", 128, who);
    need_hex(row, "invite_id", 64, who);
    need_hex(row, "req_hash", 64, who);
    need_hex(row, "public_key", 128, who);
    need_hex(row, "contact", 64, who);
    need_opt_str(row, "name", who);
    let code = need_str(row, "code", who);
    assert_eq!(code.replace(' ', "").len(), 30, "{who}: incoming code");
    need_u64(row, "wrong_attempts", who);
    assert!(
        need_u64(row, "expires_in_ms", who) > 0,
        "{who}: incoming expires_in_ms"
    );
}

/// Every field PairContract.kt `PairFinishing.parse` reads.
fn check_pair_finishing(row: &Value, who: &str) {
    need_hex(row, "invite_id", 64, who);
    need_hex(row, "contact", 64, who);
    need_hex(row, "public_key", 128, who);
    need_opt_str(row, "name", who);
    assert!(need_u64(row, "since", who) > 0, "{who}: finishing since");
    need_bool(row, "contact_saved", who);
    if let Some(value) = row.get("expires_in_ms") {
        assert!(
            value.as_u64().is_some(),
            "{who}: finishing expires_in_ms type"
        );
    }
}

/// Every field PairContract.kt `OneSidedContact.parse` reads.
fn check_one_sided(row: &Value, who: &str) {
    need_hex(row, "contact", 64, who);
    need_hex(row, "public_key", 128, who);
    need_opt_str(row, "name", who);
    assert!(need_u64(row, "since", who) > 0, "{who}: one_sided since");
    need_bool(row, "contact_saved", who);
}

/// Every field PairContract.kt `PairFinishingInternet.parse` reads.
fn check_pair_finishing_internet(row: &Value, who: &str) {
    need_hex(row, "invite_id", 64, who);
    need_hex(row, "contact", 64, who);
    need_hex(row, "public_key", 128, who);
    need_opt_str(row, "name", who);
    assert!(
        need_u64(row, "since", who) > 0,
        "{who}: finishing_internet since"
    );
    assert_eq!(
        need_str(row, "status", who),
        "waiting_for_other_phone",
        "{who}: status"
    );
}

/// Every field PairContract.kt `InternetInviteSummary.parse` reads.
fn check_internet_invite_row(row: &Value, who: &str) -> (String, bool) {
    let id = need_hex(row, "id", 64, who);
    assert!(need_u64(row, "expires", who) > 0, "{who}: invite expires");
    need_u64(row, "requests", who);
    let on_screen = need_bool(row, "on_screen", who);
    (id, on_screen)
}

/// Every field PairContract.kt `PairStatus.parse` reads.
fn check_pair_status(status: &Value, who: &str) {
    assert!(status.is_object(), "{who}: status not object");
    if !status["qr"].is_null() {
        check_pair_qr(&status["qr"], true, who);
    }
    need_bool(status, "refresh", who);
    if !status["incoming"].is_null() {
        check_pair_incoming(&status["incoming"], who);
    }
    if !status["outgoing"].is_null() {
        let state = need_str(&status["outgoing"], "state", who).to_owned();
        check_pair_outgoing(&status["outgoing"], &state, who);
    }
    for row in need_array(status, "completed", who) {
        check_pair_outgoing(row, "completed", who);
    }
    for row in need_array(status, "finishing", who) {
        check_pair_finishing(row, who);
    }
    for row in need_array(status, "one_sided", who) {
        check_one_sided(row, who);
    }
    for row in need_array(status, "finishing_internet", who) {
        check_pair_finishing_internet(row, who);
    }
    for counter in [
        "rate_dropped",
        "invalid_dropped",
        "replay_retransmits",
        "collisions",
        "rotations",
    ] {
        need_u64(status, counter, who);
    }
}

/// Every field PairContract.kt `PairScanResult.parse` reads.
fn check_scan_pairing(result: &Value, format: &str, who: &str) {
    assert_eq!(need_str(result, "kind", who), "pairing", "{who}: scan kind");
    assert_eq!(
        need_str(result, "format", who),
        format,
        "{who}: scan format"
    );
    need_hex(result, "invite_id", 64, who);
    need_hex(result, "contact", 64, who);
    need_hex(result, "public_key", 128, who);
    need_opt_str(result, "name", who);
    check_pair_outgoing(&result["outgoing"], "checking", who);
}

fn check_scan_legacy_card(result: &Value, who: &str) {
    assert_eq!(
        need_str(result, "kind", who),
        "legacy_card",
        "{who}: scan kind"
    );
    need_hex(result, "contact", 64, who);
    need_hex(result, "public_key", 128, who);
    need_opt_str(result, "name", who);
}

fn check_scan_invite(result: &Value, legacy: bool, who: &str) {
    assert_eq!(
        need_str(result, "kind", who),
        if legacy {
            "legacy_internet_invite"
        } else {
            "internet_invite"
        },
        "{who}: scan invite kind"
    );
    need_hex(result, "contact", 64, who);
    need_hex(result, "public_key", 128, who);
    need_hex(result, "invite_id", 64, who);
    assert!(
        !need_array(result, "relays", who).is_empty() || legacy,
        "{who}: relays"
    );
    need_u64(result, "expires", who);
    need_opt_str(result, "name", who);
}

/// Every field PairContract.kt `PendingOutgoing.parse` rows read.
fn check_pending_outgoing(value: &Value, who: &str) {
    assert!(value.is_object(), "{who}: pending_outgoing not object");
    for row in need_array(value, "pending", who) {
        need_hex(row, "invite_id", 64, who);
        need_hex(row, "contact", 64, who);
        need_hex(row, "public_key", 128, who);
        need_opt_str(row, "name", who);
        assert_eq!(
            need_str(row, "code", who).replace(' ', "").len(),
            30,
            "{who}: pending code"
        );
        assert!(
            !need_array(row, "relays", who).is_empty(),
            "{who}: pending relays"
        );
        assert!(need_u64(row, "expires", who) > 0, "{who}: pending expires");
        assert_eq!(
            need_str(row, "status", who),
            "waiting_for_approval",
            "{who}: pending status"
        );
    }
    for row in need_array(value, "ready", who) {
        need_hex(row, "invite_id", 64, who);
        need_hex(row, "contact", 64, who);
        need_hex(row, "public_key", 128, who);
        need_opt_str(row, "name", who);
        assert_eq!(
            need_str(row, "code", who).replace(' ', "").len(),
            30,
            "{who}: ready code"
        );
        assert!(need_u64(row, "expires", who) > 0, "{who}: ready expires");
        need_bool(row, "already_contact", who);
        assert_eq!(
            need_str(row, "status", who),
            "ready_to_finish",
            "{who}: ready status"
        );
    }
    for row in need_array(value, "finishing", who) {
        need_hex(row, "invite_id", 64, who);
        need_hex(row, "contact", 64, who);
        need_hex(row, "public_key", 128, who);
        need_opt_str(row, "name", who);
        assert!(
            need_u64(row, "since", who) > 0,
            "{who}: pending finishing since"
        );
        assert_eq!(
            need_str(row, "status", who),
            "waiting_for_other_phone",
            "{who}: finishing status"
        );
    }
}

fn wire_events(phone: &mut Phone) -> Vec<Value> {
    phone.ok("events", json!({}))["events"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn find_event<'a>(
    events: &'a [Value],
    name: &str,
    details_key: &str,
    key_value: &str,
) -> &'a Value {
    events
        .iter()
        .find(|e| {
            e["event"] == json!(name)
                && (details_key.is_empty() || e["details"][details_key] == json!(key_value))
        })
        .unwrap_or_else(|| panic!("missing event {name} {details_key}={key_value}: {events:?}"))
}

fn wait_for_secs(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(secs),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---- Pure logic tests ------------------------------------------------------

#[test]
fn refresh_backoff_doubles_and_caps_at_ten_minutes() {
    assert_eq!(crate::pair::refresh_backoff_ms(0), 0);
    assert_eq!(crate::pair::refresh_backoff_ms(1), 30_000);
    assert_eq!(crate::pair::refresh_backoff_ms(2), 60_000);
    assert_eq!(crate::pair::refresh_backoff_ms(3), 120_000);
    assert_eq!(crate::pair::refresh_backoff_ms(4), 240_000);
    assert_eq!(crate::pair::refresh_backoff_ms(5), 480_000);
    assert_eq!(crate::pair::refresh_backoff_ms(6), 600_000);
    assert_eq!(crate::pair::refresh_backoff_ms(7), 600_000);
    assert_eq!(crate::pair::refresh_backoff_ms(100), 600_000);
}

#[test]
fn pair_events_never_expose_digits_secrets_texts_or_codes() {
    let events = [
        json!({"event":"pair_challenge_ready","details":{
            "session_id":"s","invite_id":"i","contact":"c","public_key":"p","name":"Ravi",
            "also_internet":true,"digits_visible_ms":120000,
            "match_code":"482 917","code":"123451234512345123451234512345",
            "secret":"ssss","text":"https://pathweft.com/i#n=Ravi&i=SECRET"
        }}),
        json!({"event":"pair_request_received","details":{
            "session_id":"s","invite_id":"i","contact":"c","public_key":"p","name":"Ravi",
            "challenged_count":1,"match_code":"482 917","text":"SECRET"
        }}),
        json!({"event":"pair_code_rotated","details":{
            "invite_id":"old","new_invite_id":"new","reason":"attempts","secret":"ssss","code":"123"
        }}),
        json!({"event":"pair_completed","details":{
            "contact":"c","public_key":"p","name":"Ravi","also_internet":true,"role":"a",
            "kind":"local","via":"text","invite_id":"i","secret":"ssss","match_code":"482 917"
        }}),
        json!({"event":"internet_pending_ready","details":{
            "contact":"c","public_key":"p","name":"Maya","invite_id":"i","code":"12345","secret":"s"
        }}),
    ];
    for event in events {
        let clean = crate::pair::sanitize_event(event);
        let text = serde_json::to_string(&clean).unwrap();
        for forbidden in [
            "482 917",
            "123451234512345123451234512345",
            "SECRET",
            "ssss",
        ] {
            assert!(!text.contains(forbidden), "{text}");
        }
        assert!(clean["details"].get("match_code").is_none());
        assert!(clean["details"].get("secret").is_none());
        assert!(clean["details"].get("text").is_none());
        assert!(clean["details"].get("code").is_none());
    }
    // An unknown pair event still drops sensitive-looking fields.
    let clean = crate::pair::sanitize_event(json!({
        "event":"pair_state_error","details":{"file":"ledger","secret":"s","text":"t"}
    }));
    assert_eq!(clean["details"], json!({"file":"ledger"}));
    // Non-pair events pass unchanged.
    let other = json!({"event":"text_received","details":{"text":"hello"}});
    assert_eq!(crate::pair::sanitize_event(other.clone()), other);
}

#[test]
fn node_and_internet_status_join_keeps_always_present_arrays() {
    let row = json!({"invite_id":"i","contact":"c","public_key":"p","name":"Ravi","since":1,"status":"waiting_for_other_phone"});
    let joined = crate::pair::join_node_and_internet(
        json!({"qr":null,"one_sided":null,"finishing_internet":[row.clone()],"incoming":null}),
    );
    assert_eq!(joined["one_sided"], json!([]));
    assert_eq!(joined["finishing_internet"], json!([row]));
    let joined = crate::pair::join_node_and_internet(json!({"one_sided":[{"contact":"c"}]}));
    assert_eq!(joined["one_sided"].as_array().unwrap().len(), 1);
    assert_eq!(joined["finishing_internet"], json!([]));
}

#[test]
fn error_mapping_is_exact_and_never_leaks_details() {
    let cases = [
        ("pair_scan", "scan_in_person", "scan_in_person"),
        ("pair_scan", "too_many_pairings", "too_many_pairings"),
        ("pair_decide", "no active pairing session", "no_session"),
        ("pair_decide", "wrong pairing session", "wrong_session"),
        ("pair_decide", "pairing session changed", "wrong_session"),
        (
            "pair_decide",
            "too many wrong digits; pairing session closed",
            "session_closed",
        ),
        ("pair_decide", "wrong digits", "wrong_digits"),
        ("pair_decide", "pairing session timed out", "expired"),
        ("pair_scan", "cannot pair with yourself", "self"),
        ("pair_scan", "cannot add your own key as a contact", "self"),
        ("pair_scan", "person is blocked", "blocked"),
        ("pair_decide", "person is blocked", "blocked_or_conflict"),
        ("pair_scan", "contact key conflict", "blocked_or_conflict"),
        ("pair_scan", "too many contacts", "too_many_contacts"),
        ("pair_decide", "bad_payload", "bad_payload"),
        (
            "pair_decide",
            "could not save finishing state",
            "store_failed",
        ),
        (
            "pair_scan",
            "invalid private state; preserve it for recovery",
            "store_failed",
        ),
        (
            "pair_scan",
            "injected pair state write failure",
            "store_failed",
        ),
        (
            "pair_scan",
            "some unknown parse failure with a secret 482 917",
            "bad_invite",
        ),
        (
            "pair_decide",
            "some unknown failure with a secret 482 917",
            "failed",
        ),
    ];
    for (cmd, message, expected) in cases {
        let mapped = crate::pair::map_pair_error_for_test(cmd, message);
        assert_eq!(mapped, expected, "{cmd}: {message}");
        assert!(!mapped.contains("482") && !mapped.contains("secret"));
    }
}

// ---- Command tests: network off -------------------------------------------

#[test]
fn every_pair_command_answers_not_running_while_network_is_off() {
    let mut p = Phone::new(Some(CLOCK));
    assert_eq!(p.err("pair_qr_create", json!({})), "not_running");
    assert_eq!(p.err("pair_share_link_create", json!({})), "not_running");
    assert_eq!(
        p.err("pair_scan", json!({"text":"x","source":"camera"})),
        "not_running"
    );
    assert_eq!(p.err("pair_status", json!({})), "not_running");
    assert_eq!(
        p.err(
            "pair_decide",
            json!({"session_id":"a".repeat(128),"digits":"482917","also_internet":false})
        ),
        "not_running"
    );
    assert_eq!(p.err("pair_cancel", json!({"qr":true})), "not_running");
    let key = Identity::generate().unwrap().public_key().to_string();
    assert_eq!(
        p.err("pair_saved", json!({"public_key":key})),
        "not_running"
    );
}

// ---- pair_qr_create --------------------------------------------------------

#[test]
fn pair_qr_create_offline_returns_nearby_only_code() {
    let mut p = Phone::new(Some(CLOCK));
    p.start("Maya");
    let result = p.ok("pair_qr_create", json!({}));
    assert_eq!(result["kind"], "offline_only");
    assert_eq!(result["refresh"], false);
    assert_eq!(result["name"], "Maya");
    assert_eq!(result["invite_id"].as_str().unwrap().len(), 64);
    assert!(
        result["text"]
            .as_str()
            .unwrap()
            .starts_with("pathweft:contact-invite/1/")
    );
    let rows = result["qr"].as_array().unwrap();
    assert!(rows.len() > 20);
    assert!(rows.iter().all(|row| {
        row.as_str()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b == b'0' || b == b'1'))
    }));
    assert!(result["expires"].is_u64());
    // Unknown fields and wrong JSON types are bad_payload.
    assert_eq!(
        p.err("pair_qr_create", json!({"unexpected":true})),
        "bad_payload"
    );
    assert_eq!(p.err("pair_qr_create", json!([])), "bad_payload");
    let r = p.b.dispatch(&p.dir, "pair_qr_create", "not json").unwrap();
    assert_eq!(r.error.as_deref(), Some("bad_payload"));
}

#[test]
fn pair_qr_create_online_returns_unified_on_screen_link_and_stores_invite() {
    let lab = Lab::new();
    let mut p = Phone::online(&lab, "Maya", CLOCK);
    let result = p.ok("pair_qr_create", json!({}));
    assert_eq!(result["kind"], "on_screen");
    assert_eq!(result["refresh"], false);
    assert_eq!(result["name"], "Maya");
    let text = result["text"].as_str().unwrap();
    assert!(
        text.starts_with("https://pathweft.com/i#n=Maya&i="),
        "{text}"
    );
    let (invite, secret) = pathweft_core::pair::import_internet_invite_without_clock(text).unwrap();
    assert_eq!(
        hex_id(&invite.invite_id),
        result["invite_id"].as_str().unwrap()
    );
    assert!(secret.iter().any(|b| *b != 0));
    assert!(
        p.store_invite_ids()
            .contains(&result["invite_id"].as_str().unwrap().to_owned())
    );
    assert!(result["qr"].as_array().is_some_and(|q| !q.is_empty()));
    wait_until(|| {
        p.ok("internet_status", json!({}))["invites"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["id"] == result["invite_id"] && row["on_screen"] == true)
            })
    });
    let status = p.ok("internet_status", json!({}));
    let row = need_array(&status, "invites", "internet_status invites")
        .iter()
        .find(|row| row["id"] == result["invite_id"])
        .expect("created invite row");
    let (id, on_screen) = check_internet_invite_row(row, "created invite row");
    assert_eq!(id, result["invite_id"].as_str().unwrap());
    assert!(on_screen);
    let debug = format!("{:?}", p.b.host.as_ref().unwrap().pair);
    assert!(!debug.contains(result["invite_id"].as_str().unwrap()));
    assert!(!debug.contains("Maya"));
    assert!(!debug.contains(text));
}

#[test]
fn pair_qr_create_falls_back_when_internet_is_on_but_not_usable() {
    let lab = Lab::new();
    let mut p = Phone::online(&lab, "Maya", CLOCK);
    p.ok(
        "internet_network",
        json!({"available":true,"handle":"1","validated":true,"captive":false,"blocked":false,"suspended":false,"roaming":true,"metered":false,"cellular":false}),
    );
    let result = p.ok("pair_qr_create", json!({}));
    assert_eq!(result["kind"], "offline_only");
    assert!(
        result["text"]
            .as_str()
            .unwrap()
            .starts_with("pathweft:contact-invite/1/")
    );
}

// ---- pair_share_link_create ------------------------------------------------

#[test]
fn pair_share_link_create_needs_internet_and_returns_remote_only_link() {
    let mut offline = Phone::new(Some(CLOCK));
    offline.start("Maya");
    assert_eq!(
        offline.err("pair_share_link_create", json!({})),
        "internet_off"
    );
    let lab = Lab::new();
    let mut p = Phone::online(&lab, "Maya", CLOCK);
    let result = p.ok("pair_share_link_create", json!({}));
    assert_eq!(result["kind"], "remote_only");
    assert_eq!(result["name"], "Maya");
    assert!(result.get("note").is_none());
    let text = result["text"].as_str().unwrap();
    assert!(text.starts_with("https://pathweft.com/i#n=Maya&i="));
    let (invite, _) = pathweft_core::pair::import_internet_invite_without_clock(text).unwrap();
    assert_eq!(
        hex_id(&invite.invite_id),
        result["invite_id"].as_str().unwrap()
    );
    assert!(result["qr"].as_array().is_some_and(|q| !q.is_empty()));
    assert!(
        p.store_invite_ids()
            .contains(&result["invite_id"].as_str().unwrap().to_owned())
    );
    // The on-screen QR was not changed by a share link.
    let status = p.ok("pair_status", json!({}));
    assert!(status["qr"].is_null());
    wait_until(|| {
        p.ok("internet_status", json!({}))["invites"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["id"] == result["invite_id"] && row["on_screen"] == false)
            })
    });
    let status = p.ok("internet_status", json!({}));
    let row = need_array(&status, "invites", "internet_status invites")
        .iter()
        .find(|row| row["id"] == result["invite_id"])
        .expect("shared invite row");
    let (id, on_screen) = check_internet_invite_row(row, "shared invite row");
    assert_eq!(id, result["invite_id"].as_str().unwrap());
    assert!(!on_screen);

    let with_note = p.ok("pair_share_link_create", json!({"note":"Ravi from work"}));
    assert_eq!(with_note["note"], "Ravi from work");
    for bad in [
        json!({"note":null}),
        json!({"note":123}),
        json!({"note":"x".repeat(513)}),
        json!({"unknown":true}),
        json!({"note":"x","unknown":true}),
    ] {
        assert_eq!(p.err("pair_share_link_create", bad), "bad_payload");
    }
}

fn fill_pair_ledger_with_consumed_marks(dir: &Path, own: &Value, now_ms: u64) {
    let mut entries = Vec::new();
    for byte in 0u8..128 {
        let mut id = [0u8; 32];
        id[0] = byte;
        entries.push(json!({
            "invite_id": hex_id(&id),
            "kind": "remote_only",
            "state": "consumed",
            "foreground_until_ms": 0,
            "relay_revoke_at_ms": 0,
            "challenged_count": 0,
            "seen_requests": [],
            "first_a_pk": null,
            "created_at_ms": now_ms + u64::from(byte),
            "expires_at_ms": now_ms + 86_400_000,
            "consumed_by": "req",
        }));
    }
    write_private(
        &dir.join("control.sock.pair-invites.json"),
        &json!({
            "version": 1,
            "owner": own["public_key"],
            "entries": entries,
            "saved_wall_ms": now_ms,
        }),
    );
}

#[test]
fn too_many_pairings_is_reported_by_qr_and_share_link_commands() {
    let mut offline = Phone::new(Some(CLOCK));
    offline.start("Maya");
    fill_pair_ledger_with_consumed_marks(&offline.dir, &offline.own, CLOCK);
    assert_eq!(
        offline.err("pair_qr_create", json!({})),
        "too_many_pairings"
    );

    let lab = Lab::new();
    let mut online = Phone::online(&lab, "Maya", CLOCK);
    fill_pair_ledger_with_consumed_marks(&online.dir, &online.own, CLOCK);
    assert_eq!(
        online.err("pair_share_link_create", json!({})),
        "too_many_pairings"
    );
    assert_eq!(online.err("pair_qr_create", json!({})), "too_many_pairings");
}

#[test]
fn pairing_card_name_is_set_after_start_restart_and_change() {
    let mut stopped = Phone::new(Some(CLOCK));
    assert_eq!(
        stopped.err("pair_set_own_name", json!({"name": "Pix"})),
        "not_running"
    );

    let mut p = Phone::new(Some(CLOCK));
    let settings = json!({"listen":"127.0.0.1:0","name":"Android","discovery":false});
    let started =
        p.b.dispatch(&p.dir, "start", &settings.to_string())
            .unwrap();
    assert!(started.ok, "start failed: {:?}", started.error);
    p.started = true;
    // Before the app sets the card name: empty, never the node's general name "Android".
    let unset = p.ok("pair_qr_create", json!({}));
    assert_eq!(unset["name"], "");
    let text = unset["text"].as_str().unwrap();
    assert_ne!(parse_qr_text(text).name, "Android");
    assert_eq!(parse_qr_text(text).name, "");
    for bad in [
        json!({}),
        json!({"name": 7}),
        json!({"name": "x", "unknown": true}),
        json!({"name": null}),
    ] {
        assert_eq!(p.err("pair_set_own_name", bad), "bad_payload");
    }
    assert_eq!(
        p.ok("pair_set_own_name", json!({"name": " \u{202E}Pix\n "})),
        json!({"name": "Pix"})
    );
    let pix = p.ok("pair_qr_create", json!({}));
    assert_eq!(pix["name"], "Pix");
    assert_eq!(parse_qr_text(pix["text"].as_str().unwrap()).name, "Pix");

    // Change name: the next code has the new name.
    assert_eq!(
        p.ok("pair_set_own_name", json!({"name": "PixTwo"})),
        json!({"name": "PixTwo"})
    );
    let changed = p.ok("pair_qr_create", json!({}));
    assert_eq!(changed["name"], "PixTwo");
    assert_eq!(
        parse_qr_text(changed["text"].as_str().unwrap()).name,
        "PixTwo"
    );

    // Restart the node: the in-memory card name is gone until the app sets it again.
    p.stop();
    let started =
        p.b.dispatch(&p.dir, "start", &settings.to_string())
            .unwrap();
    assert!(started.ok, "restart failed: {:?}", started.error);
    p.started = true;
    assert_eq!(p.ok("pair_qr_create", json!({}))["name"], "");
    assert_eq!(
        p.ok("pair_set_own_name", json!({"name": "Pix"})),
        json!({"name": "Pix"})
    );
    assert_eq!(p.ok("pair_qr_create", json!({}))["name"], "Pix");

    // Online unified links use the same app card name, also after a change.
    let lab = Lab::new();
    let mut online = Phone::online(&lab, "Maya", CLOCK);
    online.ok("pair_set_own_name", json!({"name": "Redmi"}));
    let link = online.ok("pair_share_link_create", json!({}));
    assert_eq!(link["name"], "Redmi");
    assert!(
        link["text"]
            .as_str()
            .unwrap()
            .starts_with("https://pathweft.com/i#n=Redmi&i="),
        "{}",
        link["text"]
    );
    online.ok("pair_set_own_name", json!({"name": "RedmiNew"}));
    let on_screen = online.ok("pair_qr_create", json!({}));
    assert_eq!(on_screen["name"], "RedmiNew");
    assert!(
        on_screen["text"]
            .as_str()
            .unwrap()
            .starts_with("https://pathweft.com/i#n=RedmiNew&i="),
        "{}",
        on_screen["text"]
    );
}

fn parse_qr_text(text: &str) -> NearbyInvite {
    NearbyInvite::import_without_clock(text).unwrap()
}

#[test]
fn collision_and_rotation_events_keep_null_new_invite_id() {
    let collision = crate::pair::sanitize_event(json!({
        "event": "pair_two_phones_collision",
        "details": {
            "invite_id": "old",
            "new_invite_id": null,
            "secret": "ssss",
            "text": "secret-text",
            "code": "123451234512345123451234512345"
        }
    }));
    assert_eq!(
        collision["details"],
        json!({"invite_id": "old", "new_invite_id": null})
    );
    let rotated = crate::pair::sanitize_event(json!({
        "event": "pair_code_rotated",
        "details": {
            "invite_id": "old",
            "new_invite_id": null,
            "reason": "attempts",
            "secret": "ssss",
            "text": "secret-text"
        }
    }));
    assert_eq!(
        rotated["details"],
        json!({"invite_id": "old", "new_invite_id": null, "reason": "attempts"})
    );
}

#[test]
fn pair_status_omits_blocked_forgotten_and_unconfirmed_far_rows() {
    let mut p = Phone::new(Some(CLOCK));
    p.start("Maya");
    let own_key = p.own["public_key"].as_str().unwrap().to_owned();
    let blocked = Identity::generate().unwrap();
    let forgotten = Identity::generate().unwrap();
    let ghost = Identity::generate().unwrap();
    let allowed = Identity::generate().unwrap();
    let expires = CLOCK + 86_400_000;
    let secret = "11".repeat(32);
    p.ok(
        "contact_block",
        json!({"contact": blocked.id().to_string()}),
    );
    write_private(
        &p.dir.join("control.sock.pair-forgotten.json"),
        &json!({"version": 1, "owner": own_key, "entries": [forgotten.id().to_string()]}),
    );
    let finishing_row = |who: &Identity, one_sided: bool| {
        json!({
            "invite_id": "22".repeat(32),
            "a_pk": who.public_key().to_string(),
            "secret": secret,
            "nonce_a": "33".repeat(16),
            "nonce_b": "44".repeat(16),
            "req_hash": "55".repeat(32),
            "confirm_inner": "66",
            "also_internet": false,
            "name": "Person",
            "contact_saved": false,
            "repair": false,
            "acked": false,
            "one_sided": one_sided,
            "created_wall_ms": CLOCK,
            "expires_wall_ms": expires,
        })
    };
    write_private(
        &p.dir.join("control.sock.pair-finishing.json"),
        &json!({
            "version": 1,
            "owner": own_key,
            "entries": [
                finishing_row(&blocked, false),
                finishing_row(&forgotten, true),
                finishing_row(&allowed, false),
            ],
            "saved_wall_ms": CLOCK,
        }),
    );
    let pending_row = |who: &Identity, state: &str| {
        json!({
            "b_pk": who.public_key().to_string(),
            "invite_id": "77".repeat(32),
            "secret": secret,
            "nonce_a": "88".repeat(16),
            "sent_req_hashes": [],
            "nonce_b": null,
            "chosen_req_hash": null,
            "match_code": null,
            "name": "Person",
            "a_name": "Maya",
            "a_desc": "",
            "also_internet": false,
            "internet_unchanged": false,
            "state": state,
            "created_wall_ms": CLOCK,
            "expires_wall_ms": expires,
            "contact_saved": false,
            "acked": false,
        })
    };
    write_private(
        &p.dir.join("control.sock.pair-pending.json"),
        &json!({
            "version": 1,
            "owner": own_key,
            "entries": [
                pending_row(&blocked, "checking"),
                pending_row(&forgotten, "challenged"),
            ],
            "far_completed": [{
                "invite_id": "99".repeat(32),
                "public_key": ghost.public_key().to_string(),
                "name": "Ghost",
                "created_wall_ms": CLOCK,
                "expires_wall_ms": expires,
                "contact_saved": false,
            }],
            "saved_wall_ms": CLOCK,
        }),
    );

    let status = p.ok("pair_status", json!({"qr_visible": false}));
    check_pair_status(&status, "status with omitted rows");
    assert!(status["qr"].is_null());
    assert!(status["incoming"].is_null());
    assert!(
        status["outgoing"].is_null(),
        "blocked/forgotten pending rows must be omitted"
    );
    assert!(
        status["completed"].as_array().unwrap().is_empty(),
        "an unconfirmed far-apart row must not be shown"
    );
    assert!(
        status["one_sided"].as_array().unwrap().is_empty(),
        "forgotten one-sided row must be omitted"
    );
    let finishing = status["finishing"].as_array().unwrap();
    assert_eq!(finishing.len(), 1);
    assert_eq!(finishing[0]["public_key"], allowed.public_key().to_string());
    assert!(status["finishing_internet"].as_array().unwrap().is_empty());
    assert!(
        status["finishing"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["public_key"] != blocked.public_key().to_string())
    );
}

#[test]
fn https_invite_links_work_with_internet_invite_inspect_and_accept() {
    let lab = Lab::new();
    let mut a = Phone::online(&lab, "Maya", CLOCK);
    let mut b = Phone::online(&lab, "Ravi", CLOCK);
    let link = a.ok("pair_share_link_create", json!({}))["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(link.starts_with("https://pathweft.com/i#"));
    let inspected = b.ok("internet_invite_inspect", json!({"text":link}));
    assert_eq!(inspected["public_key"], a.own["public_key"]);
    assert_eq!(inspected["contact"], a.own["id"]);
    assert_eq!(
        inspected["code"].as_str().unwrap().replace(' ', "").len(),
        30
    );
    assert!(inspected["relays"].is_array());
    let accepted = b.ok(
        "internet_invite_accept",
        json!({"text":link,"public_key":inspected["public_key"]}),
    );
    assert_eq!(accepted["contact"], a.own["id"]);
    assert_eq!(accepted["public_key"], a.own["public_key"]);
    assert!(accepted["added_relays"].is_array());
    let bad =
        b.b.dispatch(
            &b.dir,
            "internet_invite_inspect",
            &json!({"text":"https://pathweft.com/i#n=Bad&i=!!"}).to_string(),
        )
        .unwrap();
    assert_eq!(bad.error.as_deref(), Some("internet:bad_invite"));

    // Pending outgoing rows appear after accepting; finish before approval is not_ready;
    // cancel removes the row and leaves it unknown.
    let pending = b.ok("internet_pending_outgoing", json!({}));
    assert_eq!(pending["pending"].as_array().unwrap().len(), 1);
    assert_eq!(pending["ready"], json!([]));
    assert_eq!(pending["finishing"], json!([]));
    let row = &pending["pending"][0];
    assert_eq!(row["public_key"], a.own["public_key"]);
    assert_eq!(row["contact"], a.own["id"]);
    assert_eq!(row["name"], "Maya");
    assert_eq!(row["code"], inspected["code"]);
    assert_eq!(row["status"], "waiting_for_approval");
    assert!(row["invite_id"].as_str().is_some_and(|id| id.len() == 64));
    assert!(row["expires"].is_u64());
    assert!(row["relays"].is_array());
    let key = a.own["public_key"].as_str().unwrap().to_owned();
    let finish =
        b.b.dispatch(
            &b.dir,
            "internet_pending_finish",
            &json!({"public_key":key}).to_string(),
        )
        .unwrap();
    assert_eq!(finish.error.as_deref(), Some("internet:not_ready"));
    let cancelled = b.ok("internet_pending_cancel", json!({"public_key":key}));
    assert_eq!(cancelled["cancelled"], true);
    assert_eq!(cancelled["contact"], a.own["id"]);
    assert_eq!(cancelled["public_key"], a.own["public_key"]);
    assert_eq!(
        b.ok("internet_pending_outgoing", json!({}))["pending"],
        json!([])
    );
    assert_eq!(
        b.b.dispatch(
            &b.dir,
            "internet_pending_finish",
            &json!({"public_key":key}).to_string()
        )
        .unwrap()
        .error
        .as_deref(),
        Some("internet:unknown_pending")
    );
    assert_eq!(
        b.b.dispatch(
            &b.dir,
            "internet_pending_cancel",
            &json!({"public_key":key}).to_string()
        )
        .unwrap()
        .error
        .as_deref(),
        Some("internet:unknown_pending")
    );
}

#[test]
fn pending_commands_map_errors_and_bad_payloads_exactly() {
    let mut p = Phone::new(Some(CLOCK));
    p.start("Maya");
    let key = Identity::generate().unwrap().public_key().to_string();
    // Network off is checked before host use.
    let mut stopped = Bridge::default();
    let dir = TempDir::new();
    for op in [
        "internet_pending_outgoing",
        "internet_pending_finish",
        "internet_pending_cancel",
    ] {
        let payload = if op == "internet_pending_outgoing" {
            json!({})
        } else {
            json!({"public_key":key})
        };
        let r = stopped.dispatch(&dir.0, op, &payload.to_string()).unwrap();
        assert_eq!(r.error.as_deref(), Some("internet:not_running"), "{op}");
    }
    // Network on, Internet off: outgoing works with empty rows; finish/cancel are not_on.
    assert_eq!(
        p.ok("internet_pending_outgoing", json!({})),
        json!({"pending":[],"ready":[],"finishing":[]})
    );
    for op in ["internet_pending_finish", "internet_pending_cancel"] {
        let r =
            p.b.dispatch(&p.dir, op, &json!({"public_key":key}).to_string())
                .unwrap();
        assert_eq!(r.error.as_deref(), Some("internet:not_on"), "{op}");
    }
    // Bad payloads: wrong type, missing key, unknown field, invalid key, non-object.
    for op in [
        "internet_pending_outgoing",
        "internet_pending_finish",
        "internet_pending_cancel",
    ] {
        let bads = if op == "internet_pending_outgoing" {
            vec![json!({"unknown":true}), json!([]), json!("x")]
        } else {
            vec![
                json!({}),
                json!({"public_key":"a".repeat(128)}),
                json!({"public_key":"A".repeat(128)}),
                json!({"public_key":7}),
                json!({"public_key":key,"unknown":true}),
                json!([]),
            ]
        };
        for bad in bads {
            let r = p.b.dispatch(&p.dir, op, &bad.to_string()).unwrap();
            assert_eq!(
                r.error.as_deref(),
                Some("internet:bad_payload"),
                "{op} {bad}"
            );
        }
    }
    // Error tokens: unknown tokens become failed, store_unavailable becomes not_on.
    assert_eq!(
        internet::pending_error_for_test("internet_pending_outgoing", "weird"),
        "failed"
    );
    assert_eq!(
        internet::pending_error_for_test("internet_pending_finish", "store_unavailable"),
        "store_unavailable"
    );
    assert_eq!(
        internet::pending_error_for_test("internet_pending_cancel", "store_unavailable"),
        "store_unavailable"
    );
    assert_eq!(
        internet::pending_error_for_test("internet_pending_finish", "secret_token"),
        "failed"
    );
    assert_eq!(
        internet::pending_error_for_test("internet_pending_cancel", "not_cancellable"),
        "not_cancellable"
    );
    assert_eq!(
        internet::pending_error_for_test("internet_pending_finish", "blocked_or_conflict"),
        "blocked_or_conflict"
    );
    assert_eq!(
        internet::pending_error_for_test("internet_pending_finish", "too_many_contacts"),
        "too_many_contacts"
    );
}

// ---- pair_scan -------------------------------------------------------------

#[test]
fn pair_scan_routes_camera_and_paste_by_source() {
    let mut p = Phone::new(Some(CLOCK));
    let blocked = Identity::generate().unwrap();
    p.ok(
        "contact_block",
        json!({"contact": blocked.id().to_string()}),
    );
    p.start("Maya");
    // Nearby code: camera starts PWP1, paste refuses scan_in_person.
    let other = Identity::generate().unwrap();
    let nearby = nearby_text(&other, "Ravi", [1; 32]);
    let paste = p.err("pair_scan", json!({"text":nearby,"source":"paste"}));
    assert_eq!(paste, "scan_in_person");
    let started = p.ok(
        "pair_scan",
        json!({"text":nearby,"source":"camera","also_internet":true}),
    );
    assert_eq!(started["kind"], "pairing");
    assert_eq!(started["format"], "nearby_invite");
    assert_eq!(started["contact"], other.id().to_string());
    assert_eq!(started["public_key"], other.public_key().to_string());
    assert_eq!(started["name"], "Ravi");
    assert_eq!(started["outgoing"]["state"], "checking");
    assert_eq!(started["outgoing"]["also_internet"], true);
    assert!(started["outgoing"]["match_code"].is_null());
    assert!(started["outgoing"]["digits_visible"] == false);
    // Cancel the outgoing scan.
    let cancelled = p.ok("pair_cancel", json!({"invite_id": started["invite_id"]}));
    assert_eq!(cancelled["cancelled"], "outgoing");
    assert!(cancelled["count"].as_u64().unwrap() >= 1);

    // Tri-state also_internet: omitted/null on a new contact means off; explicit true is on.
    let other2 = Identity::generate().unwrap();
    let nearby2 = nearby_text(&other2, "Ravi", [3; 32]);
    let omitted = p.ok("pair_scan", json!({"text":nearby2,"source":"camera"}));
    assert_eq!(omitted["outgoing"]["also_internet"], false);
    p.ok("pair_cancel", json!({"invite_id": omitted["invite_id"]}));
    let other3 = Identity::generate().unwrap();
    let nearby3 = nearby_text(&other3, "Ravi", [4; 32]);
    let null_choice = p.ok(
        "pair_scan",
        json!({"text":nearby3,"source":"camera","also_internet":null}),
    );
    assert_eq!(null_choice["outgoing"]["also_internet"], false);
    p.ok(
        "pair_cancel",
        json!({"invite_id": null_choice["invite_id"]}),
    );
    // A repair/re-scan of an already saved contact accepts the switch left out.
    let saved = Identity::generate().unwrap();
    p.ok(
        "request",
        json!({"command":"add_contact","public_key":saved.public_key().to_string()}),
    );
    let saved_code = nearby_text(&saved, "Ravi", [5; 32]);
    let repair = p.ok(
        "pair_scan",
        json!({"text":saved_code,"source":"camera","also_internet":null}),
    );
    assert_eq!(repair["outgoing"]["also_internet"], false);
    p.ok("pair_cancel", json!({"invite_id": repair["invite_id"]}));

    // Internet invite: paste classifies it and starts nothing; camera starts PWP1.
    let remote = Identity::generate().unwrap();
    let (link, seed) = internet_token(&remote, "Ravi", [2; 32], true);
    let pasted = p.ok("pair_scan", json!({"text":link,"source":"paste"}));
    assert_eq!(pasted["kind"], "internet_invite");
    assert_eq!(pasted["invite_id"], hex_id(&seed));
    assert_eq!(pasted["contact"], remote.id().to_string());
    assert_eq!(pasted["public_key"], remote.public_key().to_string());
    assert_eq!(pasted["name"], "Ravi");
    assert!(pasted["relays"].is_array());
    assert!(pasted["expires"].is_u64());
    let status = p.ok("pair_status", json!({}));
    assert!(status["outgoing"].is_null());

    let started = p.ok("pair_scan", json!({"text":link,"source":"camera"}));
    assert_eq!(started["kind"], "pairing");
    assert_eq!(started["format"], "internet_invite");
    p.ok("pair_cancel", json!({"invite_id": started["invite_id"]}));

    // Legacy internet invite without secret: classified for both sources.
    let (legacy_link, legacy_seed) = internet_token(&remote, "Ravi", [3; 32], false);
    for source in ["camera", "paste"] {
        let result = p.ok("pair_scan", json!({"text":legacy_link,"source":source}));
        assert_eq!(result["kind"], "legacy_internet_invite");
        assert_eq!(result["invite_id"], hex_id(&legacy_seed));
        assert_eq!(result["contact"], remote.id().to_string());
        assert_eq!(result["name"], "Ravi");
    }

    // Legacy contact card.
    let card = pathweft_core::ContactCard::new(remote.public_key(), Some("Ravi".into()))
        .unwrap()
        .to_string();
    for source in ["camera", "paste"] {
        let result = p.ok("pair_scan", json!({"text":card,"source":source}));
        assert_eq!(result["kind"], "legacy_card");
        assert_eq!(result["contact"], remote.id().to_string());
        assert_eq!(result["public_key"], remote.public_key().to_string());
        assert_eq!(result["name"], "Ravi");
    }

    // Own code, blocked person and damaged code.
    let own = storage::load_identity(&p.dir.join("identity.key")).unwrap();
    let own_nearby = nearby_text(&own, "Maya", [4; 32]);
    assert_eq!(
        p.err("pair_scan", json!({"text":own_nearby,"source":"camera"})),
        "self"
    );
    let blocked_nearby = nearby_text(&blocked, "Bob", [5; 32]);
    assert_eq!(
        p.err(
            "pair_scan",
            json!({"text":blocked_nearby,"source":"camera"})
        ),
        "blocked"
    );
    let secret_text = "https://pathweft.com/i#n=SECRETNAME&i=SECRETTOKEN";
    let error = p.err("pair_scan", json!({"text":secret_text,"source":"camera"}));
    assert_eq!(error, "bad_invite");
    assert!(!error.contains("SECRET"));

    // Bad payload shapes.
    for bad in [
        json!({"text":nearby}),
        json!({"text":nearby,"source":"other"}),
        json!({"text":nearby,"source":"camera","also_internet":"yes"}),
        json!({"text":nearby,"source":"camera","unknown":true}),
        json!({"text":7,"source":"camera"}),
        json!({}),
    ] {
        assert_eq!(p.err("pair_scan", bad), "bad_payload");
    }
    let huge = format!(
        "{{\"text\":\"{}\",\"source\":\"camera\"}}",
        "a".repeat(130 * 1024)
    );
    let r = p.b.dispatch(&p.dir, "pair_scan", &huge).unwrap();
    assert_eq!(r.error.as_deref(), Some("too_large"));
}

// ---- pair_status -----------------------------------------------------------

#[test]
fn pair_status_reports_qr_rows_and_optional_qr_visible() {
    let mut p = Phone::new(Some(CLOCK));
    p.start("Maya");
    let created = p.ok("pair_qr_create", json!({}));
    let status = p.ok("pair_status", json!({}));
    assert_eq!(status["qr"]["invite_id"], created["invite_id"]);
    assert!(status["qr"]["qr"].as_array().is_some_and(|q| !q.is_empty()));
    assert_eq!(status["refresh"], false);
    assert!(status["incoming"].is_null());
    assert!(status["outgoing"].is_null());
    assert_eq!(status["completed"], json!([]));
    assert_eq!(status["finishing"], json!([]));
    assert_eq!(status["one_sided"], json!([]));
    assert_eq!(status["finishing_internet"], json!([]));
    assert!(status["collisions"].is_u64());
    let visible = p.ok("pair_status", json!({"qr_visible":true}));
    assert_eq!(visible["qr"]["invite_id"], created["invite_id"]);
    for bad in [
        json!({"qr_visible":"yes"}),
        json!({"qr_visible":null}),
        json!({"qr_visible":true,"unknown":1}),
        json!([]),
    ] {
        assert_eq!(p.err("pair_status", bad), "bad_payload");
    }
}

// ---- pair_decide -----------------------------------------------------------

#[test]
fn pair_decide_validates_payload_and_reports_no_session() {
    let mut p = Phone::new(Some(CLOCK));
    p.start("Maya");
    let sid = "a".repeat(128);
    let error = p.err(
        "pair_decide",
        json!({"session_id":sid,"digits":"482 917","also_internet":false}),
    );
    assert_eq!(error, "no_session");
    assert!(!error.contains("482"));
    assert!(!error.contains(&sid));
    // Tri-state: omitted and null (switch not shown) are valid payloads.
    for omitted in [
        json!({"session_id":sid,"digits":"482917"}),
        json!({"session_id":sid,"digits":"482917","also_internet":null}),
    ] {
        assert_eq!(p.err("pair_decide", omitted), "no_session");
    }
    for bad in [
        json!({"session_id":sid,"digits":"482917","also_internet":"yes"}),
        json!({"session_id":"a".repeat(127),"digits":"482917","also_internet":false}),
        json!({"session_id":"A".repeat(128),"digits":"482917","also_internet":false}),
        json!({"session_id":sid,"digits":"48291","also_internet":false}),
        json!({"session_id":sid,"digits":"48291x","also_internet":false}),
        json!({"session_id":sid,"digits":"482 917","also_internet":false,"name":null}),
        json!({"session_id":sid,"digits":"482 917","also_internet":false,"name":7}),
        json!({"session_id":sid,"digits":"482 917","also_internet":false,"unknown":true}),
        json!({"session_id":sid,"digits":"482 917","also_internet":7}),
        json!({}),
    ] {
        assert_eq!(p.err("pair_decide", bad), "bad_payload");
    }
    // A parsed local name is accepted by the payload parser (still no_session).
    assert_eq!(
        p.err(
            "pair_decide",
            json!({"session_id":sid,"digits":"482917","also_internet":true,"name":"Maya"})
        ),
        "no_session"
    );
}

// ---- pair_cancel -----------------------------------------------------------

#[test]
fn pair_cancel_requires_exactly_one_target_and_closes_qr() {
    let mut p = Phone::new(Some(CLOCK));
    p.start("Maya");
    let created = p.ok("pair_qr_create", json!({}));
    let id = created["invite_id"].as_str().unwrap().to_owned();
    assert_eq!(
        p.ok("pair_cancel", json!({"invite_id":id}))["cancelled"],
        Value::Null
    );
    let closed = p.ok("pair_cancel", json!({"qr":true}));
    assert_eq!(closed["cancelled"], "qr_closed");
    assert_eq!(closed["invite_id"], created["invite_id"]);
    let status = p.ok("pair_status", json!({}));
    assert!(status["qr"].is_null() || status["qr"]["foreground"] == false);
    // No match is still a successful null outcome.
    let none = p.ok("pair_cancel", json!({"session_id":"b".repeat(128)}));
    assert_eq!(none["cancelled"], Value::Null);
    for bad in [
        json!({}),
        json!({"qr":false}),
        json!({"session_id":"b".repeat(128),"invite_id":id}),
        json!({"qr":true,"invite_id":id}),
        json!({"session_id":"b".repeat(128),"qr":true}),
        json!({"session_id":"b".repeat(127)}),
        json!({"session_id":"B".repeat(128)}),
        json!({"invite_id":"b".repeat(63)}),
        json!({"invite_id":"B".repeat(64)}),
        json!({"session_id":7}),
        json!({"invite_id":id,"unknown":true}),
    ] {
        assert_eq!(p.err("pair_cancel", bad), "bad_payload");
    }
}

// ---- pair_saved ------------------------------------------------------------

#[test]
fn pair_saved_accepts_unknown_valid_key_and_validates_payload() {
    let mut p = Phone::new(Some(CLOCK));
    p.start("Maya");
    let key = Identity::generate().unwrap().public_key().to_string();
    assert_eq!(
        p.ok("pair_saved", json!({"public_key":key})),
        json!({"saved":true})
    );
    assert_eq!(
        p.ok("pair_saved", json!({"public_key":key})),
        json!({"saved":true})
    );
    for bad in [
        json!({}),
        json!({"public_key":"a".repeat(127)}),
        json!({"public_key":"A".repeat(128)}),
        json!({"public_key":7}),
        json!({"public_key":key,"unknown":true}),
    ] {
        assert_eq!(p.err("pair_saved", bad), "bad_payload");
    }
}

// ---- Refresh, backoff, close and revoke ------------------------------------

#[test]
fn refresh_replaces_nearby_code_revokes_old_and_backs_off_with_fake_clock() {
    let lab = Lab::new();
    let mut p = Phone::online(&lab, "Maya", CLOCK);
    let first = p.ok("pair_qr_create", json!({}));
    let first_id = first["invite_id"].as_str().unwrap().to_owned();
    assert_eq!(first["kind"], "on_screen");
    assert!(p.store_invite_ids().contains(&first_id));

    // A refresh replaces the code, revokes the old invite and returns refresh:false.
    let mut status = p.ok("pair_status", json!({}));
    status["refresh"] = json!(true);
    crate::pair::replace_refreshed_code(&mut p.b, &p.dir, &mut status, CLOCK).unwrap();
    assert_eq!(status["refresh"], false);
    let second_id = status["qr"]["invite_id"].as_str().unwrap().to_owned();
    assert_ne!(second_id, first_id);
    assert_eq!(status["qr"]["kind"], "on_screen");
    assert!(status["qr"]["qr"].as_array().is_some_and(|q| !q.is_empty()));
    let stored = p.store_invite_ids();
    assert!(stored.contains(&first_id), "{stored:?}");
    assert!(p.invite_closed(&first_id));
    assert!(stored.contains(&second_id), "{stored:?}");
    assert!(!p.invite_closed(&second_id));
    assert_eq!(
        hex_id(&p.b.host.as_ref().unwrap().pair.active_internet().unwrap()),
        second_id
    );

    // Never replace while a local incoming session is active on the code.
    let mut busy = p.ok("pair_status", json!({}));
    busy["refresh"] = json!(true);
    busy["incoming"] = json!({"session_id":"c".repeat(128)});
    crate::pair::replace_refreshed_code(&mut p.b, &p.dir, &mut busy, CLOCK).unwrap();
    assert_eq!(busy["refresh"], true);
    assert_eq!(busy["qr"]["invite_id"], json!(second_id));
    assert_eq!(p.store_invite_ids(), stored);
    assert_eq!(
        hex_id(&p.b.host.as_ref().unwrap().pair.active_internet().unwrap()),
        second_id
    );

    // A new pair_qr_create replaces and revokes the old on-screen tap too.
    let third = p.ok("pair_qr_create", json!({}));
    let third_id = third["invite_id"].as_str().unwrap().to_owned();
    assert_ne!(third_id, second_id);
    let stored = p.store_invite_ids();
    assert!(stored.contains(&second_id));
    assert!(p.invite_closed(&second_id));
    assert!(stored.contains(&third_id));
    assert!(!p.invite_closed(&third_id));

    // Simulate creation failures with the internet auth directory read-only, active cleared.
    p.b.host
        .as_mut()
        .unwrap()
        .pair
        .set_active(None, None)
        .unwrap();
    let own_id = p.own["id"].as_str().unwrap().to_owned();
    let auth_dir = p.dir.join("internet/auth").join(own_id);
    struct ModeRestore(PathBuf);
    impl Drop for ModeRestore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }
    fs::set_permissions(&auth_dir, fs::Permissions::from_mode(0o500)).unwrap();
    let guard = ModeRestore(auth_dir.clone());
    let mut status = p.ok("pair_status", json!({}));
    status["refresh"] = json!(true);
    crate::pair::replace_refreshed_code(&mut p.b, &p.dir, &mut status, CLOCK).unwrap();
    assert_eq!(status["refresh"], true);
    let tracker = &p.b.host.as_ref().unwrap().pair;
    assert_eq!(tracker.refresh_failures(), 1);
    assert_eq!(tracker.next_refresh_at_ms(), CLOCK + 30_000);

    // Before 30 s: no new try, no extra failure.
    p.b.pair_clock_ms = Some(CLOCK + 29_999);
    status["refresh"] = json!(true);
    crate::pair::replace_refreshed_code(&mut p.b, &p.dir, &mut status, CLOCK + 29_999).unwrap();
    let tracker = &p.b.host.as_ref().unwrap().pair;
    assert_eq!(tracker.refresh_failures(), 1);

    // 30 s, 60 s, 120 s, 240 s, 480 s, 600 s and capped at 600 s.
    let mut at = CLOCK + 30_000;
    let expected = [60_000u64, 120_000, 240_000, 480_000, 600_000, 600_000];
    for (index, delay) in expected.iter().enumerate() {
        p.b.pair_clock_ms = Some(at);
        status["refresh"] = json!(true);
        crate::pair::replace_refreshed_code(&mut p.b, &p.dir, &mut status, at).unwrap();
        let tracker = &p.b.host.as_ref().unwrap().pair;
        assert_eq!(tracker.refresh_failures(), (index + 2) as u32);
        assert_eq!(tracker.next_refresh_at_ms(), at + delay);
        at += delay;
    }
    drop(guard);
    fs::set_permissions(&auth_dir, fs::Permissions::from_mode(0o700)).unwrap();

    // A successful attempt resets the backoff and returns a fresh internet code.
    p.b.pair_clock_ms = Some(at);
    status["refresh"] = json!(true);
    crate::pair::replace_refreshed_code(&mut p.b, &p.dir, &mut status, at).unwrap();
    assert_eq!(status["refresh"], false);
    let tracker = &p.b.host.as_ref().unwrap().pair;
    assert_eq!(tracker.refresh_failures(), 0);
    assert_eq!(tracker.next_refresh_at_ms(), 0);
    let final_id = status["qr"]["invite_id"].as_str().unwrap().to_owned();
    assert!(p.store_invite_ids().contains(&final_id));
}

#[test]
fn closing_on_screen_internet_code_revokes_after_fifteen_minutes() {
    let lab = Lab::new();
    let mut p = Phone::online(&lab, "Maya", CLOCK);
    let created = p.ok("pair_qr_create", json!({}));
    let id = created["invite_id"].as_str().unwrap().to_owned();
    assert!(p.store_invite_ids().contains(&id));
    let closed = p.ok("pair_cancel", json!({"qr":true}));
    assert_eq!(closed["cancelled"], "qr_closed");
    assert_eq!(closed["invite_id"], created["invite_id"]);
    // Still inside the 60 s grace and 15-minute relay window.
    p.b.pair_clock_ms = Some(CLOCK + 899_999);
    let status = p.ok("pair_status", json!({}));
    assert!(status["qr"].is_null() || status["qr"]["foreground"] == false);
    assert!(p.store_invite_ids().contains(&id));
    assert!(!p.invite_closed(&id));
    p.b.pair_clock_ms = Some(CLOCK + 900_000);
    p.ok("pair_status", json!({}));
    assert!(p.store_invite_ids().contains(&id));
    assert!(p.invite_closed(&id));
    assert!(p.b.host.as_ref().unwrap().pair.active_internet().is_none());
}

#[test]
fn restart_treats_open_on_screen_code_as_closed_and_revokes_after_window() {
    let lab = Lab::new();
    let mut p = Phone::online(&lab, "Maya", CLOCK);
    let created = p.ok("pair_qr_create", json!({}));
    let id = created["invite_id"].as_str().unwrap().to_owned();
    p.stop();
    let dir = p.dir.clone();
    // Keep the directory for the restarted bridge.
    let mut restarted = Bridge {
        pair_clock_ms: Some(CLOCK + 100_000),
        ..Bridge::default()
    };
    let r = restarted
        .dispatch(
            &dir,
            "start",
            &json!({"listen":"127.0.0.1:0","discovery":false,"name":"Maya"}).to_string(),
        )
        .unwrap();
    assert!(r.ok, "restart failed");
    let at = real_now();
    let host = restarted.host.as_ref().unwrap();
    let internet = host.internet.as_ref().unwrap();
    let ids: Vec<String> = host
        .runtime
        .block_on(internet.store.invites(at))
        .unwrap()
        .into_iter()
        .map(|i| hex_id(&i.id))
        .collect();
    assert!(ids.contains(&id));
    let status = |b: &mut Bridge, ms: u64| {
        b.pair_clock_ms = Some(ms);
        let r = b.dispatch(&dir, "pair_status", "{}").unwrap();
        assert!(r.ok, "pair_status failed: {:?}", r.error);
        r.result.unwrap()
    };
    status(&mut restarted, CLOCK + 100_000 + 899_999);
    let ids: Vec<String> = restarted
        .host
        .as_ref()
        .unwrap()
        .runtime
        .block_on(
            restarted
                .host
                .as_ref()
                .unwrap()
                .internet
                .as_ref()
                .unwrap()
                .store
                .invites(at),
        )
        .unwrap()
        .into_iter()
        .map(|i| hex_id(&i.id))
        .collect();
    assert!(ids.contains(&id));
    status(&mut restarted, CLOCK + 100_000 + 900_000);
    let ids: Vec<String> = restarted
        .host
        .as_ref()
        .unwrap()
        .runtime
        .block_on(
            restarted
                .host
                .as_ref()
                .unwrap()
                .internet
                .as_ref()
                .unwrap()
                .store
                .invites(at),
        )
        .unwrap()
        .into_iter()
        .map(|i| hex_id(&i.id))
        .collect();
    assert!(ids.contains(&id));
    let own = restarted.host.as_ref().unwrap().node.status()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let auth = fs::read(dir.join("internet/auth").join(own).join("authorization")).unwrap();
    let value: Value = serde_json::from_slice(&auth).unwrap();
    assert!(value["invites"].as_array().unwrap().iter().any(|row| {
        row["id"].as_array().is_some_and(|bytes| {
            bytes
                .iter()
                .filter_map(Value::as_u64)
                .fold(String::new(), |mut out, b| {
                    use std::fmt::Write;
                    let _ = write!(out, "{b:02x}");
                    out
                })
                == id
        }) && row["closed"] == true
    }));
    let _ = restarted.dispatch(&dir, "stop", "{}");
    // Prevent Phone's Drop from deleting the directory twice / stopping an already stopped bridge.
    p.started = false;
}

// ---- End-to-end local pairing over an adapter pipe -------------------------

struct PipeGuard {
    a: std::os::unix::net::UnixStream,
    b: std::os::unix::net::UnixStream,
    handles: Vec<std::thread::JoinHandle<()>>,
}
impl Drop for PipeGuard {
    fn drop(&mut self) {
        let _ = self.a.shutdown(std::net::Shutdown::Both);
        let _ = self.b.shutdown(std::net::Shutdown::Both);
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}
fn attach_header(stream: &mut std::os::unix::net::UnixStream, header: Value) {
    use std::io::Write;
    let bytes = serde_json::to_vec(&header).unwrap();
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&bytes).unwrap();
    stream.flush().unwrap();
}
fn local_pipe(sock_a: &Path, sock_b: &Path) -> PipeGuard {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    let mut ua = UnixStream::connect(sock_a).unwrap();
    attach_header(
        &mut ua,
        json!({"adapter": 1, "role": "initiator", "kind": "ble", "slot": "127.0.0.1:47411"}),
    );
    let mut ub = UnixStream::connect(sock_b).unwrap();
    attach_header(
        &mut ub,
        json!({"adapter": 1, "role": "responder", "kind": "ble", "slot": "127.0.0.1:47412"}),
    );
    let close_a = ua.try_clone().unwrap();
    let close_b = ub.try_clone().unwrap();
    let mut ra = ua.try_clone().unwrap();
    let mut wb = ub.try_clone().unwrap();
    let mut rb = ub;
    let mut wa = ua;
    let t1 = std::thread::spawn(move || {
        let mut buf = [0_u8; 4096];
        while let Ok(n) = ra.read(&mut buf) {
            if n == 0 || wb.write_all(&buf[..n]).is_err() || wb.flush().is_err() {
                break;
            }
        }
        let _ = wb.shutdown(std::net::Shutdown::Write);
    });
    let t2 = std::thread::spawn(move || {
        let mut buf = [0_u8; 4096];
        while let Ok(n) = rb.read(&mut buf) {
            if n == 0 || wa.write_all(&buf[..n]).is_err() || wa.flush().is_err() {
                break;
            }
        }
        let _ = wa.shutdown(std::net::Shutdown::Write);
    });
    PipeGuard {
        a: close_a,
        b: close_b,
        handles: vec![t1, t2],
    }
}

#[test]
fn two_phones_pair_over_a_local_link_with_typed_digits_and_cancel_incoming() {
    let mut a = Phone::new(Some(CLOCK));
    let mut b = Phone::new(Some(CLOCK));
    let a_key = a.own["public_key"].as_str().unwrap().to_owned();
    let b_key = b.own["public_key"].as_str().unwrap().to_owned();
    let a_id = a.own["id"].as_str().unwrap().to_owned();
    let b_id = b.own["id"].as_str().unwrap().to_owned();
    a.start_with(json!({
        "name":"Alice","listen":"127.0.0.1:0","protected_links":true,"discovery":true,
        "forward_secrecy":false
    }));
    b.start_with(json!({
        "name":"Bob","listen":"127.0.0.1:0","protected_links":true,"discovery":true,
        "forward_secrecy":false
    }));
    let _pipe = local_pipe(
        &a.dir.join(ADAPTER_SOCKET_FILE),
        &b.dir.join(ADAPTER_SOCKET_FILE),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let sa = a.status();
        let sb = b.status();
        if sa["adapter_links"] == 1
            && sb["adapter_links"] == 1
            && sa["discovery"]["neighbours"] == 1
            && sb["discovery"]["neighbours"] == 1
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "links timed out: a={} b={}",
            sa["discovery"],
            sb["discovery"]
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    let qr = b.ok("pair_qr_create", json!({}));
    let scanned = a.ok(
        "pair_scan",
        json!({"text":qr["text"],"source":"camera","also_internet":false}),
    );
    assert_eq!(scanned["outgoing"]["state"], "checking");
    assert!(scanned["outgoing"]["match_code"].is_null());
    let mut incoming = Value::Null;
    wait_for("first incoming session", || {
        incoming = b.ok("pair_status", json!({}));
        !incoming["incoming"].is_null()
    });
    let session_id = incoming["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let code = incoming["incoming"]["code"].as_str().unwrap().to_owned();
    assert_eq!(code.replace(' ', "").len(), 30);

    let mut outgoing = Value::Null;
    wait_for("challenged outgoing with match code", || {
        outgoing = a.ok("pair_status", json!({}));
        outgoing["outgoing"]["state"] == "challenged"
            && !outgoing["outgoing"]["match_code"].is_null()
    });
    let match_code = outgoing["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(match_code.len(), 7);
    assert_eq!(outgoing["outgoing"]["session_id"], session_id);
    assert_eq!(outgoing["outgoing"]["contact"], b_id);

    let wrong = format!(
        "{:06}",
        (match_code.replace(' ', "").parse::<u32>().unwrap() + 1) % 1_000_000
    );
    assert_eq!(
        b.err(
            "pair_decide",
            json!({"session_id":session_id,"digits":wrong,"also_internet":false})
        ),
        "wrong_digits"
    );
    let decided = b.ok(
        "pair_decide",
        json!({"session_id":session_id,"digits":match_code,"also_internet":false,"name":"Alice"}),
    );
    assert_eq!(decided["approved"], true);
    assert_eq!(decided["finishing"], true);
    assert_eq!(decided["contact"], a_id);
    assert_eq!(decided["public_key"], a_key);
    assert_eq!(decided["also_internet"], false);

    wait_for("A completed row", || {
        let status = a.ok("pair_status", json!({}));
        status["completed"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["public_key"] == b_key))
    });
    let completed = a.ok("pair_status", json!({}));
    let row = completed["completed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["public_key"] == b_key)
        .unwrap()
        .clone();
    assert_eq!(row["state"], "completed");
    assert_eq!(row["contact"], b_id);
    assert_eq!(row["contact_saved"], false);
    assert_eq!(row["match_code"], Value::Null);
    a.ok("pair_saved", json!({"public_key":b_key}));
    wait_for("A completed row saved away", || {
        let status = a.ok("pair_status", json!({}));
        status["completed"].as_array().unwrap().is_empty()
    });

    // A fresh pair can decline an incoming challenge with the exact session_id.
    let mut c = Phone::new(Some(CLOCK));
    let mut d = Phone::new(Some(CLOCK));
    c.start_with(json!({
        "name":"Cara","listen":"127.0.0.1:0","protected_links":true,"discovery":true,
        "forward_secrecy":false
    }));
    d.start_with(json!({
        "name":"Dana","listen":"127.0.0.1:0","protected_links":true,"discovery":true,
        "forward_secrecy":false
    }));
    let _pipe2 = local_pipe(
        &c.dir.join(ADAPTER_SOCKET_FILE),
        &d.dir.join(ADAPTER_SOCKET_FILE),
    );
    wait_for("second pair links", || {
        c.status()["adapter_links"] == 1
            && d.status()["adapter_links"] == 1
            && c.status()["discovery"]["neighbours"] == 1
            && d.status()["discovery"]["neighbours"] == 1
    });
    let qr = d.ok("pair_qr_create", json!({}));
    let scanned = c.ok(
        "pair_scan",
        json!({"text":qr["text"],"source":"camera","also_internet":false}),
    );
    let invite_id = scanned["invite_id"].as_str().unwrap().to_owned();
    let mut incoming = Value::Null;
    wait_for("second incoming session", || {
        incoming = d.ok("pair_status", json!({}));
        !incoming["incoming"].is_null()
    });
    let session_id = incoming["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let declined = d.ok("pair_cancel", json!({"session_id":session_id}));
    assert_eq!(declined["cancelled"], "incoming");
    let cancelled = c.ok("pair_cancel", json!({"invite_id":invite_id}));
    assert_eq!(cancelled["cancelled"], "outgoing");
    assert_eq!(
        d.err(
            "pair_decide",
            json!({"session_id":session_id,"digits":"000000","also_internet":false})
        ),
        "no_session"
    );
}

#[test]
fn end_to_end_in_person_bridge_flow_matches_pair_contract() {
    let lab = Lab::new();
    let mut maya = Phone::online_with(&lab, "Maya", CLOCK, true);
    let mut ravi = Phone::online_with(&lab, "Ravi", CLOCK, true);
    let maya_key = maya.own["public_key"].as_str().unwrap().to_owned();
    let maya_id = maya.own["id"].as_str().unwrap().to_owned();
    let ravi_key = ravi.own["public_key"].as_str().unwrap().to_owned();
    let ravi_id = ravi.own["id"].as_str().unwrap().to_owned();
    maya.ok("events", json!({}));
    ravi.ok("events", json!({}));
    let _pipe = local_pipe(
        &maya.dir.join(ADAPTER_SOCKET_FILE),
        &ravi.dir.join(ADAPTER_SOCKET_FILE),
    );
    wait_for_secs("local adapter link for in-person pairing", 20, || {
        maya.status()["adapter_links"] == 1
            && ravi.status()["adapter_links"] == 1
            && maya.status()["discovery"]["neighbours"] == 1
            && ravi.status()["discovery"]["neighbours"] == 1
    });

    let qr = maya.ok("pair_qr_create", json!({}));
    check_pair_qr(&qr, false, "pair_qr_create");
    assert_eq!(need_str(&qr, "kind", "pair_qr_create"), "on_screen");
    assert!(!need_bool(&qr, "refresh", "pair_qr_create"));
    assert_eq!(need_str(&qr, "name", "pair_qr_create"), "Maya");
    let qr_text = need_str(&qr, "text", "pair_qr_create").to_owned();
    assert!(qr_text.starts_with("https://pathweft.com/i#"), "{qr_text}");
    let maya_status = maya.ok("pair_status", json!({"qr_visible": true}));
    check_pair_status(&maya_status, "maya status after qr_create");
    check_pair_qr(&maya_status["qr"], true, "maya status qr");
    assert_eq!(maya_status["qr"]["invite_id"], qr["invite_id"]);
    assert!(maya_status["qr"]["foreground"] == true);
    assert!(maya_status["qr"]["accepting"] == true);

    let scanned = ravi.ok(
        "pair_scan",
        json!({"text":qr_text,"source":"camera","also_internet":true}),
    );
    check_scan_pairing(&scanned, "internet_invite", "ravi pair_scan");
    assert_eq!(scanned["invite_id"], qr["invite_id"]);
    assert_eq!(scanned["contact"], maya_id);
    assert_eq!(scanned["public_key"], maya_key);
    assert_eq!(scanned["name"], "Maya");

    let mut incoming = Value::Null;
    wait_for_secs("Maya incoming session", 20, || {
        let st = maya.ok("pair_status", json!({}));
        if !st["incoming"].is_null() {
            incoming = st;
            true
        } else {
            false
        }
    });
    check_pair_status(&incoming, "maya status with incoming");
    check_pair_incoming(&incoming["incoming"], "maya incoming");
    let session_id = incoming["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let code30 = incoming["incoming"]["code"].as_str().unwrap().to_owned();
    assert_eq!(code30.replace(' ', "").len(), 30);

    let mut outgoing = Value::Null;
    wait_for_secs("Ravi challenged outgoing row", 20, || {
        let st = ravi.ok("pair_status", json!({}));
        if st["outgoing"]["state"] == "challenged" && !st["outgoing"]["match_code"].is_null() {
            outgoing = st;
            true
        } else {
            false
        }
    });
    check_pair_status(&outgoing, "ravi status challenged");
    let out = check_pair_outgoing(&outgoing["outgoing"], "challenged", "ravi outgoing");
    assert_eq!(out["session_id"], session_id);
    assert_eq!(out["contact"], maya_id);
    assert_eq!(out["public_key"], maya_key);
    assert_eq!(out["name"], "Maya");
    assert_eq!(out["code"], code30);
    assert!(out["also_internet"] == true);
    let match_code = out["match_code"].as_str().unwrap().to_owned();
    let typed = match_code.replace(' ', "");

    let wrong = format!("{:06}", (typed.parse::<u32>().unwrap() + 1) % 1_000_000);
    let wrong_reply = maya
        .b
        .dispatch(
            &maya.dir,
            "pair_decide",
            &json!({"session_id":session_id,"digits":wrong,"also_internet":true}).to_string(),
        )
        .unwrap();
    assert_eq!(wrong_reply.error.as_deref(), Some("wrong_digits"));
    let decided = maya.ok(
        "pair_decide",
        json!({"session_id":session_id,"digits":match_code,"also_internet":true,"name":"Ravi"}),
    );
    assert_eq!(
        decided,
        json!({
            "approved": true,
            "finishing": true,
            "contact": ravi_id,
            "public_key": ravi_key,
            "also_internet": true,
        })
    );

    assert_eq!(
        maya.ok("pair_saved", json!({"public_key":ravi_key})),
        json!({"saved":true})
    );
    let mut maya_finishing = Value::Null;
    wait_for_secs("Maya finishing row", 5, || {
        let st = maya.ok("pair_status", json!({"qr_visible": true}));
        if !st["finishing"].as_array().unwrap().is_empty() {
            maya_finishing = st;
            true
        } else {
            false
        }
    });
    check_pair_status(&maya_finishing, "maya status finishing");
    check_pair_finishing(&maya_finishing["finishing"][0], "maya finishing row");
    assert_eq!(maya_finishing["finishing"][0]["contact"], ravi_id);
    assert_eq!(maya_finishing["finishing"][0]["public_key"], ravi_key);
    assert_eq!(maya_finishing["finishing"][0]["name"], "Ravi");

    let mut ravi_completed = Value::Null;
    wait_for_secs("Ravi completed row", 20, || {
        let st = ravi.ok("pair_status", json!({}));
        if st["completed"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
        {
            ravi_completed = st;
            true
        } else {
            false
        }
    });
    check_pair_status(&ravi_completed, "ravi status completed");
    let completed = check_pair_outgoing(
        &ravi_completed["completed"][0],
        "completed",
        "ravi completed",
    );
    assert_eq!(completed["contact"], maya_id);
    assert_eq!(completed["public_key"], maya_key);
    assert_eq!(completed["name"], "Maya");
    assert_eq!(completed["contact_saved"], false);
    assert_eq!(
        ravi.ok("pair_saved", json!({"public_key":maya_key})),
        json!({"saved":true})
    );
    wait_for_secs("Ravi completed row removed after pair_saved", 5, || {
        ravi.ok("pair_status", json!({}))["completed"]
            .as_array()
            .is_some_and(|rows| rows.is_empty())
    });

    wait_for_secs("Maya finishing cleared", 20, || {
        maya.ok("pair_status", json!({"qr_visible": true}))["finishing"]
            .as_array()
            .is_some_and(|rows| rows.is_empty())
    });

    let ravi_events = wire_events(&mut ravi);
    let ravi_done = find_event(&ravi_events, "pair_completed", "kind", "local");
    assert_eq!(ravi_done["details"]["role"], "a");
    assert_eq!(ravi_done["details"]["contact"], maya_id);
    assert_eq!(ravi_done["details"]["public_key"], maya_key);
    assert_eq!(ravi_done["details"]["name"], "Maya");
    assert_eq!(ravi_done["details"]["also_internet"], true);
    let challenge = find_event(&ravi_events, "pair_challenge_ready", "contact", &maya_id);
    assert!(challenge["details"].get("match_code").is_none());
    assert!(challenge["details"]["digits_visible_ms"].as_u64().unwrap() > 0);
    let maya_events = wire_events(&mut maya);
    let request = find_event(&maya_events, "pair_request_received", "contact", &ravi_id);
    assert_eq!(request["details"]["contact"], ravi_id);
    assert_eq!(request["details"]["public_key"], ravi_key);
    assert_eq!(request["details"]["name"], "Ravi");
    assert!(request["details"]["challenged_count"].as_u64().unwrap() >= 1);
    let maya_done = find_event(&maya_events, "pair_completed", "kind", "local_finished");
    assert_eq!(maya_done["details"]["role"], "b");
    assert_eq!(maya_done["details"]["contact"], ravi_id);
    for event in ravi_events.iter().chain(maya_events.iter()) {
        let name = event["event"].as_str().unwrap_or("");
        if name.starts_with("pair_") {
            let details = event["details"].to_string();
            assert!(!details.contains("match_code"), "{details}");
            assert!(!details.contains("secret"), "{details}");
            assert!(!details.contains(&code30), "{details}");
            assert!(!details.contains(&qr_text), "{details}");
        }
    }
}

#[test]
fn end_to_end_far_apart_bridge_flow_matches_pair_contract() {
    let lab = Lab::new();
    let mut maya = Phone::online(&lab, "Maya", CLOCK);
    let mut ravi = Phone::online(&lab, "Ravi", CLOCK);
    let maya_key = maya.own["public_key"].as_str().unwrap().to_owned();
    let maya_id = maya.own["id"].as_str().unwrap().to_owned();
    let ravi_key = ravi.own["public_key"].as_str().unwrap().to_owned();
    let ravi_id = ravi.own["id"].as_str().unwrap().to_owned();
    maya.ok("events", json!({}));
    ravi.ok("events", json!({}));

    let on_screen = maya.ok("pair_qr_create", json!({}));
    check_pair_qr(&on_screen, false, "maya on_screen qr");
    assert_eq!(on_screen["kind"], "on_screen");
    let share = maya.ok("pair_share_link_create", json!({"note":"Ravi from work"}));
    need_hex(&share, "invite_id", 64, "pair_share_link_create");
    assert_ne!(share["invite_id"], on_screen["invite_id"]);
    assert_eq!(share["kind"], "remote_only");
    assert_eq!(share["name"], "Maya");
    assert_eq!(share["note"], "Ravi from work");
    assert!(need_u64(&share, "expires", "share") > real_now());
    check_qr_rows(need_array(&share, "qr", "share"), "share qr");
    let link = need_str(&share, "text", "share").to_owned();
    assert!(
        link.starts_with("https://pathweft.com/i#n=Maya&i="),
        "{link}"
    );
    let share_id = share["invite_id"].as_str().unwrap().to_owned();
    let mut invite_rows = Vec::new();
    wait_for_secs(
        "Maya's on-screen and shared invites in internet_status",
        10,
        || {
            let st = maya.ok("internet_status", json!({}));
            invite_rows = need_array(&st, "invites", "maya internet_status invites").clone();
            invite_rows
                .iter()
                .any(|row| row["id"] == on_screen["invite_id"])
                && invite_rows.iter().any(|row| row["id"] == share_id)
        },
    );
    for row in &invite_rows {
        check_internet_invite_row(row, "internet_status invite row");
    }
    assert!(
        invite_rows
            .iter()
            .find(|row| row["id"] == on_screen["invite_id"])
            .unwrap()["on_screen"]
            .as_bool()
            .unwrap()
    );
    assert!(
        !invite_rows
            .iter()
            .find(|row| row["id"] == share_id)
            .unwrap()["on_screen"]
            .as_bool()
            .unwrap()
    );

    let preview = ravi.ok("internet_invite_inspect", json!({"text":link}));
    assert_eq!(preview["public_key"], maya_key);
    assert_eq!(preview["contact"], maya_id);
    assert_eq!(preview["code"].as_str().unwrap().replace(' ', "").len(), 30);
    assert!(preview["relays"].as_array().is_some_and(|r| !r.is_empty()));
    assert!(preview["new_relays"].is_array());
    assert!(preview["expires"].as_u64().unwrap() > real_now());
    let accepted = ravi.ok(
        "internet_invite_accept",
        json!({"text":link,"public_key":preview["public_key"]}),
    );
    assert_eq!(accepted["contact"], maya_id);
    assert_eq!(accepted["public_key"], maya_key);
    assert!(accepted["added_relays"].is_array());

    let pending = ravi.ok("internet_pending_outgoing", json!({}));
    check_pending_outgoing(&pending, "ravi pending_outgoing before approval");
    assert_eq!(pending["pending"].as_array().unwrap().len(), 1);
    assert_eq!(pending["ready"], json!([]));
    assert_eq!(pending["finishing"], json!([]));
    let prow = &pending["pending"][0];
    assert_eq!(prow["invite_id"], share_id);
    assert_eq!(prow["contact"], maya_id);
    assert_eq!(prow["public_key"], maya_key);
    assert_eq!(prow["name"], "Maya");
    assert_eq!(prow["code"], preview["code"]);
    assert_eq!(prow["relays"], preview["relays"]);
    assert_eq!(prow["status"], "waiting_for_approval");

    let mut request = Value::Null;
    wait_for_secs("Maya internet_requests has Ravi's request", 45, || {
        let reply = maya.ok("internet_requests", json!({}));
        if let Some(row) = reply["requests"].as_array().and_then(|rows| rows.first()) {
            request = row.clone();
            true
        } else {
            false
        }
    });
    need_hex(&request, "id", 64, "internet_requests row");
    need_hex(&request, "invite", 64, "internet_requests row");
    need_hex(&request, "public_key", 128, "internet_requests row");
    need_hex(&request, "contact", 64, "internet_requests row");
    assert_eq!(request["invite"], share_id);
    assert_eq!(request["public_key"], ravi_key);
    assert_eq!(request["contact"], ravi_id);
    assert_eq!(request["code"], preview["code"]);
    assert_eq!(request["relays"], preview["relays"]);
    assert!(request["new_relays"].is_array());
    assert!(request["expires"].as_u64().unwrap() > real_now());

    let approved = maya.ok(
        "internet_request_decide",
        json!({"id":request["id"],"approve":true}),
    );
    assert_eq!(approved["approved"], true);
    assert_eq!(approved["contact"], ravi_id);
    assert_eq!(approved["public_key"], ravi_key);
    assert!(approved["added_relays"].is_array());

    let mut m_status = Value::Null;
    wait_for_secs("Maya finishing_internet row", 10, || {
        let st = maya.ok("pair_status", json!({"qr_visible":false}));
        if !st["finishing_internet"].as_array().unwrap().is_empty() {
            m_status = st;
            true
        } else {
            false
        }
    });
    check_pair_status(&m_status, "maya status finishing_internet");
    let mfin = &m_status["finishing_internet"][0];
    check_pair_finishing_internet(mfin, "maya finishing_internet");
    assert_eq!(mfin["invite_id"], share_id);
    assert_eq!(mfin["contact"], ravi_id);
    assert_eq!(mfin["public_key"], ravi_key);
    assert_eq!(mfin["status"], "waiting_for_other_phone");
    let m_pending = maya.ok("internet_pending_outgoing", json!({}));
    check_pending_outgoing(&m_pending, "maya pending_outgoing finishing");
    assert_eq!(m_pending["pending"], json!([]));
    assert_eq!(m_pending["ready"], json!([]));
    assert_eq!(m_pending["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(m_pending["finishing"][0]["invite_id"], share_id);
    assert_eq!(m_pending["finishing"][0]["contact"], ravi_id);
    assert_eq!(m_pending["finishing"][0]["public_key"], ravi_key);
    assert_eq!(
        m_pending["finishing"][0]["status"],
        "waiting_for_other_phone"
    );

    // D-142: Ravi's valid Approval finishes by itself (no explicit internet_pending_finish).
    let mut r_completed = Value::Null;
    wait_for_secs("Ravi auto finished by Approval", 45, || {
        let st = ravi.ok("pair_status", json!({"qr_visible":false}));
        if st["completed"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["public_key"] == maya_key))
        {
            r_completed = st;
            true
        } else {
            false
        }
    });
    let after = ravi.ok("internet_pending_outgoing", json!({}));
    check_pending_outgoing(&after, "ravi pending_outgoing after auto finish");
    assert_eq!(after["pending"], json!([]));
    assert_eq!(after["ready"], json!([]));
    // Far-apart completed row is durable until pair_saved (also_internet true, null session/match).
    check_pair_status(&r_completed, "ravi status with far-apart completed row");
    let far_row = r_completed["completed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["public_key"] == maya_key)
        .expect("ravi far-apart completed row");
    let far_row = check_pair_outgoing(far_row, "completed", "ravi far-apart completed");
    assert_eq!(far_row["also_internet"], true);
    assert_eq!(far_row["session_id"], Value::Null);
    assert_eq!(far_row["match_code"], Value::Null);
    assert_eq!(far_row["digits_visible"], false);
    assert_eq!(far_row["req_hash_count"], 0);
    assert_eq!(far_row["contact_saved"], false);
    assert_eq!(
        ravi.ok("pair_saved", json!({"public_key":maya_key})),
        json!({"saved":true})
    );
    assert!(
        ravi.ok("pair_status", json!({"qr_visible":false}))["completed"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["public_key"] != maya_key),
        "pair_saved removes Ravi's far-apart completed row"
    );
    let ravi_events = wire_events(&mut ravi);
    let r_done = find_event(&ravi_events, "pair_completed", "kind", "internet_finished");
    assert_eq!(r_done["details"]["role"], "a");
    assert_eq!(r_done["details"]["contact"], maya_id);
    assert_eq!(r_done["details"]["public_key"], maya_key);
    assert_eq!(r_done["details"]["also_internet"], true);
    assert_eq!(r_done["details"]["invite_id"], share_id);

    wait_for_secs(
        "Maya finishing_internet clears on Ravi's traffic",
        45,
        || {
            maya.ok("pair_status", json!({"qr_visible":false}))["finishing_internet"]
                .as_array()
                .is_some_and(|rows| rows.is_empty())
        },
    );
    let m_after = maya.ok("internet_pending_outgoing", json!({}));
    assert_eq!(m_after["finishing"], json!([]));
    let m_status = maya.ok("pair_status", json!({"qr_visible":false}));
    check_pair_status(&m_status, "maya status after far finish");
    let m_far = m_status["completed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["public_key"] == ravi_key)
        .expect("maya far-apart completed row");
    let m_far = check_pair_outgoing(m_far, "completed", "maya far-apart completed");
    assert_eq!(m_far["also_internet"], true);
    assert_eq!(m_far["session_id"], Value::Null);
    assert_eq!(m_far["match_code"], Value::Null);
    assert_eq!(m_far["digits_visible"], false);
    assert_eq!(m_far["req_hash_count"], 0);
    assert_eq!(m_far["contact_saved"], false);
    assert_eq!(
        maya.ok("pair_saved", json!({"public_key":ravi_key})),
        json!({"saved":true})
    );
    assert!(
        maya.ok("pair_status", json!({"qr_visible":false}))["completed"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["public_key"] != ravi_key),
        "pair_saved removes Maya's far-apart completed row"
    );
    let maya_events = wire_events(&mut maya);
    let m_done = find_event(&maya_events, "pair_completed", "kind", "internet_finished");
    assert_eq!(m_done["details"]["role"], "b");
    assert_eq!(m_done["details"]["contact"], ravi_id);
    assert_eq!(m_done["details"]["public_key"], ravi_key);
    assert_eq!(m_done["details"]["also_internet"], true);
    assert_eq!(m_done["details"]["invite_id"], share_id);
    assert!(
        ["text", "hello", "receipt", "secure_text", "secure_receipt"]
            .contains(&m_done["details"]["via"].as_str().unwrap_or("")),
        "unexpected via: {}",
        m_done["details"]["via"]
    );
}

#[test]
fn approving_phone_without_finish_stays_pinned_and_delete_clears_it() {
    let lab = Lab::new();
    let mut maya = Phone::online(&lab, "Maya", CLOCK);
    let mut ravi = Phone::online(&lab, "Ravi", CLOCK);
    let maya_key = maya.own["public_key"].as_str().unwrap().to_owned();
    let ravi_key = ravi.own["public_key"].as_str().unwrap().to_owned();
    let ravi_id = ravi.own["id"].as_str().unwrap().to_owned();
    let share = maya.ok("pair_share_link_create", json!({}));
    let link = need_str(&share, "text", "share").to_owned();
    let preview = ravi.ok("internet_invite_inspect", json!({"text":link}));
    assert_eq!(preview["public_key"], maya_key);
    ravi.ok(
        "internet_invite_accept",
        json!({"text":link,"public_key":preview["public_key"]}),
    );
    let mut request = Value::Null;
    wait_for_secs("Maya's request from Ravi", 45, || {
        let reply = maya.ok("internet_requests", json!({}));
        if let Some(row) = reply["requests"].as_array().and_then(|rows| rows.first()) {
            request = row.clone();
            true
        } else {
            false
        }
    });
    let approved = maya.ok(
        "internet_request_decide",
        json!({"id":request["id"],"approve":true}),
    );
    assert_eq!(approved["approved"], true);
    // The app saves the approved contact at once and acknowledges it.
    let added = maya.ok(
        "request",
        json!({"command":"add_contact","public_key":ravi_key}),
    );
    assert!(
        added.get("public_key").is_some(),
        "add_contact result: {added}"
    );
    assert_eq!(
        maya.ok("pair_saved", json!({"public_key":ravi_key})),
        json!({"saved":true})
    );

    // Ravi never finishes: Maya's contact stays pinned with Waiting for Ravi's phone.
    let status = maya.ok("pair_status", json!({"qr_visible":false}));
    check_pair_status(&status, "Maya waiting without finish");
    assert_eq!(status["finishing_internet"].as_array().unwrap().len(), 1);
    check_pair_finishing_internet(&status["finishing_internet"][0], "Maya waiting row");
    assert_eq!(status["finishing_internet"][0]["contact"], ravi_id);
    assert_eq!(status["finishing_internet"][0]["public_key"], ravi_key);
    let pending = maya.ok("internet_pending_outgoing", json!({}));
    check_pending_outgoing(&pending, "Maya finishing outgoing");
    assert_eq!(pending["finishing"].as_array().unwrap().len(), 1);
    assert!(pending["pending"].as_array().unwrap().is_empty());
    assert!(pending["ready"].as_array().unwrap().is_empty());
    // Cancel request cannot roll it back.
    assert_eq!(
        maya.err("internet_pending_cancel", json!({"public_key":ravi_key})),
        "internet:not_cancellable"
    );
    // The internet card is still setting up, not active and not stopped. The status view
    // refreshes on the internet worker, so wait for that snapshot instead of racing it.
    wait_until(|| {
        maya.ok("internet_status", json!({}))["contacts"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["public_key"] == ravi_key && row["state"] == "setting_up")
            })
    });
    let internet = maya.ok("internet_status", json!({}));
    assert!(
        need_array(&internet, "contacts", "Maya internet_status")
            .iter()
            .any(|row| row["public_key"] == ravi_key && row["state"] == "setting_up"),
        "Maya should show Ravi setting up: {internet}"
    );

    // Person page Delete contact: contact_forget removes pair records and withdraws internet.
    let forgot = maya.ok(
        "request",
        json!({"command":"contact_forget","contact":ravi_id}),
    );
    assert_eq!(forgot["contact"], ravi_id, "forget reply: {forgot}");
    let status = maya.ok("pair_status", json!({"qr_visible":false}));
    assert!(status["finishing_internet"].as_array().unwrap().is_empty());
    let pending = maya.ok("internet_pending_outgoing", json!({}));
    assert!(pending["finishing"].as_array().unwrap().is_empty());
    let mut internet = Value::Null;
    wait_until(|| {
        let st = maya.ok("internet_status", json!({}));
        let rows = st["contacts"].as_array().cloned().unwrap_or_default();
        let withdrawn = !rows.iter().any(|row| {
            row["public_key"] == ravi_key
                && (row["state"] == "active" || row["state"] == "setting_up")
        });
        let stopped = rows
            .iter()
            .any(|row| row["public_key"] == ravi_key && row["state"] == "stopped");
        if withdrawn && stopped {
            internet = st;
        }
        withdrawn && stopped
    });
    assert!(
        !internet["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["public_key"] == ravi_key
                && (row["state"] == "active" || row["state"] == "setting_up")),
        "internet binding withdrawn after delete: {internet}"
    );
    let blocked = maya.ok("request", json!({"command":"contact_blocks"}));
    assert!(
        !blocked["blocked"]
            .as_array()
            .is_some_and(|list| list.iter().any(|id| id == ravi_id.as_str())),
        "delete does not block: {blocked}"
    );
}

#[test]
fn scan_results_for_legacy_card_and_legacy_internet_invite_match_pair_contract() {
    let mut p = Phone::new(Some(CLOCK));
    p.start("Maya");
    let peer = Identity::generate().unwrap();
    let card = pathweft_core::ContactCard::new(peer.public_key(), Some("Ravi".into()))
        .unwrap()
        .to_string();
    let scanned_card = p.ok("pair_scan", json!({"text":card,"source":"paste"}));
    check_scan_legacy_card(&scanned_card, "legacy card scan");
    assert_eq!(scanned_card["contact"], peer.id().to_string());
    assert_eq!(scanned_card["public_key"], peer.public_key().to_string());
    assert_eq!(scanned_card["name"], "Ravi");

    let legacy_info = p.ok(
        "verification_code",
        json!({"peer":scanned_card["public_key"]}),
    );
    assert_eq!(legacy_info["id"], peer.id().to_string());
    assert_eq!(legacy_info["public_key"], peer.public_key().to_string());
    assert_eq!(legacy_info["name"], Value::Null);
    assert_eq!(
        legacy_info["code"].as_str().unwrap().replace(' ', "").len(),
        30
    );

    let (link, seed) = internet_token(&peer, "Ravi", [6; 32], false);
    let scanned_invite = p.ok("pair_scan", json!({"text":link,"source":"paste"}));
    check_scan_invite(&scanned_invite, true, "legacy internet invite scan");
    assert_eq!(scanned_invite["invite_id"], hex_id(&seed));
    assert_eq!(scanned_invite["contact"], peer.id().to_string());
    assert_eq!(scanned_invite["public_key"], peer.public_key().to_string());
    assert_eq!(scanned_invite["name"], "Ravi");

    let (new_link, new_seed) = internet_token(&peer, "Ravi", [7; 32], true);
    let scanned_new = p.ok("pair_scan", json!({"text":new_link,"source":"paste"}));
    check_scan_invite(&scanned_new, false, "new internet invite scan");
    assert_eq!(scanned_new["invite_id"], hex_id(&new_seed));
    assert_eq!(scanned_new["contact"], peer.id().to_string());
    assert_eq!(scanned_new["public_key"], peer.public_key().to_string());
    assert_eq!(scanned_new["name"], "Ravi");
}

#[test]
fn one_sided_row_from_real_pair_status_matches_pair_contract() {
    let mut a = Phone::new(Some(CLOCK));
    let mut b = Phone::new(Some(CLOCK));
    let a_key = a.own["public_key"].as_str().unwrap().to_owned();
    a.start_with(json!({
        "name":"Alice","listen":"127.0.0.1:0","protected_links":true,"discovery":true,
        "forward_secrecy":false
    }));
    b.start_with(json!({
        "name":"Bob","listen":"127.0.0.1:0","protected_links":true,"discovery":true,
        "forward_secrecy":false
    }));
    let _pipe = local_pipe(
        &a.dir.join(ADAPTER_SOCKET_FILE),
        &b.dir.join(ADAPTER_SOCKET_FILE),
    );
    wait_for_secs("local link for one-sided row", 20, || {
        a.status()["adapter_links"] == 1
            && b.status()["adapter_links"] == 1
            && a.status()["discovery"]["neighbours"] == 1
            && b.status()["discovery"]["neighbours"] == 1
    });
    let qr = b.ok("pair_qr_create", json!({}));
    a.ok(
        "pair_scan",
        json!({"text":qr["text"],"source":"camera","also_internet":false}),
    );
    let mut incoming = Value::Null;
    wait_for_secs("incoming for one-sided", 20, || {
        incoming = b.ok("pair_status", json!({}));
        !incoming["incoming"].is_null()
    });
    let session = incoming["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut outgoing = Value::Null;
    wait_for_secs("outgoing for one-sided", 20, || {
        outgoing = a.ok("pair_status", json!({}));
        !outgoing["outgoing"]["match_code"].is_null()
    });
    let digits = outgoing["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    let finished = b.ok(
        "pair_decide",
        json!({"session_id":session,"digits":digits,"also_internet":false}),
    );
    assert_eq!(finished["finishing"], true);
    b.stop();
    let path = b.dir.join("control.sock.pair-finishing.json");
    let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for entry in file["entries"].as_array_mut().unwrap() {
        entry["one_sided"] = json!(true);
        entry["expires_wall_ms"] = json!(1);
    }
    fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    b.start("Bob");
    let status = b.ok("pair_status", json!({"qr_visible":false}));
    check_pair_status(&status, "status with one_sided");
    assert_eq!(status["finishing"], json!([]));
    assert_eq!(status["one_sided"].as_array().unwrap().len(), 1);
    check_one_sided(&status["one_sided"][0], "one_sided row");
    assert_eq!(status["one_sided"][0]["contact"], a.own["id"]);
    assert_eq!(status["one_sided"][0]["public_key"], a_key);
    assert_eq!(status["one_sided"][0]["name"], "Alice");
    assert!(status["one_sided"][0]["since"].as_u64().unwrap() > 0);
    assert_eq!(status["one_sided"][0]["contact_saved"], false);
}

// ---- Contact removal and pairing records -----------------------------------

#[test]
fn stopped_contact_block_removes_pair_records_and_fails_when_it_cannot() {
    let dir = TempDir::new();
    let target = Identity::generate().unwrap();
    let other = Identity::generate().unwrap();
    let owner = Identity::generate().unwrap();
    let pending = dir.0.join("control.sock.pair-pending.json");
    let finishing = dir.0.join("control.sock.pair-finishing.json");
    let declines = dir.0.join("control.sock.pair-declines.json");
    write_private(
        &pending,
        &json!({"version":1,"owner":owner.public_key().to_string(),"entries":[
            {"b_pk":target.public_key().to_string(),"secret":"x"},
            {"b_pk":other.public_key().to_string(),"secret":"y"}
        ]}),
    );
    write_private(
        &finishing,
        &json!({"version":1,"owner":owner.public_key().to_string(),"entries":[
            {"a_pk":target.public_key().to_string(),"secret":"x"}
        ]}),
    );
    write_private(
        &declines,
        &json!({"version":1,"owner":owner.public_key().to_string(),"entries":[
            target.public_key().to_string(),
            other.public_key().to_string()
        ],"saved_wall_ms":1}),
    );
    let mut bridge = Bridge::default();
    let blocked = bridge
        .dispatch(
            &dir.0,
            "contact_block",
            &json!({"contact":target.id().to_string()}).to_string(),
        )
        .unwrap();
    assert!(blocked.ok, "{:?}", blocked.error);
    let left: Value = serde_json::from_slice(&fs::read(&pending).unwrap()).unwrap();
    assert_eq!(left["entries"].as_array().unwrap().len(), 1);
    assert_eq!(left["entries"][0]["b_pk"], other.public_key().to_string());
    assert!(!finishing.exists());
    let left: Value = serde_json::from_slice(&fs::read(&declines).unwrap()).unwrap();
    assert_eq!(left["entries"], json!([other.public_key().to_string()]));
    assert_eq!(
        fs::metadata(&pending).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // A failed write removes nothing and blocks nobody.
    let bad_dir = TempDir::new();
    let pending = bad_dir.0.join("control.sock.pair-pending.json");
    write_private(
        &pending,
        &json!({"version":1,"owner":owner.public_key().to_string(),"entries":[
            {"b_pk":target.public_key().to_string(),"secret":"x"}
        ]}),
    );
    fs::set_permissions(&bad_dir.0, fs::Permissions::from_mode(0o500)).unwrap();
    let error = match bridge.dispatch(
        &bad_dir.0,
        "contact_block",
        &json!({"contact":target.id().to_string()}).to_string(),
    ) {
        Err(error) => error,
        Ok(_) => panic!("contact_block unexpectedly succeeded"),
    };
    assert_eq!(error.to_string(), "could not remove pairing records");
    assert!(!error.to_string().contains(&target.public_key().to_string()));
    fs::set_permissions(&bad_dir.0, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(pending.exists());
    assert_eq!(
        bridge
            .dispatch(&bad_dir.0, "contact_blocks", "{}")
            .unwrap()
            .result
            .unwrap()["blocked"],
        json!([])
    );
}

#[test]
fn running_contact_forget_and_block_return_error_when_pair_records_cannot_be_removed() {
    let dir = TempDir::new();
    let mut bridge = Bridge::default();
    let identity = bridge
        .dispatch(&dir.0, "identity", "{}")
        .unwrap()
        .result
        .unwrap();
    // Make the durable pending file unreadable so pair_forget_node fails.
    let pending = dir.0.join("control.sock.pair-pending.json");
    write_private(
        &pending,
        &json!({"version":1,"owner":identity["public_key"],"entries":[]}),
    );
    fs::set_permissions(&pending, fs::Permissions::from_mode(0o000)).unwrap();
    let started = bridge
        .dispatch(
            &dir.0,
            "start",
            &json!({"listen":"127.0.0.1:0","discovery":false,"name":"Maya"}).to_string(),
        )
        .unwrap();
    assert!(started.ok, "start failed: {:?}", started.error);
    let contact = Identity::generate().unwrap();
    let forgot = bridge
        .dispatch(
            &dir.0,
            "request",
            &json!({"command":"contact_forget","contact":contact.id().to_string()}).to_string(),
        )
        .unwrap();
    assert!(!forgot.ok, "contact_forget should fail");
    assert!(
        !forgot
            .error
            .as_deref()
            .unwrap_or("")
            .contains(&contact.public_key().to_string())
    );
    let blocked = bridge
        .dispatch(
            &dir.0,
            "contact_block",
            &json!({"contact":contact.id().to_string()}).to_string(),
        )
        .unwrap();
    assert!(!blocked.ok, "contact_block should fail");
    let list = bridge
        .dispatch(&dir.0, "contact_blocks", "{}")
        .unwrap()
        .result
        .unwrap();
    // The block itself is saved first even when pair cleanup reports an error.
    assert_eq!(list["blocked"], json!([contact.id().to_string()]));
    let _ = bridge.dispatch(&dir.0, "stop", "{}");
    fs::set_permissions(&pending, fs::Permissions::from_mode(0o600)).unwrap();
}
