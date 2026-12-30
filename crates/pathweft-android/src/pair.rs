//! E-121 Android bridge for Add a person: local PWP1 pairing commands, the
//! internet-code replacement and revocation logic, and event sanitising.
//!
//! No secret, code, invite text, key or name ever appears in an error, log or
//! `Debug` output here. Errors are the stable strings from `docs/pair-commands.md`.

use super::{Bridge, Response, qr_rows};
use anyhow::{Result as AnyResult, anyhow};
use pathweft_core::{PublicKey, pair::clean_own_name};
use pathweft_node::{PairSource, Request};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const PAIR_PAYLOAD_LIMIT: usize = 128 * 1024;
const REFRESH_BACKOFF_BASE_MS: u64 = 30_000;
const REFRESH_BACKOFF_MAX_MS: u64 = 10 * 60_000;
const CLOSE_REVOKE_MS: u64 = 15 * 60_000;
const GRACE_MS: u64 = 60_000;
const BRIDGE_PAIR_STATE_VERSION: u32 = 1;

// ---- Payload shapes --------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NamePayload {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotePayload {
    #[serde(default, deserialize_with = "optional_string")]
    note: Option<String>,
}

fn optional_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanPayload {
    text: String,
    source: String,
    #[serde(default)]
    also_internet: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusPayload {
    #[serde(default)]
    qr_visible: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecidePayload {
    session_id: String,
    digits: String,
    #[serde(default)]
    also_internet: Option<bool>,
    #[serde(default, deserialize_with = "optional_string")]
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelPayload {
    #[serde(default, deserialize_with = "optional_string")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "optional_string")]
    invite_id: Option<String>,
    #[serde(default)]
    qr: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedPayload {
    public_key: String,
}

// ---- Input helpers ---------------------------------------------------------

fn parse<T: serde::de::DeserializeOwned>(payload: &str) -> Result<T, &'static str> {
    let value: Value = serde_json::from_str(payload).map_err(|_| "bad_payload")?;
    if !value.is_object() {
        return Err("bad_payload");
    }
    serde_json::from_value(value).map_err(|_| "bad_payload")
}

fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hex32(value: &str) -> Option<[u8; 32]> {
    if !is_lower_hex(value, 64) {
        return None;
    }
    let mut out = [0_u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn valid_public_key(value: &str) -> bool {
    is_lower_hex(value, 128)
}

fn valid_digits(value: &str) -> bool {
    let digits: Vec<u8> = value.bytes().filter(|b| *b != b' ').collect();
    digits.len() == 6 && digits.iter().all(u8::is_ascii_digit)
}

fn percent_encode_name(name: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(name.len());
    for byte in name.as_bytes() {
        let b = *byte;
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Wrap a stored `pathweft:internet-invite/1/<body>` token in the unified
/// `https://pathweft.com/i#...` link with the phone's cleaned own name.
pub(super) fn unified_invite_link(name: &str, invite_text: &str) -> Result<String, &'static str> {
    const PREFIX: &str = "pathweft:internet-invite/1/";
    let body = invite_text.strip_prefix(PREFIX).ok_or("failed")?;
    let name = clean_own_name(name);
    let mut link = String::from("https://pathweft.com/i#");
    if !name.is_empty() {
        link.push_str("n=");
        link.push_str(&percent_encode_name(&name));
        link.push('&');
    }
    link.push_str("i=");
    link.push_str(body);
    if link.len() > pathweft_core::pair::MAX_INTERNET_INVITE_CHARS {
        return Err("failed");
    }
    Ok(link)
}

// ---- Error mapping ---------------------------------------------------------

fn looks_store_failure(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "injected pair state write failure",
        "store_failed",
        "could not save",
        "could not pin",
        "invalid private state",
        "state exceeds size limit",
        "private directory",
        "permission denied",
        "read-only file system",
        "no space left on device",
        "disk quota exceeded",
        "input/output error",
        "file name too long",
        "not a directory",
        "belongs to another identity",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn map_pair_error(command: &str, message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    let has = |needle: &str| lower.contains(needle);
    if has("scan_in_person") {
        return "scan_in_person";
    }
    if has("too_many_pairings") {
        return "too_many_pairings";
    }
    if has("too many contacts") {
        return "too_many_contacts";
    }
    if has("no active pairing session") {
        return "no_session";
    }
    if has("wrong pairing session") || has("pairing session changed") {
        return "wrong_session";
    }
    if has("too many wrong digits") || has("pairing session closed") {
        return "session_closed";
    }
    if has("wrong digits") {
        return "wrong_digits";
    }
    if has("timed out") || has("expired") {
        return "expired";
    }
    if has("cannot pair with yourself")
        || has("cannot add your own key")
        || has("your own contact card")
    {
        return "self";
    }
    if has("person is blocked") || has("is blocked") {
        return if command == "pair_decide" || command == "pair_qr_create" {
            "blocked_or_conflict"
        } else {
            "blocked"
        };
    }
    if has("contact key conflict")
        || has("pin conflict")
        || has("blocked_or_conflict")
        || has("blocked or conflict")
    {
        return "blocked_or_conflict";
    }
    if has("bad_payload") {
        return "bad_payload";
    }
    if looks_store_failure(&lower) {
        return "store_failed";
    }
    match command {
        "pair_scan" => "bad_invite",
        _ => "failed",
    }
}

#[cfg(test)]
pub(super) fn map_pair_error_for_test(command: &str, message: &str) -> &'static str {
    map_pair_error(command, message)
}

fn node_request(
    bridge: &mut Bridge,
    request: Request,
    command: &str,
) -> Result<Value, &'static str> {
    let host = bridge.host.as_ref().ok_or("not_running")?;
    let response = host.runtime.block_on(host.node.request(request));
    if response.ok {
        Ok(response.result.unwrap_or(Value::Null))
    } else {
        Err(map_pair_error(
            command,
            response.error.as_deref().unwrap_or("failed"),
        ))
    }
}

// ---- Refresh backoff and bridge state -------------------------------------

pub(super) fn refresh_backoff_ms(failures: u32) -> u64 {
    if failures == 0 {
        return 0;
    }
    let shift = failures.saturating_sub(1).min(16);
    let delay = REFRESH_BACKOFF_BASE_MS.saturating_mul(1_u64 << shift);
    delay.min(REFRESH_BACKOFF_MAX_MS)
}

#[derive(Default, Serialize, Deserialize)]
struct StoredState {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    active_internet: Option<String>,
    #[serde(default)]
    revoke_at_ms: Option<u64>,
}

pub(super) struct PairTracker {
    path: PathBuf,
    state: StoredState,
    refresh_failures: u32,
    next_refresh_at_ms: u64,
    /// The person's card name mirrored from the node for internet link creation (memory only).
    card_name: String,
}

impl std::fmt::Debug for PairTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairTracker { redacted }")
    }
}

impl PairTracker {
    pub(super) fn load(directory: &Path, now_ms: u64) -> Self {
        let path = directory.join("control.sock.pair-bridge.json");
        let mut state = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<StoredState>(&bytes).ok())
            .unwrap_or_default();
        if state.version != BRIDGE_PAIR_STATE_VERSION {
            state = StoredState {
                version: BRIDGE_PAIR_STATE_VERSION,
                ..StoredState::default()
            };
        }
        if state
            .active_internet
            .as_deref()
            .is_some_and(|id| !is_lower_hex(id, 64))
        {
            state.active_internet = None;
            state.revoke_at_ms = None;
        }
        if state.active_internet.is_none() {
            state.revoke_at_ms = None;
        } else if state.revoke_at_ms.is_none() {
            // A restart counts as the screen having closed (N3).
            state.revoke_at_ms = Some(now_ms.saturating_add(CLOSE_REVOKE_MS));
        }
        let changed = path.try_exists().unwrap_or(false);
        let tracker = Self {
            path,
            state,
            refresh_failures: 0,
            next_refresh_at_ms: 0,
            card_name: String::new(),
        };
        if changed {
            let _ = tracker.save();
        }
        tracker
    }

    fn save(&self) -> Result<(), &'static str> {
        let bytes = serde_json::to_vec(&self.state).map_err(|_| "store_failed")?;
        let parent = self.path.parent().ok_or("store_failed")?;
        let dir = fs::symlink_metadata(parent).map_err(|_| "store_failed")?;
        if !dir.is_dir() || dir.file_type().is_symlink() {
            return Err("store_failed");
        }
        let file_name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("store_failed")?;
        let tmp = parent.join(format!(".{file_name}.tmp-{}", std::process::id()));
        let mut options = OpenOptions::new();
        options.create(true).truncate(true).write(true).mode(0o600);
        let mut file = options.open(&tmp).map_err(|_| "store_failed")?;
        if file.write_all(&bytes).is_err() || file.sync_all().is_err() {
            let _ = fs::remove_file(&tmp);
            return Err("store_failed");
        }
        drop(file);
        if fs::rename(&tmp, &self.path).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err("store_failed");
        }
        let _ = File::open(parent).and_then(|dir| dir.sync_all());
        Ok(())
    }

    pub(super) fn card_name(&self) -> &str {
        &self.card_name
    }

    pub(super) fn set_card_name(&mut self, name: &str) {
        self.card_name = name.to_owned();
    }

    pub(super) fn active_internet(&self) -> Option<[u8; 32]> {
        self.state.active_internet.as_deref().and_then(hex32)
    }

    pub(super) fn set_active(
        &mut self,
        invite_id: Option<[u8; 32]>,
        revoke_at_ms: Option<u64>,
    ) -> Result<(), &'static str> {
        self.state.active_internet = invite_id.map(|id| bytes_hex(&id));
        self.state.revoke_at_ms = revoke_at_ms;
        self.save()
    }

    pub(super) fn state_revoke_at(&self) -> Option<u64> {
        self.state.revoke_at_ms
    }

    pub(super) fn mark_closed(&mut self, close_ms: u64) -> Result<(), &'static str> {
        if self.state.active_internet.is_none() || self.state.revoke_at_ms.is_some() {
            return Ok(());
        }
        let deadline = close_ms.saturating_add(CLOSE_REVOKE_MS);
        self.state.revoke_at_ms = Some(deadline);
        self.save()
    }

    pub(super) fn clear_closed(&mut self) -> Result<(), &'static str> {
        if self.state.revoke_at_ms.is_some() {
            self.state.revoke_at_ms = None;
            self.save()?;
        }
        Ok(())
    }

    pub(super) fn revoke_due(&self, now_ms: u64) -> bool {
        self.state.active_internet.is_some()
            && self.state.revoke_at_ms.is_some_and(|at| now_ms >= at)
    }

    pub(super) fn refresh_allowed(&self, now_ms: u64) -> bool {
        now_ms >= self.next_refresh_at_ms
    }

    pub(super) fn refresh_failed(&mut self, now_ms: u64) -> Result<(), &'static str> {
        self.refresh_failures = self.refresh_failures.saturating_add(1);
        self.next_refresh_at_ms = now_ms.saturating_add(refresh_backoff_ms(self.refresh_failures));
        Ok(())
    }

    pub(super) fn refresh_succeeded(&mut self) {
        self.refresh_failures = 0;
        self.next_refresh_at_ms = 0;
    }

    #[cfg(test)]
    pub(super) fn refresh_failures(&self) -> u32 {
        self.refresh_failures
    }

    #[cfg(test)]
    pub(super) fn next_refresh_at_ms(&self) -> u64 {
        self.next_refresh_at_ms
    }
}

// ---- Event sanitising ------------------------------------------------------

pub(super) fn sanitize_event(mut value: Value) -> Value {
    let Some(name) = value
        .get("event")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return value;
    };
    let allowed: Option<&[&str]> = match name.as_str() {
        "pair_challenge_ready" => Some(&[
            "session_id",
            "invite_id",
            "contact",
            "public_key",
            "name",
            "also_internet",
            "digits_visible_ms",
        ]),
        "pair_request_received" => Some(&[
            "session_id",
            "invite_id",
            "contact",
            "public_key",
            "name",
            "challenged_count",
        ]),
        "pair_two_phones_collision" => Some(&["invite_id", "new_invite_id"]),
        "pair_code_rotated" => Some(&["invite_id", "new_invite_id", "reason"]),
        "pair_completed" => Some(&[
            "contact",
            "public_key",
            "name",
            "also_internet",
            "role",
            "kind",
            "via",
            "invite_id",
        ]),
        "internet_pending_ready" => Some(&["contact", "public_key", "name", "invite_id"]),
        other if other.starts_with("pair_") => None,
        _ => return value,
    };
    if let Some(details) = value.get_mut("details").and_then(Value::as_object_mut) {
        if let Some(allowed) = allowed {
            details.retain(|key, _| allowed.contains(&key.as_str()));
        } else {
            details.retain(|key, _| {
                !matches!(
                    key.as_str(),
                    "match_code"
                        | "code"
                        | "digits"
                        | "secret"
                        | "text"
                        | "invite_text"
                        | "qr"
                        | "token"
                )
            });
        }
    }
    value
}

fn bytes_hex(bytes: &[u8; 32]) -> String {
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
        s
    })
}

// ---- Command handlers ------------------------------------------------------

pub(super) fn dispatch(
    bridge: &mut Bridge,
    directory: &Path,
    operation: &str,
    payload: &str,
) -> Response {
    let result = if payload.len() > PAIR_PAYLOAD_LIMIT {
        Err("too_large")
    } else {
        match operation {
            "pair_set_own_name" => pair_set_own_name(bridge, payload),
            "pair_qr_create" => pair_qr_create(bridge, directory, payload),
            "pair_share_link_create" => pair_share_link_create(bridge, directory, payload),
            "pair_scan" => pair_scan(bridge, payload),
            "pair_status" => pair_status(bridge, directory, payload),
            "pair_decide" => pair_decide(bridge, payload),
            "pair_cancel" => pair_cancel(bridge, directory, payload),
            "pair_saved" => pair_saved(bridge, payload),
            _ => Err("failed"),
        }
    };
    match result {
        Ok(value) => Response::success(value),
        Err(code) => Response::failure(code),
    }
}

fn normalize_qr_create(detail: Value) -> Result<Value, &'static str> {
    let text = detail
        .get("text")
        .and_then(Value::as_str)
        .ok_or("failed")?
        .to_owned();
    let qr = qr_rows(&text).map_err(|_| "failed")?;
    let mut out = serde_json::Map::new();
    for key in ["invite_id", "text", "name", "kind", "expires"] {
        out.insert(
            key.to_owned(),
            detail.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    out.insert("qr".into(), json!(qr));
    out.insert("refresh".into(), json!(false));
    Ok(Value::Object(out))
}

fn pair_set_own_name(bridge: &mut Bridge, payload: &str) -> Result<Value, &'static str> {
    let request: NamePayload = parse(payload)?;
    if bridge.host.is_none() {
        return Err("not_running");
    }
    let result = node_request(
        bridge,
        Request::PairSetOwnName { name: request.name },
        "pair_set_own_name",
    )?;
    if let Some(name) = result.get("name").and_then(Value::as_str)
        && let Some(host) = bridge.host.as_mut()
    {
        host.pair.set_card_name(name);
    }
    Ok(result)
}

fn own_cleaned_name(bridge: &Bridge) -> String {
    let name = bridge
        .host
        .as_ref()
        .map(|host| host.pair.card_name().to_owned())
        .unwrap_or_default();
    clean_own_name(&name)
}

fn close_active_internet(bridge: &mut Bridge, id: [u8; 32]) -> Result<(), &'static str> {
    let host = bridge.host.as_ref().ok_or("not_running")?;
    let Some(internet) = host.internet.as_ref() else {
        return Ok(());
    };
    super::internet::close_pair_invite(&host.runtime, internet, id).map_err(|_| "store_failed")
}

fn create_internet_link(
    bridge: &mut Bridge,
    relays: Vec<String>,
) -> Result<(String, [u8; 32], u64), &'static str> {
    let name = own_cleaned_name(bridge);
    let host = bridge.host.as_ref().ok_or("not_running")?;
    let internet = host.internet.as_ref().ok_or("failed")?;
    let created = super::internet::create_pair_invite(&host.runtime, internet, relays, 86_400)
        .map_err(|_| "store_failed")?;
    let text = match unified_invite_link(&name, &created.0) {
        Ok(text) => text,
        Err(error) => {
            let _ = super::internet::close_pair_invite(&host.runtime, internet, created.1);
            return Err(error);
        }
    };
    Ok((text, created.1, created.2))
}

fn fallback_nearby_qr(
    bridge: &mut Bridge,
    old_pending: &mut Option<[u8; 32]>,
) -> Result<Value, &'static str> {
    if let Some(old) = *old_pending {
        close_active_internet(bridge, old)?;
        *old_pending = None;
    }
    node_request(
        bridge,
        Request::PairQrCreate {
            internet_invite: None,
        },
        "pair_qr_create",
    )
}

fn pair_qr_create(
    bridge: &mut Bridge,
    directory: &Path,
    payload: &str,
) -> Result<Value, &'static str> {
    let _: Empty = parse(payload)?;
    if bridge.host.is_none() {
        return Err("not_running");
    }
    let relays = super::internet::pair_relays_on(bridge, directory);
    let mut old_pending = bridge
        .host
        .as_ref()
        .and_then(|host| host.pair.active_internet());
    let mut new_internet: Option<[u8; 32]> = None;
    let detail = if let Some(relays) = relays {
        match create_internet_link(bridge, relays) {
            Ok((text, id, _expires)) => {
                if let Some(old) = old_pending {
                    if let Err(error) = close_active_internet(bridge, old) {
                        let _ = close_active_internet(bridge, id);
                        return Err(error);
                    }
                    old_pending = None;
                }
                match node_request(
                    bridge,
                    Request::PairQrCreate {
                        internet_invite: Some(text),
                    },
                    "pair_qr_create",
                ) {
                    Ok(detail) => {
                        new_internet = Some(id);
                        detail
                    }
                    Err(error) => {
                        let _ = close_active_internet(bridge, id);
                        if error == "too_many_pairings" {
                            return Err("too_many_pairings");
                        }
                        fallback_nearby_qr(bridge, &mut old_pending)?
                    }
                }
            }
            Err(_) => fallback_nearby_qr(bridge, &mut old_pending)?,
        }
    } else {
        fallback_nearby_qr(bridge, &mut old_pending)?
    };
    let result = normalize_qr_create(detail)?;
    if let Some(host) = bridge.host.as_mut() {
        host.pair.set_active(new_internet, None)?;
        host.pair.refresh_succeeded();
    }
    Ok(result)
}

fn pair_share_link_create(
    bridge: &mut Bridge,
    _directory: &Path,
    payload: &str,
) -> Result<Value, &'static str> {
    let request: NotePayload = parse(payload)?;
    if bridge.host.is_none() {
        return Err("not_running");
    }
    let host = bridge.host.as_ref().ok_or("not_running")?;
    let response = host.runtime.block_on(
        host.node
            .request(Request::PairShareLinkCreate { note: request.note }),
    );
    if !response.ok {
        let token = response.error.as_deref().unwrap_or("").trim();
        return Err(match token {
            "internet_off" => "internet_off",
            "bad_payload" => "bad_payload",
            "too_many_pairings" => "too_many_pairings",
            "store_failed" => "store_failed",
            _ => "failed",
        });
    }
    let mut result = response.result.unwrap_or(Value::Null);
    let text = result
        .get("text")
        .and_then(Value::as_str)
        .ok_or("failed")?
        .to_owned();
    let qr = qr_rows(&text).map_err(|_| "failed")?;
    if let Some(object) = result.as_object_mut() {
        object.insert("qr".into(), json!(qr));
        object
            .entry("kind".to_owned())
            .or_insert(json!("remote_only"));
    }
    // A new share link creates an internet invitation; wake the worker so it subscribes to
    // its inbox and publishes it without waiting for the next periodic pass.
    if let Some(internet) = bridge.host.as_ref().and_then(|host| host.internet.as_ref()) {
        super::internet::wake_pair_change(internet);
    }
    Ok(result)
}

fn pair_scan(bridge: &mut Bridge, payload: &str) -> Result<Value, &'static str> {
    let request: ScanPayload = parse(payload)?;
    if !matches!(request.source.as_str(), "camera" | "paste") {
        return Err("bad_payload");
    }
    if bridge.host.is_none() {
        return Err("not_running");
    }
    let source = if request.source == "camera" {
        PairSource::Camera
    } else {
        PairSource::Paste
    };
    // A legacy (no-secret) invite wrapped as a unified link is still classified:
    // the node's legacy importer expects the token form, so unwrap it here and
    // keep the claimed name from the link.
    let (text, claimed_name) = if request.text.starts_with("https://pathweft.com/i#")
        && pathweft_core::pair::import_internet_invite_without_clock(&request.text).is_err()
    {
        match pathweft_core::pair::extract_invite_link_parts(&request.text) {
            Some((body, name)) => (format!("pathweft:internet-invite/1/{body}"), Some(name)),
            None => (request.text, None),
        }
    } else {
        (request.text, None)
    };
    let result = node_request(
        bridge,
        Request::PairScan {
            text,
            source,
            also_internet: request.also_internet,
        },
        "pair_scan",
    )?;
    let mut result = result;
    if let Some(claimed_name) = claimed_name
        && result.get("kind") == Some(&json!("legacy_internet_invite"))
    {
        result["name"] = json!(claimed_name);
    }
    Ok(result)
}

/// Normalise the node's local pairing snapshot joined with its internet-owned
/// `FinishingInternet` rows: the arrays are always present as arrays.
pub(super) fn join_node_and_internet(mut status: Value) -> Value {
    for key in ["one_sided", "finishing_internet"] {
        if status.get(key).is_none_or(|v| !v.is_array()) {
            status[key] = json!([]);
        }
    }
    status
}

fn attach_qr_rows(position: &mut Value) -> Result<(), &'static str> {
    if let Some(qr) = position.as_object_mut() {
        let Some(text) = qr.get("text").and_then(Value::as_str).map(str::to_owned) else {
            return Err("failed");
        };
        let rows = qr_rows(&text).map_err(|_| "failed")?;
        qr.insert("qr".into(), json!(rows));
    }
    Ok(())
}

fn pair_status(
    bridge: &mut Bridge,
    directory: &Path,
    payload: &str,
) -> Result<Value, &'static str> {
    let request: StatusPayload = parse(payload)?;
    if bridge.host.is_none() {
        return Err("not_running");
    }
    let status = node_request(
        bridge,
        Request::PairStatus {
            qr_visible: request.qr_visible,
        },
        "pair_status",
    )?;
    let mut status = join_node_and_internet(status);
    if status.get("qr").is_some_and(Value::is_object) {
        attach_qr_rows(&mut status["qr"])?;
    }

    let now_ms = bridge.pair_now_ms();
    let due = bridge
        .host
        .as_ref()
        .is_some_and(|host| host.pair.revoke_due(now_ms));
    if due {
        let active = bridge
            .host
            .as_ref()
            .and_then(|host| host.pair.active_internet());
        if let Some(id) = active {
            let host = bridge.host.as_ref().ok_or("not_running")?;
            if let Some(internet) = host.internet.as_ref() {
                super::internet::close_pair_invite(&host.runtime, internet, id)
                    .map_err(|_| "store_failed")?;
            }
        }
        if let Some(host) = bridge.host.as_mut() {
            host.pair.set_active(None, None)?;
        }
    }

    {
        let qr_value = status.get("qr").cloned().unwrap_or(Value::Null);
        let host = bridge.host.as_mut().ok_or("not_running")?;
        if qr_value.is_null() {
            if host.pair.active_internet().is_some() && host.pair.state_revoke_at().is_none() {
                host.pair.mark_closed(now_ms)?;
            }
        } else if qr_value["kind"] == json!("on_screen")
            && let Some(id) = qr_value["invite_id"].as_str().and_then(hex32)
            && host.pair.active_internet() == Some(id)
        {
            let foreground = qr_value["foreground"].as_bool().unwrap_or(false);
            let accepting = qr_value["accepting"].as_bool().unwrap_or(false);
            if foreground {
                host.pair.clear_closed()?;
            } else if accepting {
                let grace_remaining = qr_value["grace_remaining_ms"].as_u64().unwrap_or(0);
                let elapsed = GRACE_MS.saturating_sub(grace_remaining.min(GRACE_MS));
                let close_ms = now_ms.saturating_sub(elapsed);
                host.pair.mark_closed(close_ms)?;
            } else if host.pair.state_revoke_at().is_none() {
                host.pair.mark_closed(now_ms)?;
            }
        }
    }

    replace_refreshed_code(bridge, directory, &mut status, now_ms)?;
    Ok(status)
}

pub(super) fn replace_refreshed_code(
    bridge: &mut Bridge,
    directory: &Path,
    status: &mut Value,
    now_ms: u64,
) -> Result<(), &'static str> {
    if !status
        .get("refresh")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(());
    }
    if status.get("incoming").is_some_and(|v| !v.is_null()) {
        return Ok(());
    }
    let relays = super::internet::pair_relays_on(bridge, directory);
    let old_active = bridge
        .host
        .as_ref()
        .and_then(|host| host.pair.active_internet());
    if let Some(old) = old_active {
        let host = bridge.host.as_ref().ok_or("not_running")?;
        if let Some(internet) = host.internet.as_ref() {
            super::internet::close_pair_invite(&host.runtime, internet, old)
                .map_err(|_| "store_failed")?;
        }
        if let Some(host) = bridge.host.as_mut() {
            host.pair.set_active(None, None)?;
        }
    }
    let Some(relays) = relays else {
        return Ok(());
    };
    if !bridge
        .host
        .as_ref()
        .ok_or("not_running")?
        .pair
        .refresh_allowed(now_ms)
    {
        return Ok(());
    }
    let (text, id, _expires) = match create_internet_link(bridge, relays) {
        Ok(created) => created,
        Err(_) => {
            if let Some(host) = bridge.host.as_mut() {
                host.pair.refresh_failed(now_ms)?;
            }
            return Ok(());
        }
    };
    let detail = match node_request(
        bridge,
        Request::PairQrCreate {
            internet_invite: Some(text),
        },
        "pair_status",
    ) {
        Ok(detail) => detail,
        Err(_) => {
            let _ = close_active_internet(bridge, id);
            if let Some(host) = bridge.host.as_mut() {
                host.pair.refresh_failed(now_ms)?;
            }
            return Ok(());
        }
    };
    let mut qr_detail = detail;
    if let Some(qr) = qr_detail.as_object_mut() {
        qr.remove("refresh");
    }
    attach_qr_rows(&mut qr_detail)?;
    status["qr"] = qr_detail;
    status["refresh"] = json!(false);
    if let Some(host) = bridge.host.as_mut() {
        host.pair.set_active(Some(id), None)?;
        host.pair.refresh_succeeded();
    }
    Ok(())
}

fn pair_decide(bridge: &mut Bridge, payload: &str) -> Result<Value, &'static str> {
    let request: DecidePayload = parse(payload)?;
    if !is_lower_hex(&request.session_id, 128) || !valid_digits(&request.digits) {
        return Err("bad_payload");
    }
    if bridge.host.is_none() {
        return Err("not_running");
    }
    node_request(
        bridge,
        Request::PairDecide {
            session_id: request.session_id,
            digits: request.digits,
            also_internet: request.also_internet,
            name: request.name,
        },
        "pair_decide",
    )
}

fn pair_cancel(
    bridge: &mut Bridge,
    _directory: &Path,
    payload: &str,
) -> Result<Value, &'static str> {
    let request: CancelPayload = parse(payload)?;
    let targets = usize::from(request.session_id.is_some())
        + usize::from(request.invite_id.is_some())
        + usize::from(request.qr);
    if targets != 1 {
        return Err("bad_payload");
    }
    if request
        .session_id
        .as_deref()
        .is_some_and(|id| !is_lower_hex(id, 128))
        || request
            .invite_id
            .as_deref()
            .is_some_and(|id| !is_lower_hex(id, 64))
    {
        return Err("bad_payload");
    }
    if bridge.host.is_none() {
        return Err("not_running");
    }
    let result = node_request(
        bridge,
        Request::PairCancel {
            session_id: request.session_id,
            invite_id: request.invite_id,
            qr: request.qr,
        },
        "pair_cancel",
    )?;
    if result.get("cancelled") == Some(&json!("qr_closed")) {
        let closed_id = result
            .get("invite_id")
            .and_then(Value::as_str)
            .and_then(hex32);
        let now_ms = bridge.pair_now_ms();
        let host = bridge.host.as_mut().ok_or("not_running")?;
        if closed_id.is_some() && host.pair.active_internet() == closed_id {
            host.pair.mark_closed(now_ms)?;
        }
    }
    Ok(result)
}

fn pair_saved(bridge: &mut Bridge, payload: &str) -> Result<Value, &'static str> {
    let request: SavedPayload = parse(payload)?;
    if !valid_public_key(&request.public_key) {
        return Err("bad_payload");
    }
    let key: PublicKey = request.public_key.parse().map_err(|_| "bad_payload")?;
    if bridge.host.is_none() {
        return Err("not_running");
    }
    node_request(bridge, Request::PairSaved { public_key: key }, "pair_saved")
}

// ---- Stopped contact removal ----------------------------------------------

/// Remove a contact's pending/finishing/decline pairing records while the node is
/// stopped. `contact_block` calls this before blocking so a deleted contact cannot
/// come back from a durable pairing record at the next start.
pub(super) fn remove_pair_records_stopped(
    directory: &Path,
    contact: pathweft_core::NodeId,
) -> AnyResult<()> {
    remove_entries(
        &directory.join("control.sock.pair-pending.json"),
        "b_pk",
        contact,
    )?;
    remove_entries(
        &directory.join("control.sock.pair-finishing.json"),
        "a_pk",
        contact,
    )?;
    remove_declines(&directory.join("control.sock.pair-declines.json"), contact)?;
    Ok(())
}

fn matching_key(value: &Value, contact: pathweft_core::NodeId) -> bool {
    value
        .as_str()
        .and_then(|text| text.parse::<PublicKey>().ok())
        .is_some_and(|key| key.node_id() == contact)
}

fn private_state_file(path: &Path) -> AnyResult<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(anyhow!("pairing state is not a private file"));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(anyhow!("pairing state is not private"));
    }
    Ok(Some(fs::read(path)?))
}

fn write_private_file(path: &Path, bytes: &[u8]) -> AnyResult<()> {
    let parent = path.parent().ok_or_else(|| anyhow!("no parent"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("bad state name"))?;
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true).mode(0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    let _ = File::open(parent).and_then(|dir| dir.sync_all());
    Ok(())
}

fn remove_state_file(path: &Path) -> AnyResult<()> {
    match fs::remove_file(path) {
        Ok(()) => {
            if let Some(parent) = path.parent()
                && let Ok(dir) = File::open(parent)
            {
                let _ = dir.sync_all();
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn remove_entries(path: &Path, key_field: &str, contact: pathweft_core::NodeId) -> AnyResult<()> {
    let Some(bytes) = private_state_file(path)? else {
        return Ok(());
    };
    let mut value: Value =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("pairing state is damaged"))?;
    let entries = value
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("pairing state has no entries"))?;
    let before = entries.len();
    entries.retain(|entry| {
        !entry
            .get(key_field)
            .is_some_and(|key| matching_key(key, contact))
    });
    if entries.len() == before {
        return Ok(());
    }
    if entries.is_empty() {
        remove_state_file(path)?;
    } else {
        let bytes = serde_json::to_vec(&value)?;
        write_private_file(path, &bytes)?;
    }
    Ok(())
}

fn remove_declines(path: &Path, contact: pathweft_core::NodeId) -> AnyResult<()> {
    let Some(bytes) = private_state_file(path)? else {
        return Ok(());
    };
    let mut value: Value =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("pairing state is damaged"))?;
    let entries = value
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("pairing state has no entries"))?;
    let before = entries.len();
    entries.retain(|key| !matching_key(key, contact));
    if entries.len() == before {
        return Ok(());
    }
    if entries.is_empty() {
        remove_state_file(path)?;
    } else {
        let bytes = serde_json::to_vec(&value)?;
        write_private_file(path, &bytes)?;
    }
    Ok(())
}
