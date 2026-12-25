//! Delivery check (D-94): tester probes, their log and the daily sealed report.
//!
//! Everything for the feature lives in this module (and its tests in `check_tests.rs`), so the
//! whole feature can be deleted in one change before the public beta. The few lines outside it
//! that call into it are marked `delivery check (D-94)`.
//!
//! Test messages are ordinary app messages on the reserved channel below. A pair of phones takes
//! part only when both sent `on` and neither sent `off` since. Probes go only to such pairs.
//! Messages on this channel are always consumed at once by this module: they never reach the
//! chat, never emit `app_text_received` and never stay in the inbox.
use super::State;
use crate::inbox::Scope;
use crate::outbox::{DeliveryState, Failure};
use crate::storage;
use anyhow::{Context, Result, bail, ensure};
use pathweft_core::{
    AppChannel, Identity, NodeId, Payload, PublicKey, random_secret, seal_anonymous,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;
use uuid::Uuid;

/// The reserved channel. No other caller may send or read on it.
pub(crate) const CHECK_CHANNEL: &str = "com.pathweft.app.check";
/// The collection address the host uploads reports to.
pub const CHECK_SERVER: &str = "https://checks.pathweft.com";
/// The owner's public key (128 lowercase hex characters, printed by `pathweft check-keygen`).
/// The private key is only on the owner's workstation. With `None` or a bad value the feature
/// reports `available: false` and cannot be switched on. Tests inject a public key instead.
pub const OWNER_KEY: Option<&str> = Some(concat!(
    "601c11f80f8d4777173b3860aa880a77527e3e919e53f56c4d0e49fa474eb728",
    "184f30547d150df9fd79d5e56c04244f4bb7fa3710cf9e2d370fefb1955856bf",
));

const STORE_LABEL: &[u8] = b"pathweft/check/v1";
const STORE_VERSION: u8 = 1;
const MAX_STORE_BYTES: usize = 2 * 1024 * 1024;
/// Log rows (sent, got and phone together) kept at most: seven days of rows, hard-capped.
const MAX_ROWS: usize = 4096;
const MAX_REPORTS_WAITING: usize = 7;
/// A forced ("Send now") report builds only while fewer than this many sealed reports wait.
/// That keeps presses from filling the waiting store on their own (a press may still use
/// one day of offline room), so the next automatic daily report is not made to push a
/// waiting one out by presses alone.
const MAX_REPORTS_WAITING_FORCED: usize = 2;
/// Days whose used report-id counts are kept (about the server's retention), so an id is
/// never reused on a day even if the clock went forward and back.
const MAX_REPORT_DAYS: usize = 16;
const MAX_PENDING_DELETES: usize = 16;
const MAX_DEVICE_FIELD_CHARS: usize = 80;
const MAX_REPORT_BYTES: usize = 64 * 1024;
const PROBE_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// Lifetime of a first `on` note: 2 hours (was 24 hours, which let unreachable contacts
/// hold waiting places for a day).
const FIRST_ON_TTL_MS: u64 = 2 * 60 * 60 * 1000;
/// Lifetime of an answer `on` and of `off` notes: 24 hours. An answer goes to a contact
/// that just proved itself reachable, so it may wait longer; first notes may not.
const ANSWER_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// Waiting places per kind, inside this channel's outbox cap of 16 rows (24 December
/// 2026): at most 5 answers (`on` answers and `off` notes) + 4 first `on`s + 5 probes
/// wait at once (5+4+5 = 14), leaving 2 of the 16 places for direct-trial rows; a queue
/// that still hits the channel cap simply fails and is retried on a later pass. Answers
/// and `off`s are counted only among themselves, so neither waiting first notes nor
/// probes can ever block them.
const MAX_WAITING_ANSWERS: usize = 5;
const MAX_WAITING_FIRST_ON: usize = 4;
const MAX_WAITING_PROBES: usize = 5;
/// Shortest time between two presses of "Send a test message now" (D-101).
const TEST_NOW_COOLDOWN_MS: u64 = 30 * 1000;
/// The button asks a contact again (`on`) only this long after the last question.
const BUTTON_REASK_MS: u64 = 10 * 60 * 1000;
/// Button probes are numbered from here, so they never use up a daily `next_seq`.
const BUTTON_SEQ_BASE: u64 = 1_000_000;
/// After an expired `on`, wait this long before trying that contact again (was a growing
/// 1, 3 then 7 days, then 6 hours), unless a way to it newly appears, it contacts us, or
/// an answer is owed (see `check_resolve_pending_on`).
const ON_RETRY_DELAY_MS: u64 = 2 * 60 * 60 * 1000;
/// Most `on` attempts to one contact in one local day. First notes (and daily
/// re-asks) are gated by this; answers are counted but never gated by it.
const MAX_ON_ATTEMPTS_PER_DAY: u32 = 6;
/// New on/off messages one pass may queue.
const MAX_SENDS_PER_PASS: usize = 4;
/// The tester alphabet has no look-alikes (no 0, O, 1, I or L), like the design's example.
const TESTER_ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
/// Probe windows in local seconds of day: [02:30, 03:30), [09:00, 12:00), [16:00, 21:00).
const WINDOWS: [(u64, u64); 3] = [(9_000, 12_600), (32_400, 43_200), (57_600, 75_600)];
const DAY_MS: i64 = 86_400_000;

/// The reserved channel as an [`AppChannel`].
pub(crate) fn check_channel() -> AppChannel {
    CHECK_CHANNEL.parse().expect("valid reserved channel")
}

pub(crate) fn is_check_channel(channel: &AppChannel) -> bool {
    channel.as_str() == CHECK_CHANNEL
}

fn random_below(limit: u8) -> u8 {
    // Rejection sampling: 248 is the largest multiple of 31 that fits a byte.
    loop {
        let byte = random_secret()[0];
        if byte < 248 {
            return byte % limit;
        }
    }
}

fn new_tester() -> String {
    (0..8)
        .map(|_| TESTER_ALPHABET[random_below(TESTER_ALPHABET.len() as u8) as usize] as char)
        .collect()
}

fn valid_tester(tester: &str) -> bool {
    tester.len() == 8 && tester.bytes().all(|b| TESTER_ALPHABET.contains(&b))
}

/// The display form `7F3K-92QD` of a stored tester number.
pub fn tester_display(tester: &str) -> String {
    if tester.len() == 8 {
        format!("{}-{}", &tester[..4], &tester[4..])
    } else {
        tester.to_owned()
    }
}

// --- local time (the host passes the UTC offset) -------------------------------------------

/// Days since the Unix epoch for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date for a count of days since the Unix epoch.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn local_days(ms: u64, offset_secs: i32) -> i64 {
    (ms as i64 + i64::from(offset_secs) * 1000).div_euclid(DAY_MS)
}

/// `YYYY-MM-DD` on the local clock for a wall time in milliseconds since the Unix epoch (UTC).
pub(crate) fn day_string(ms: u64, offset_secs: i32) -> String {
    let (y, m, d) = civil_from_days(local_days(ms, offset_secs));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Seconds since local midnight for a wall time.
fn secs_of_day(ms: u64, offset_secs: i32) -> u64 {
    (ms as i64 + i64::from(offset_secs) * 1000).rem_euclid(DAY_MS) as u64 / 1000
}

/// Whole seconds after a row day's local midnight for a wall time. A receipt on a following
/// day (a probe planned late at night) passes 86400, up to the four days the format allows.
/// A time outside that, possible after a change of UTC offset, is cut to the nearest end:
/// use [`secs_in_row`] where two times are compared.
// iroh trial (D-97): also used for direct-check report rows; remove with direct_check.rs.
pub(crate) fn secs_on(day: &str, ms: u64, offset_secs: i32) -> i64 {
    match local_ms(day, 0, offset_secs) {
        Some(midnight) => ((ms as i64 - midnight as i64) / 1000).clamp(0, 4 * 86_400),
        None => (secs_of_day(ms, offset_secs) as i64).clamp(0, 4 * 86_400),
    }
}

/// The times of one sent row, as [`secs_on`] counts them. A new UTC offset can put them
/// before the row day's midnight: all then move by the same amount, so that no delay between
/// them changes.
fn secs_in_row<const N: usize>(
    day: &str,
    times: [Option<u64>; N],
    offset_secs: i32,
) -> [Option<i64>; N] {
    let Some(midnight) = local_ms(day, 0, offset_secs) else {
        return times.map(|at| at.map(|at| secs_on(day, at, offset_secs)));
    };
    let secs = times.map(|at| at.map(|at| (at as i64 - midnight as i64).div_euclid(1000)));
    let first = secs.iter().flatten().copied().min().unwrap_or(0);
    let last = secs.iter().flatten().copied().max().unwrap_or(0);
    let shift = if first < 0 {
        -first
    } else {
        (4 * 86_400 - last).min(0)
    };
    secs.map(|at| at.map(|at| (at + shift).clamp(0, 4 * 86_400)))
}

/// The UTC millisecond at which a local second of `day` (a `YYYY-MM-DD` string) falls.
// iroh trial (D-97): also used by direct_check tests; remove with direct_check.rs.
pub(crate) fn local_ms(day: &str, secs: u64, offset_secs: i32) -> Option<u64> {
    let mut parts = day.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let ms = days_from_civil(y, m, d) * DAY_MS + secs as i64 * 1000 - i64::from(offset_secs) * 1000;
    u64::try_from(ms).ok()
}

/// The UTC offset as `+05:30` / `-04:00` for the report.
fn offset_string(offset_secs: i32) -> String {
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let abs = offset_secs.unsigned_abs();
    format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60)
}

/// The planned time of one window for one contact on one day: a pseudo-random second inside the
/// window, derived from the contact, the day and the window so it survives restarts unstated.
fn planned_secs(contact: &NodeId, day: &str, window: usize) -> u64 {
    let (start, end) = WINDOWS[window];
    let mut hash = Sha256::new();
    hash.update(b"pathweft/check/window/v1");
    hash.update(contact.as_bytes());
    hash.update(day.as_bytes());
    hash.update([window as u8]);
    let digest = hash.finalize();
    let span = end - start;
    start + u64::from(u16::from_be_bytes([digest[0], digest[1]])) % span
}

// --- the saved state --------------------------------------------------------------------------

mod hex_key {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(key: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(key))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 64
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(de::Error::custom("expected 64 lowercase hex characters"));
        }
        let mut out = [0_u8; 32];
        hex::decode_to_slice(&text, &mut out).map_err(de::Error::custom)?;
        Ok(out)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    tester: String,
    #[serde(with = "hex_key")]
    upload_key: [u8; 32],
}

/// What the host says about the phone now. A value it does not have is left as stored.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceValues {
    pub utc_offset_secs: i32,
    #[serde(default)]
    pub phone_model: Option<String>,
    #[serde(default)]
    pub android_version: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    android: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app: Option<String>,
    #[serde(default)]
    utc_offset_secs: i32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peer_tester: Option<String>,
    /// We have sent `on` (or an answer to one) since we last turned on.
    #[serde(default)]
    we_on: bool,
    #[serde(default)]
    peer_on: bool,
    #[serde(default)]
    peer_off: bool,
    /// An `on` still has to go out (the first one, or an answer to theirs).
    #[serde(default)]
    need_on: bool,
    /// The `on` still to send is an answer to theirs.
    #[serde(default, skip_serializing_if = "is_false")]
    on_answer: bool,
    /// The `on` in flight: its outbox message id and the local day it was queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_on: Option<PendingSend>,
    /// Earliest local day an expired `on` may be retried (backed off: 1, 3, 7 days).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    on_retry_day: Option<String>,
    /// Number of expired/cancelled `on` attempts in a row, for retry backoff (M2).
    /// Kept only so a 0.3.17 store loads; cleared on load and no longer used for pacing.
    #[serde(default)]
    on_retry_count: u8,
    /// When the last `on` to this contact was queued (fair order: least recent first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_on_try_ms: Option<u64>,
    /// Earliest time an expired `on` may be retried (6 hours; cleared when a nearby
    /// route newly appears or the contact contacts us).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    on_next_try_ms: Option<u64>,
    /// The local day `on_attempts_today` belongs to, and how many `on`s went out that day.
    #[serde(default)]
    on_attempt_day: String,
    #[serde(default)]
    on_attempts_today: u32,
    /// Whether a nearby route to this contact existed at the last pass (a false-to-true
    /// change means a nearby route newly appeared).
    #[serde(default)]
    had_nearby_route: bool,
    /// Whether the `on` in `pending_on` is an answer (answers have their own places).
    #[serde(default, skip_serializing_if = "is_false")]
    pending_on_answer: bool,
    /// Whether any way to this contact existed at the last pass (a false-to-true change
    /// clears the retry wait, like a newly appeared nearby route).
    #[serde(default)]
    had_way: bool,
    #[serde(default)]
    next_seq: u64,
    /// The same for button probes, counted from `BUTTON_SEQ_BASE`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    button_next_seq: u64,
    /// The local day `prog_mask` belongs to, and which of its windows are done.
    #[serde(default)]
    prog_day: String,
    #[serde(default)]
    prog_mask: u8,
    /// Due windows of `prog_day` that a waiting button test held back (D-101).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    held_mask: u8,
    /// The outbox message id of the probe still waiting for this contact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    waiting_probe: Option<Uuid>,
    /// `queued_ms` of the test the newest press is about (D-101): its own, or the one that was
    /// still waiting then, of the button or of the daily programme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    button_test_ms: Option<u64>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingSend {
    message_id: Uuid,
    day: String,
    /// When it was queued. Zero in a 0.3.17 store (which stored only the day); such a
    /// pending `on` is treated as already aged out, so no old long wait survives a load.
    #[serde(default)]
    queued_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SentRow {
    /// Internal only (never in the report): the contact this probe went to.
    peer: NodeId,
    to_tester: String,
    seq: u64,
    planned: u64,
    queued_ms: u64,
    day: String,
    message_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    left_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    over: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    internet_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt_ms: Option<u64>,
    #[serde(default)]
    tries: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
    /// `delivered`, `expired` or `skipped` once final.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<String>,
    #[serde(default)]
    reported: bool,
    /// `button` for a test sent with the button (D-101); `queued_ms` is then the time of the
    /// press. Absent for the daily probes, whose rows stay as older versions wrote them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<String>,
}

impl SentRow {
    fn is_button(&self) -> bool {
        self.by.is_some()
    }

    /// A daily probe that was not sent, and why.
    fn skipped(
        peer: NodeId,
        to_tester: String,
        seq: u64,
        (day, planned): (String, u64),
        queued_ms: u64,
        reason: &str,
    ) -> Self {
        Self {
            peer,
            to_tester,
            seq,
            planned,
            queued_ms,
            day,
            message_id: Uuid::nil(),
            left_ms: None,
            over: None,
            internet_ms: None,
            receipt_ms: None,
            tries: 0,
            last_error: Some(reason.into()),
            result: Some("skipped".into()),
            reported: false,
            by: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GotRow {
    from: NodeId,
    from_tester: String,
    seq: u64,
    at_ms: u64,
    day: String,
    #[serde(default)]
    reported: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PhoneRow {
    at_ms: u64,
    day: String,
    /// `app_started`, or the internet reason such as `roaming`.
    event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    internet: Option<String>,
    #[serde(default)]
    reported: bool,
}

// What leaves the phone, row by row. A new field needs a new text for the owner
// first (question and privacy pages): see `every_sent_field_has_been_named`.
fn sent_value(row: &SentRow, offset: i32) -> Value {
    let [queued, left, receipt] = secs_in_row(
        &row.day,
        [Some(row.queued_ms), row.left_ms, row.receipt_ms],
        offset,
    );
    let mut value = json!({
        "to": row.to_tester,
        "seq": row.seq,
        "day": row.day,
        "planned": row.planned,
        "queued": queued,
        "tries": row.tries,
        "result": row.result.clone().unwrap_or_default(),
    });
    if let Some(left) = left {
        value["left"] = json!(left);
    }
    if let Some(over) = &row.over {
        value["over"] = json!(over);
    }
    if let Some(receipt) = receipt {
        value["receipt"] = json!(receipt);
    }
    if let Some(error) = &row.last_error {
        value["failure"] = json!(error);
    }
    if let Some(by) = &row.by {
        value["by"] = json!(by);
    }
    value
}

fn got_value(row: &GotRow, offset: i32) -> Value {
    json!({"from": row.from_tester, "seq": row.seq, "day": row.day,
           "at": secs_on(&row.day, row.at_ms, offset)})
}

fn phone_value(row: &PhoneRow, offset: i32) -> Value {
    if let Some(internet) = &row.internet {
        json!({"day": row.day, "at": secs_on(&row.day, row.at_ms, offset),
               "internet": internet})
    } else {
        json!({"day": row.day, "at": secs_on(&row.day, row.at_ms, offset),
               "event": row.event})
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingReport {
    id: String,
    tester: String,
    #[serde(with = "storage::base64_bytes")]
    sealed: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OffSend {
    to: NodeId,
    tester: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u8,
    owner: NodeId,
    #[serde(default)]
    on: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credentials: Option<Credentials>,
    /// Deletions the server has not confirmed yet (FIFO, bounded). The number and upload key
    /// survive only while listed here, and a later switch-on or second delete keeps earlier ones.
    #[serde(default)]
    pending_deletes: Vec<Credentials>,
    #[serde(default)]
    device: DeviceInfo,
    /// Set when a new UTC offset moved the local date back: no daily window is planned until
    /// the local date is this day again, so none runs twice. With the time it was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    windows_from: Option<(String, u64)>,
    #[serde(default)]
    pairs: BTreeMap<NodeId, Pair>,
    #[serde(default)]
    sent: Vec<SentRow>,
    #[serde(default)]
    got: Vec<GotRow>,
    #[serde(default)]
    phone: Vec<PhoneRow>,
    #[serde(default)]
    reports: Vec<PendingReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_report: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_report_day: Option<String>,
    #[serde(default)]
    reports_today: u32,
    #[serde(default)]
    reports_day: String,
    /// Report ids used per local day (`day -> count`), kept for about ten days. The legacy
    /// `reports_today`/`reports_day` pair above is the same count for one day in older
    /// stores; `report_count_for` takes the larger of the two, so a store saved before this
    /// field existed still never reuses an id.
    #[serde(default)]
    report_ids_used: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_upload_ms: Option<u64>,
    #[serde(default)]
    off_sends: Vec<OffSend>,
    /// The local day an `off` answer was last sent to a contact (the once-a-day pacing of
    /// answers from a phone whose switch is off). Kept across switch-offs; it is not a log row.
    #[serde(default)]
    off_replies: BTreeMap<NodeId, String>,
    /// `off` notes queued in the outbox and still waiting, by contact (answers have their
    /// own places; this counts them).
    #[serde(default)]
    off_waiting: BTreeMap<NodeId, Uuid>,
    /// Button tests not queued yet, by contact, with the time of the press (D-101): they wait
    /// for a way to the contact and a free probe place, for 24 hours.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    later_button: BTreeMap<NodeId, u64>,
    /// The newest press of the button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_button_press_ms: Option<u64>,
}

impl Stored {
    fn fresh(owner: NodeId) -> Self {
        Self {
            version: STORE_VERSION,
            owner,
            on: false,
            credentials: None,
            pending_deletes: Vec::new(),
            device: DeviceInfo::default(),
            windows_from: None,
            pairs: BTreeMap::new(),
            sent: Vec::new(),
            got: Vec::new(),
            phone: Vec::new(),
            reports: Vec::new(),
            last_report: None,
            last_report_day: None,
            reports_today: 0,
            reports_day: String::new(),
            report_ids_used: BTreeMap::new(),
            last_upload_ms: None,
            off_sends: Vec::new(),
            off_replies: BTreeMap::new(),
            off_waiting: BTreeMap::new(),
            later_button: BTreeMap::new(),
            last_button_press_ms: None,
        }
    }
}

impl Stored {
    /// Store the phone values; true if anything changed. An offset that moves the local date
    /// back holds the daily windows until the date is back where it was.
    fn set_device(&mut self, now: u64, values: &DeviceValues) -> bool {
        let mut changed = false;
        let offset = values.utc_offset_secs;
        if self.device.utc_offset_secs != offset {
            let before = day_string(now, self.device.utc_offset_secs);
            let after = day_string(now, offset);
            if self.on && after < before {
                let day = self
                    .windows_from
                    .take()
                    .map(|(day, _)| day)
                    .max(Some(before));
                self.windows_from = day.map(|day| (day, now));
            }
            self.device.utc_offset_secs = offset;
            changed = true;
        }
        for (stored, value) in [
            (&mut self.device.phone, &values.phone_model),
            (&mut self.device.android, &values.android_version),
            (&mut self.device.app, &values.app_version),
        ] {
            let Some(value) = value else { continue };
            let value: String = value.chars().take(MAX_DEVICE_FIELD_CHARS).collect();
            if stored.as_ref() != Some(&value) {
                *stored = Some(value);
                changed = true;
            }
        }
        changed
    }

    fn validate(&self, owner: NodeId) -> Result<()> {
        ensure!(self.version == STORE_VERSION, "check state version");
        ensure!(self.owner == owner, "check state owner");
        ensure!(
            self.sent.len() + self.got.len() + self.phone.len() <= MAX_ROWS,
            "check state rows"
        );
        ensure!(self.pairs.len() <= 512, "check state pairs");
        ensure!(self.later_button.len() <= 512, "check state button tests");
        ensure!(
            self.reports.len() <= MAX_REPORTS_WAITING,
            "check state reports"
        );
        ensure!(
            self.pending_deletes.len() <= MAX_PENDING_DELETES,
            "check state pending deletes"
        );
        ensure!(
            self.report_ids_used.len() <= MAX_REPORT_DAYS,
            "check state report days"
        );
        if let Some(credentials) = &self.credentials {
            ensure!(valid_tester(&credentials.tester), "check tester");
        }
        for credentials in &self.pending_deletes {
            ensure!(valid_tester(&credentials.tester), "check tester");
        }
        Ok(())
    }

    fn rows(&self) -> usize {
        self.sent.len() + self.got.len() + self.phone.len()
    }

    /// How many report ids were used on `day`: the per-day map, or the legacy counter for
    /// that day in stores saved before the map existed, whichever is larger.
    fn report_count_for(&self, day: &str) -> u32 {
        let from_map = self.report_ids_used.get(day).copied().unwrap_or(0);
        let legacy = if self.reports_day == day {
            self.reports_today
        } else {
            0
        };
        from_map.max(legacy)
    }

    /// Keep at most `MAX_REPORT_DAYS` days of used report ids, oldest first. There is no
    /// date cutoff: a clock jump of more than ten days must not forget ids used earlier.
    /// The day being built (`today`) is never the entry dropped by the cap.
    fn prune_report_days(&mut self, today: &str) {
        while self.report_ids_used.len() > MAX_REPORT_DAYS {
            let Some(victim) = self
                .report_ids_used
                .keys()
                .find(|day| day.as_str() != today)
                .cloned()
            else {
                break;
            };
            self.report_ids_used.remove(&victim);
        }
    }

    /// Older stores kept the count for one day in `reports_day`/`reports_today` only. Copy
    /// that into the per-day map (taking the maximum) so the map is authoritative from the
    /// first load on; called once after validation, which the copy keeps true (the cap
    /// prune above protects the copied day).
    fn takeover_legacy_counter(&mut self) {
        if !self.reports_day.is_empty() && self.reports_today > 0 {
            let entry = self
                .report_ids_used
                .entry(self.reports_day.clone())
                .or_insert(0);
            *entry = (*entry).max(self.reports_today);
            let day = self.reports_day.clone();
            self.prune_report_days(&day);
        }
    }

    /// A 0.3.17 store must load without keeping its long waits: drop the 1/3/7-day retry
    /// day and count, and drop a pending `on` that carries no queue time (the old form),
    /// so the contact is simply tried again on the next pass that has a way to it. A
    /// pending `on` written by this code has a queue time and is kept.
    fn clear_legacy_on_waits(&mut self) {
        for pair in self.pairs.values_mut() {
            pair.on_retry_day = None;
            pair.on_retry_count = 0;
            if pair
                .pending_on
                .as_ref()
                .is_some_and(|pending| pending.queued_ms == 0)
            {
                // 0.3.17 set `we_on` at queueing time, so neither it nor the cleared
                // `need_on`/`on_answer` can be trusted for a note still pending then:
                // always ask again, as an answer exactly when the peer's `on` had
                // arrived (`peer_on`), and never claim `we_on` before it is delivered.
                pair.pending_on = None;
                pair.pending_on_answer = false;
                pair.need_on = true;
                pair.on_answer = pair.peer_on;
                pair.we_on = false;
            }
        }
    }

    /// Drop log rows older than seven days, then rows past the hard cap: those of button tests
    /// first (D-101), and the oldest first.
    fn prune(&mut self, now_ms: u64) {
        let cutoff = now_ms.saturating_sub(7 * DAY_MS as u64);
        self.sent.retain(|row| row.queued_ms >= cutoff);
        self.got.retain(|row| row.at_ms >= cutoff);
        self.phone.retain(|row| row.at_ms >= cutoff);
        while self.rows() > MAX_ROWS {
            let sent = self.sent.iter().enumerate();
            let got = self.got.iter().enumerate();
            let phone = self.phone.iter().enumerate();
            let (_, _, list, index) = sent
                .map(|(i, r)| (!r.is_button(), r.queued_ms, 0, i))
                .chain(got.map(|(i, r)| (r.seq < BUTTON_SEQ_BASE, r.at_ms, 1, i)))
                .chain(phone.map(|(i, r)| (true, r.at_ms, 2, i)))
                .min()
                .expect("a row exists");
            match list {
                0 => drop(self.sent.remove(index)),
                1 => drop(self.got.remove(index)),
                _ => drop(self.phone.remove(index)),
            }
        }
    }
}

/// The outer JSON of the sealed file: the sealed state of this module as base64.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OuterFile {
    version: u8,
    owner: NodeId,
    #[serde(with = "storage::base64_bytes")]
    sealed: Vec<u8>,
}

/// The check state of one node: the stored rows behind a lock, the effective owner key and the
/// wake-up for the check pass. Nothing secret is ever printed: `Debug` shows counts only.
pub(crate) struct CheckState {
    path: PathBuf,
    owner: NodeId,
    owner_public: Mutex<Option<PublicKey>>,
    inner: Mutex<CheckInner>,
    pub(crate) wake: Notify,
    pass_lock: tokio::sync::Mutex<()>,
    /// Tests only: the node's own check loop makes no passes.
    #[cfg(test)]
    loop_held: std::sync::atomic::AtomicBool,
    /// Outbox message ids the internet publisher first reported as waiting for the recipient,
    /// with the wall time in seconds. Memory only; the pass folds them into the sent rows.
    internet_seen: Mutex<BTreeMap<Uuid, u64>>,
    /// Recently handled check message ids, so a lost receipt over the internet can still be
    /// answered after the inbox row is forgotten. Memory only, bounded.
    receipted: Mutex<VecDeque<(NodeId, Uuid)>>,
    /// Contacts internet chat is set up with, working now or not (told by the host; D-101).
    internet_bindings: Mutex<BTreeSet<NodeId>>,
    #[cfg(test)]
    pub(crate) sent_counts: Mutex<BTreeMap<NodeId, usize>>,
    #[cfg(test)]
    pub(crate) heard_scans: std::sync::atomic::AtomicUsize,
    #[cfg(any(test, feature = "test-support"))]
    now_override: Mutex<Option<u64>>,
    #[cfg(any(test, feature = "test-support"))]
    hook2_off: AtomicBool,
}

struct CheckInner {
    stored: Stored,
    /// The file was damaged or unreadable: the feature is off and stays off.
    damaged: bool,
}

impl fmt::Debug for CheckState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.lock().unwrap();
        f.debug_struct("CheckState")
            .field("on", &inner.stored.on)
            .field("damaged", &inner.damaged)
            .field("pairs", &inner.stored.pairs.len())
            .field("rows", &inner.stored.rows())
            .finish_non_exhaustive()
    }
}

impl CheckState {
    fn path_for(control: &Path) -> Result<PathBuf> {
        storage::state_path(control, ".check/state.json")
    }

    /// Open the sealed file if there is one. A damaged or unreadable file switches the feature
    /// off cleanly; it never fails the node.
    pub(crate) fn open(
        control: &Path,
        owner: NodeId,
        identity: &Identity,
        key_override: Option<PublicKey>,
    ) -> Arc<Self> {
        let path = Self::path_for(control).unwrap_or_else(|_| control.to_path_buf());
        let (stored, damaged) = match Self::load(&path, owner, identity) {
            Ok(Some(stored)) => (stored, false),
            Ok(None) => (Stored::fresh(owner), false),
            Err(_) => {
                let mut fresh = Stored::fresh(owner);
                fresh.on = false;
                (fresh, true)
            }
        };
        let public = key_override.or_else(|| OWNER_KEY.and_then(|s| s.parse::<PublicKey>().ok()));
        Arc::new(Self {
            path,
            owner,
            owner_public: Mutex::new(public),
            inner: Mutex::new(CheckInner { stored, damaged }),
            wake: Notify::new(),
            pass_lock: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            loop_held: Default::default(),
            internet_seen: Mutex::new(BTreeMap::new()),
            receipted: Mutex::new(VecDeque::new()),
            internet_bindings: Mutex::new(BTreeSet::new()),
            #[cfg(test)]
            sent_counts: Mutex::new(BTreeMap::new()),
            #[cfg(test)]
            heard_scans: Default::default(),
            #[cfg(any(test, feature = "test-support"))]
            now_override: Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            hook2_off: AtomicBool::new(false),
        })
    }

    fn load(path: &Path, owner: NodeId, identity: &Identity) -> Result<Option<Stored>> {
        let outer: Option<OuterFile> = storage::read_private_json(path, MAX_STORE_BYTES)?;
        let Some(outer) = outer else {
            return Ok(None);
        };
        ensure!(outer.version == STORE_VERSION, "check state version");
        ensure!(outer.owner == owner, "{}", storage::OLDER_IDENTITY);
        let plain = identity
            .open_at_rest(STORE_LABEL, &outer.sealed)
            .context("check state failed authentication")?;
        let mut stored: Stored = serde_json::from_slice(&plain)?;
        stored.validate(owner)?;
        stored.takeover_legacy_counter();
        stored.clear_legacy_on_waits();
        Ok(Some(stored))
    }

    /// Seal and save the stored state. The caller holds the inner lock.
    fn save_inner(&self, identity: &Identity, stored: &Stored) -> Result<()> {
        let plain = pathweft_core::to_zeroizing_json(stored)?;
        let sealed = identity.seal_at_rest(STORE_LABEL, &plain)?;
        let outer = OuterFile {
            version: STORE_VERSION,
            owner: self.owner,
            sealed,
        };
        let bytes = serde_json::to_vec(&outer)?;
        storage::write_private_state(&self.path, self.owner, &bytes, MAX_STORE_BYTES)
    }

    /// Save after a change; prunes first so the row bound can never be exceeded on disk (L3).
    /// A failed save switches the feature off rather than failing the caller. Caller holds inner.
    fn save_locked(&self, identity: &Identity, inner: &mut CheckInner) {
        if inner.damaged {
            return;
        }
        inner.stored.prune(self.now());
        if self.save_inner(identity, &inner.stored).is_err() {
            inner.damaged = true;
            inner.stored.on = false;
        }
    }

    /// Whether an owner key is installed (callers combine it with their own `damaged` flag;
    /// never lock the inner mutex from under its guard).
    fn has_key(&self) -> bool {
        self.owner_public.lock().unwrap().is_some()
    }

    /// Install an injected owner public key (tests and the Android host's start settings) before
    /// the node serves anything. The built-in [`OWNER_KEY`] applies when none is injected.
    pub(crate) fn set_key(&self, public: PublicKey) {
        *self.owner_public.lock().unwrap() = Some(public);
    }

    fn now(&self) -> u64 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(now) = *self.now_override.lock().unwrap() {
            return now;
        }
        crate::outbox::now_ms().unwrap_or(0)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_now(&self, now: u64) {
        *self.now_override.lock().unwrap() = Some(now);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_hook2_off(&self, off: bool) {
        self.hook2_off.store(off, Ordering::Relaxed);
    }

    /// The hook-2 filter allows a check AppText over the internet unless a test turned the
    /// hook off to stand in for an older build.
    pub(crate) fn hook2_allows(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        {
            !self.hook2_off.load(Ordering::Relaxed)
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            true
        }
    }
}

// --- wire messages ----------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct WireMsg {
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tester: Option<String>,
    #[serde(default, skip_serializing_if = "is_false_opt")]
    answer: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    planned: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pad: Option<String>,
    // iroh trial (D-97): direct-check messages carry extra fields
    // (run/at_ms/key/by/reason) in their own text shape; unknown fields are
    // already ignored here, so WireMsg itself needs none.
}

fn is_false_opt(value: &Option<bool>) -> bool {
    *value != Some(true)
}

/// The JSON text of a check message, padded to a random length of 20 to 200 characters.
fn wire_text(
    kind: &str,
    tester: &str,
    answer: bool,
    seq: Option<u64>,
    planned: Option<u64>,
) -> String {
    let mut msg = WireMsg {
        kind: kind.to_owned(),
        tester: Some(tester.to_owned()),
        answer: Some(answer),
        seq,
        planned,
        pad: None,
    };
    let base = serde_json::to_string(&msg).unwrap_or_default();
    let target = 20 + usize::from(random_below(181));
    let pad_len = target.saturating_sub(base.len() + 11);
    if pad_len > 0 {
        msg.pad = Some("p".repeat(pad_len));
    }
    serde_json::to_string(&msg).unwrap_or(base)
}

fn failure_name(failure: Failure) -> &'static str {
    match failure {
        Failure::NoRoute => "no_route",
        Failure::RecipientNotPinned => "recipient_not_pinned",
        Failure::GroupLinkUnavailable => "group_link_unavailable",
        Failure::ConnectFailed => "connect_failed",
        Failure::WriteFailed => "write_failed",
        Failure::ReceiptTimeout => "receipt_timeout",
        Failure::Interrupted => "interrupted",
        Failure::QuerySendFailed => "query_send_failed",
        Failure::RedeliverySendFailed => "redelivery_send_failed",
        Failure::MailboxUnavailable => "mailbox_unavailable",
        Failure::MailboxFull => "mailbox_full",
        Failure::ReencryptionFailed => "reencryption_failed",
    }
}

fn over_name(over: crate::outbox::Over) -> &'static str {
    match over {
        crate::outbox::Over::Bluetooth => "bluetooth",
        crate::outbox::Over::Lan => "lan",
        crate::outbox::Over::Other | crate::outbox::Over::Fixed | crate::outbox::Over::Mailbox => {
            "other"
        }
    }
}

struct ProbeAction {
    to: NodeId,
    to_tester: String,
    seq: u64,
    day: String,
    planned: u64,
    /// The time of the press, for a button test (D-101).
    button: Option<u64>,
}

/// One `on` to queue: an answer (its own list) or a first note (the other list).
struct OnAction {
    to: NodeId,
}

/// A first `on` that may go out now, with what decides its turn.
struct FirstNote {
    to: NodeId,
    nearby: bool,
    attempts_today: u32,
    last_try_ms: u64,
}

impl State {
    /// The contacts the check may involve: pinned one-to-one contacts, not blocked, not
    /// group-only senders. Sorted for a stable order.
    fn check_contacts(&self) -> Vec<NodeId> {
        let mut contacts: Vec<NodeId> = self
            .contacts
            .read()
            .unwrap()
            .keys()
            .copied()
            .filter(|id| {
                *id != self.identity.id() && !self.is_blocked(id) && !self.is_scoped_sender(id)
            })
            .collect();
        contacts.sort();
        contacts
    }

    /// Whether there is a way to `id` right now: a current nearby route (the node's
    /// `nearby_route`: a direct hop or a discovery link), or an internet way for an
    /// ordinary text (the node's `internet_text_way`: a binding for that pinned contact
    /// with a relay target; no group capability bit needed, unlike `internet_membership`).
    /// First `on` notes go only where this holds; answers are not gated by it.
    pub(crate) fn check_has_way(&self, id: &NodeId) -> bool {
        self.nearby_route(id) || self.internet_text_way(*id)
    }

    /// Refuse the reserved channel for an ordinary caller. Called at every send/read entry
    /// point outside this module (delivery check (D-94)).
    pub(crate) fn refuse_check_channel(&self, channel: &AppChannel) -> Result<()> {
        ensure!(
            !is_check_channel(channel),
            "the delivery check channel is reserved and cannot be used by other callers"
        );
        Ok(())
    }

    /// As above for an outbox id: refuse cancelling or forgetting a check entry by id.
    pub(crate) fn refuse_check_entry(&self, id: Uuid) -> Result<()> {
        if let Some(Some(channel)) = self.outbox.lock().unwrap().channel_of_entry(id)
            && is_check_channel(&channel)
        {
            bail!("the delivery check channel is reserved and cannot be used by other callers");
        }
        Ok(())
    }

    /// The host tells which contacts internet chat is set up with (delivery check (D-101)).
    pub(crate) fn set_internet_bindings(&self, peers: BTreeSet<NodeId>) {
        *self.check.internet_bindings.lock().unwrap() = peers;
    }

    /// Note that the internet publisher first reported this outbox entry as waiting for the
    /// recipient (delivery check (D-94)): the smallest correct way to time an internet `left`,
    /// since the node otherwise never learns it (see the module note in the publisher).
    pub(crate) fn check_internet_published(&self, id: Uuid, now_secs: u64) {
        let mut seen = self.check.internet_seen.lock().unwrap();
        if seen.len() >= 2048 {
            seen.clear();
        }
        seen.entry(id).or_insert(now_secs);
    }

    /// Handle one validated check text from a pinned contact. Synchronous: it only updates the
    /// saved state and leaves the answers to the check pass. The caller has already saved the
    /// message in the inbox (so a duplicate is recognised) and forgets it right after this.
    fn check_handle(&self, source: NodeId, text: &str) {
        let Ok(msg) = serde_json::from_str::<WireMsg>(text) else {
            return;
        };
        if self.contact(&source).is_none()
            || self.is_blocked(&source)
            || self.is_scoped_sender(&source)
        {
            return;
        }
        // iroh trial (D-97): direct-check kinds go to direct_check.rs; remove with it.
        if matches!(
            msg.kind.as_str(),
            "direct_on" | "direct_off" | "direct_ask" | "direct_ready"
        ) {
            self.direct_handle(source, text);
            return;
        }
        let now = self.check.now();
        let mut inner = self.check.inner.lock().unwrap();
        if inner.damaged {
            return;
        }
        let stored = &mut inner.stored;
        let offset = stored.device.utc_offset_secs;
        let valid_tester = msg.tester.as_deref().filter(|t| valid_tester(t));
        if !stored.on {
            // Switch off (or never touched): consume and forget. A probe is also answered with
            // `off`, at most once a day per contact.
            if msg.kind == "probe" {
                let day = day_string(now, offset);
                stored.off_replies.retain(|_, d| d == &day);
                if stored.off_replies.get(&source) != Some(&day) {
                    stored.off_replies.insert(source, day);
                    let tester = stored
                        .credentials
                        .as_ref()
                        .map(|c| c.tester.clone())
                        .unwrap_or_default();
                    if !stored.off_sends.iter().any(|o| o.to == source)
                        && stored.off_sends.len() < 256
                    {
                        stored.off_sends.push(OffSend { to: source, tester });
                    }
                    self.check.save_locked(&self.identity, &mut inner);
                    self.check.wake.notify_one();
                }
            }
            return;
        }
        let pair = stored.pairs.entry(source).or_default();
        match msg.kind.as_str() {
            "on" => {
                // Any valid `on` proves the contact is there: clear its wait.
                pair.on_next_try_ms = None;
                pair.on_retry_day = None;
                pair.on_retry_count = 0;
                if let Some(tester) = valid_tester {
                    pair.peer_tester = Some(tester.to_owned());
                }
                pair.peer_on = true;
                pair.peer_off = false;
                if msg.answer == Some(true) {
                    // An answer proves our `on` arrived; never answer an answer.
                    if pair.pending_on.is_none() {
                        pair.we_on = true;
                    }
                } else {
                    // Every `on` that is not an answer is answered.
                    pair.need_on = true;
                    pair.on_answer = true;
                }
            }
            "off" => {
                if let Some(tester) = valid_tester {
                    pair.peer_tester = Some(tester.to_owned());
                }
                pair.peer_off = true;
                pair.peer_on = false;
            }
            "probe" => {
                let Some(seq) = msg.seq else { return };
                if let Some(tester) = valid_tester {
                    pair.peer_tester = Some(tester.to_owned());
                    pair.peer_on = true;
                    pair.peer_off = false;
                }
                let Some(from_tester) = valid_tester
                    .map(str::to_owned)
                    .or_else(|| pair.peer_tester.clone())
                else {
                    return;
                };
                // Any valid probe proves the contact is there: clear its wait.
                pair.on_next_try_ms = None;
                pair.on_retry_day = None;
                pair.on_retry_count = 0;
                if !stored.got.iter().any(|row| {
                    row.from == source && row.from_tester == from_tester && row.seq == seq
                }) {
                    stored.got.push(GotRow {
                        from: source,
                        from_tester,
                        seq,
                        at_ms: now,
                        day: day_string(now, offset),
                        reported: false,
                    });
                }
            }
            _ => return,
        }
        self.check.save_locked(&self.identity, &mut inner);
        self.check.wake.notify_one();
    }

    /// Consume one inbox message if it is on the reserved channel, leaving it in the inbox
    /// until the caller finishes minting and sending its receipt, then calls [`Self::check_forget`].
    pub(crate) fn check_intercept_keep(
        &self,
        source: NodeId,
        id: Uuid,
        channel: Option<&AppChannel>,
        text: Option<&str>,
    ) -> bool {
        let is_check = match channel {
            Some(channel) => is_check_channel(channel),
            None => self
                .inbox
                .lock()
                .unwrap()
                .channel_of(id, source)
                .ok()
                .flatten()
                .is_some_and(|channel| is_check_channel(&channel)),
        };
        if !is_check {
            return false;
        }
        let owned;
        let text = match text {
            Some(text) => text,
            None => {
                let check = check_channel();
                match self.inbox.lock().unwrap().read(
                    id,
                    Some(source),
                    &self.identity,
                    Scope::Owner(Some(&check)),
                ) {
                    Ok(value) => {
                        owned = value["text"].as_str().unwrap_or_default().to_owned();
                        &owned
                    }
                    Err(_) => "",
                }
            }
        };
        self.check_handle(source, text);
        let mut receipted = self.check.receipted.lock().unwrap();
        if !receipted.contains(&(source, id)) {
            if receipted.len() >= 512 {
                receipted.pop_front();
            }
            receipted.push_back((source, id));
        }
        true
    }

    /// Forget an already-handled reserved-channel message from the inbox once its receipt has
    /// been sent.
    pub(crate) fn check_forget(&self, source: NodeId, id: Uuid) {
        let check = check_channel();
        let _ = self
            .inbox
            .lock()
            .unwrap()
            .forget(id, Some(source), Scope::Owner(Some(&check)));
    }

    /// Whether a reserved-channel message from `source` with `id` was recently received here.
    pub(crate) fn check_was_received(&self, source: NodeId, id: Uuid) -> bool {
        self.check.receipted.lock().unwrap().contains(&(source, id))
    }

    /// Consume one inbox message if it is on the reserved channel: handle it, forget it and
    /// say `true` so the caller emits no event. Receipts flow as usual. The expiry sweep at
    /// startup calls the same handling for messages a crash left behind.
    pub(crate) fn check_intercept(
        &self,
        source: NodeId,
        id: Uuid,
        channel: Option<&AppChannel>,
        text: Option<&str>,
    ) -> bool {
        if !self.check_intercept_keep(source, id, channel, text) {
            return false;
        }
        self.check_forget(source, id);
        true
    }

    /// Startup cleanup (delivery check (D-94)): messages of this channel a crash left in the
    /// inbox are handled (when the switch is on) and forgotten, so none is ever shown or left
    /// for an app. With the switch off they are simply forgotten.
    pub(crate) fn check_startup_cleanup(&self) {
        // One `app_started` phone row per node start, while the switch is on.
        {
            let now = self.check.now();
            let mut inner = self.check.inner.lock().unwrap();
            if !inner.damaged && inner.stored.on {
                let offset = inner.stored.device.utc_offset_secs;
                inner.stored.phone.push(PhoneRow {
                    at_ms: now,
                    day: day_string(now, offset),
                    event: "app_started".into(),
                    internet: None,
                    reported: false,
                });
                inner.stored.prune(now);
                self.check.save_locked(&self.identity, &mut inner);
            }
        }
        let check = check_channel();
        let entries = self
            .inbox
            .lock()
            .unwrap()
            .entries(Scope::Owner(Some(&check)));
        for entry in &entries {
            let (Some(id), Some(source)) = (
                entry["message_id"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok()),
                entry["source"]
                    .as_str()
                    .and_then(|s| s.parse::<NodeId>().ok()),
            ) else {
                continue;
            };
            let text = {
                let value = self.inbox.lock().unwrap().read(
                    id,
                    Some(source),
                    &self.identity,
                    Scope::Owner(Some(&check)),
                );
                value
                    .ok()
                    .and_then(|value| value["text"].as_str().map(str::to_owned))
            };
            if let Some(text) = text {
                self.check_handle(source, &text);
            }
            self.record_receipted(source, id);
        }
        if !entries.is_empty() {
            let _ = self.inbox.lock().unwrap().delete_channel(&check);
        }
    }

    fn record_receipted(&self, source: NodeId, id: Uuid) {
        let mut receipted = self.check.receipted.lock().unwrap();
        if !receipted.contains(&(source, id)) {
            if receipted.len() >= 512 {
                receipted.pop_front();
            }
            receipted.push_back((source, id));
        }
    }

    /// Queue one check message on the reserved channel (the module's own send path; ordinary
    /// callers are refused before they reach here). Existing delivery-check callers pass
    /// `PROBE_TTL_MS` (24 hours) exactly as before.
    // iroh trial (D-97): pub(crate) and the lifetime argument are for direct_check.rs.
    pub(crate) async fn check_queue(&self, to: NodeId, text: String, ttl_ms: u64) -> Result<Uuid> {
        self.refuse_blocked(&to)?;
        ensure!(
            self.contact(&to).is_some(),
            "recipient has no pinned contact key"
        );
        let channel = check_channel();
        let (summary, _) = self
            .queue_text_inner(
                to,
                Payload::AppText {
                    channel: channel.clone(),
                    text,
                },
                ttl_ms,
                pathweft_core::DEFAULT_HOPS,
                None,
                Some(channel),
            )
            .await?;
        let id: Uuid = summary["message_id"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .context("queued check message has no id")?;
        #[cfg(test)]
        {
            *self
                .check
                .sent_counts
                .lock()
                .unwrap()
                .entry(to)
                .or_insert(0) += 1;
        }
        Ok(id)
    }

    fn taking_part(pair: &Pair) -> bool {
        pair.we_on && pair.peer_on && !pair.peer_off && pair.peer_tester.is_some()
    }

    /// When each contact was last heard from, from records the node already keeps: receipts
    /// of our messages, messages received, and the check's own probes and receipts.
    fn check_last_heard(&self) -> BTreeMap<NodeId, u64> {
        #[cfg(test)]
        self.check.heard_scans.fetch_add(1, Ordering::Relaxed);
        let mut heard = self.outbox.lock().unwrap().contact_last_confirmed_ms();
        let mut add = |contact: NodeId, at: u64| {
            let slot = heard.entry(contact).or_insert(at);
            *slot = (*slot).max(at);
        };
        if let Ok(index) = self.inbox.lock().unwrap().personal_index() {
            for (contact, _, at) in index {
                add(contact, at);
            }
        }
        let inner = self.check.inner.lock().unwrap();
        for row in &inner.stored.got {
            add(row.from, row.at_ms);
        }
        for row in &inner.stored.sent {
            if let Some(at) = row.receipt_ms {
                add(row.peer, at);
            }
        }
        drop(inner);
        heard
    }

    /// One pass of the check: settle finished probes, schedule due probes and paced `on`/`off`
    /// sends, and build the daily report when one is due. Runs from the serve loop, from
    /// `check_next_upload`, and directly in tests.
    pub(crate) async fn check_pass(&self) {
        let guard = self.check.pass_lock.lock().await;
        self.check_pass_holding(guard).await;
    }

    /// The pass of the serve loop.
    pub(crate) async fn check_loop_pass(&self) {
        let guard = self.check.pass_lock.lock().await;
        // Looked at under the lock, so that a test that holds the loop and then takes the lock
        // knows that no pass of the loop follows.
        #[cfg(test)]
        if self.check.loop_held.load(Ordering::Relaxed) {
            return;
        }
        self.check_pass_holding(guard).await;
    }

    async fn check_pass_holding(&self, _guard: tokio::sync::MutexGuard<'_, ()>) {
        self.check_pass_inner().await;
        // iroh trial (D-97): the direct loop has no ticker; the 5 s check loop
        // wakes it after this pass when the trial has work (H1).
        self.direct_wake_if_needed();
    }

    async fn check_pass_inner(&self) {
        let mut direct_report_built = false; // iroh trial (D-97)
        let now = self.check.now();
        let contacts = self.check_contacts();
        let contact_set: BTreeSet<NodeId> = contacts.iter().copied().collect();
        // Ways to each contact, asked before the check lock is taken (see `check_has_way`).
        let ways: BTreeMap<NodeId, bool> = contacts
            .iter()
            .map(|contact| (*contact, self.check_has_way(contact)))
            .collect();
        let nearby: BTreeMap<NodeId, bool> = contacts
            .iter()
            .map(|contact| (*contact, self.nearby_route(contact)))
            .collect();
        let infos = self.outbox.lock().unwrap().check_entry_infos();
        let real_now = crate::outbox::now_ms().ok();
        let has_finished_outbox = infos.values().any(|info| {
            matches!(
                info.state,
                DeliveryState::Delivered | DeliveryState::Expired | DeliveryState::Cancelled
            ) || (info.state == DeliveryState::Unconfirmed
                && real_now.is_some_and(|real| real >= info.expires_at_ms))
        });
        let internet_seen = {
            let mut seen = self.check.internet_seen.lock().unwrap();
            std::mem::take(&mut *seen)
        };
        let mut probes: Vec<ProbeAction> = Vec::new();
        let mut answer_ons: Vec<OnAction> = Vec::new();
        let mut first_ons: Vec<FirstNote> = Vec::new();
        let offs: Vec<OffSend>;
        let today;
        let keep_outbox_ids: BTreeSet<Uuid>;
        {
            let mut inner = self.check.inner.lock().unwrap();
            if inner.damaged {
                return;
            }
            let stored = &mut inner.stored;
            // Settle waiting `off` notes first: they share the answers' places.
            let mut dirty = Self::check_resolve_off_waiting(stored, &infos, now);
            // H2: untouched/off nodes with nothing pending never write or create `.check/`.
            if !stored.on && stored.off_sends.is_empty() && stored.off_waiting.is_empty() {
                let _ = dirty;
                if dirty {
                    self.check.save_locked(&self.identity, &mut inner);
                }
                if has_finished_outbox {
                    drop(inner);
                    let _ = self
                        .outbox
                        .lock()
                        .unwrap()
                        .forget_finished_check_rows_except(&BTreeSet::new());
                }
                return;
            }
            let rows_before = stored.rows();
            stored.prune(now);
            if stored.rows() != rows_before {
                dirty = true;
            }
            let offs_before = stored.off_sends.len();
            stored.off_sends.retain(|o| contact_set.contains(&o.to));
            if stored.off_sends.len() != offs_before {
                dirty = true;
            }
            let offset = stored.device.utc_offset_secs;
            today = day_string(now, offset);
            // A new UTC offset moved the date back (`set_device`): the daily windows wait
            // for that day. A day further off than an offset can move is dropped, and so is one
            // set by a clock that has gone back more than an hour since (it was wrong).
            let latest = day_string(now + 2 * 86_400_000, offset);
            let waiting = stored.windows_from.as_ref().is_some_and(|(day, set_ms)| {
                *day > today && *day <= latest && now.saturating_add(3_600_000) >= *set_ms
            });
            if !waiting && stored.windows_from.take().is_some() {
                dirty = true;
            }
            if stored.on {
                let pairs_before = stored.pairs.len();
                stored.pairs.retain(|id, _| contact_set.contains(id));
                if stored.pairs.len() != pairs_before {
                    dirty = true;
                }
                for contact in &contacts {
                    let is_new = !stored.pairs.contains_key(contact);
                    let pair = stored.pairs.entry(*contact).or_default();
                    if is_new {
                        dirty = true;
                    }
                    if pair.peer_tester.is_none()
                        && !pair.we_on
                        && pair.pending_on.is_none()
                        && !pair.need_on
                    {
                        pair.need_on = true;
                        dirty = true;
                    }
                    // A way (nearby route or internet) that newly appears retries an
                    // expired `on` at once. Recording the change alone never saves.
                    let is_nearby = nearby.get(contact).copied().unwrap_or(false);
                    let is_way = ways.get(contact).copied().unwrap_or(false);
                    if (is_nearby && !pair.had_nearby_route) || (is_way && !pair.had_way) {
                        if pair.on_next_try_ms.take().is_some() {
                            dirty = true;
                        }
                        if pair.on_retry_day.take().is_some() || pair.on_retry_count != 0 {
                            dirty = true;
                        }
                        pair.on_retry_count = 0;
                    }
                    pair.had_nearby_route = is_nearby;
                    pair.had_way = is_way;
                    if pair.on_attempt_day != today {
                        pair.on_attempt_day.clone_from(&today);
                        pair.on_attempts_today = 0;
                        dirty = true;
                    }
                }
                dirty |= self.check_resolve_pending_on(stored, &infos, now, &today);
                // Counted before this pass frees places: tests that ran out together
                // with one still in line held them all the time it waited.
                let held_until_now = stored
                    .pairs
                    .values()
                    .filter(|pair| pair.waiting_probe.is_some())
                    .count();
                dirty |= self.check_finalise_sent(stored, &infos, &internet_seen, now);
                // Schedule probes (probes have their own waiting places; see the caps above).
                let tester = stored.credentials.as_ref().map(|c| c.tester.clone());
                let mut waiting_probes = stored
                    .pairs
                    .values()
                    .filter(|pair| pair.waiting_probe.is_some())
                    .count();
                if let Some(tester) = tester {
                    let _ = &tester;
                    // Contacts with a way now are scheduled first (then NodeId): with
                    // more contacts due in one window than probe places, a reachable
                    // contact still gets its probe in that window and the offline ones
                    // beyond the places are logged below as skipped (places full).
                    let button_waiting: BTreeSet<Uuid> = stored
                        .sent
                        .iter()
                        .filter(|row| row.is_button() && row.result.is_none())
                        .map(|row| row.message_id)
                        .collect();
                    for (contact, pair) in stored.pairs.iter_mut() {
                        if !waiting && pair.prog_day != today {
                            let all = u8::MAX;
                            Self::check_log_held(&mut stored.sent, contact, pair, all, now, offset);
                            pair.prog_day.clone_from(&today);
                            pair.prog_mask = 0;
                            pair.held_mask = 0;
                            dirty = true;
                        }
                    }
                    let mut order: Vec<NodeId> = stored.pairs.keys().copied().collect();
                    order.sort_by(|a, b| {
                        let wa = ways.get(a).copied().unwrap_or(false);
                        let wb = ways.get(b).copied().unwrap_or(false);
                        wb.cmp(&wa).then_with(|| a.cmp(b))
                    });
                    for contact in order {
                        let planned_skip = {
                            let Some(pair) = stored.pairs.get_mut(&contact) else {
                                continue;
                            };
                            if waiting || !Self::taking_part(pair) {
                                continue;
                            }
                            let due: Vec<usize> = (0..WINDOWS.len())
                                .filter(|&w| {
                                    // A clock set back can bring a day again whose window was
                                    // already logged as skipped: it is not sent after all.
                                    let logged_held = stored.sent.iter().any(|row| {
                                        row.peer == contact
                                            && row.day == today
                                            && row.planned == planned_secs(&contact, &today, w)
                                            && row.last_error.as_deref()
                                                == Some("button_test_waiting")
                                    });
                                    !logged_held
                                        && pair.prog_mask & (1 << w) == 0
                                        && now
                                            >= local_ms(
                                                &today,
                                                planned_secs(&contact, &today, w),
                                                offset,
                                            )
                                            .unwrap_or(u64::MAX)
                                })
                                .collect();
                            if due.is_empty() {
                                continue;
                            }
                            // A button test in the way (D-101) must not use up the window: it
                            // stays due until the test is done, or is logged when the day ends.
                            let held = match pair.waiting_probe {
                                Some(id) => button_waiting.contains(&id),
                                None => {
                                    waiting_probes >= MAX_WAITING_PROBES
                                        && !button_waiting.is_empty()
                                }
                            };
                            if held {
                                let before = pair.held_mask;
                                for w in &due {
                                    pair.held_mask |= 1 << w;
                                }
                                dirty |= pair.held_mask != before;
                                continue;
                            }
                            for w in &due {
                                pair.prog_mask |= 1 << w;
                            }
                            dirty = true;
                            let window = *due.last().expect("due window");
                            // One probe for all that is due, for the last window; the others
                            // are logged if a button test held them back.
                            let others = !(1 << window);
                            Self::check_log_held(
                                &mut stored.sent,
                                &contact,
                                pair,
                                others,
                                now,
                                offset,
                            );
                            pair.held_mask = 0;
                            let planned = planned_secs(&contact, &today, window);
                            let seq = pair.next_seq;
                            pair.next_seq = pair.next_seq.saturating_add(1);
                            let to_tester = pair.peer_tester.clone().unwrap_or_default();
                            // A due probe that cannot queue is logged as skipped, never
                            // dropped silently: before this it was left due for later
                            // passes (with two probe places and 24-hour probes, two
                            // offline testers could starve everyone else unlogged).
                            let skip_reason = if pair.waiting_probe.is_some() {
                                Some("previous_probe_waiting")
                            } else if waiting_probes >= MAX_WAITING_PROBES {
                                Some("probe_places_full")
                            } else {
                                None
                            };
                            (planned, seq, to_tester, skip_reason)
                        };
                        let (planned, seq, to_tester, skip_reason) = planned_skip;
                        if let Some(reason) = skip_reason {
                            stored.sent.push(SentRow::skipped(
                                contact,
                                to_tester,
                                seq,
                                (today.clone(), planned),
                                now,
                                reason,
                            ));
                            continue;
                        }
                        probes.push(ProbeAction {
                            to: contact,
                            to_tester,
                            seq,
                            day: today.clone(),
                            planned,
                            button: None,
                        });
                        waiting_probes += 1;
                    }
                    // Button tests (D-101) after the daily probes, so they never take a place
                    // from one that is due. Only with a way there now: a contact out of reach
                    // holds no place.
                    let before = stored.later_button.len();
                    let pairs = &stored.pairs;
                    stored
                        .later_button
                        .retain(|id, _| pairs.get(id).is_some_and(Self::taking_part));
                    let mut wanted: Vec<(NodeId, u64)> = stored
                        .later_button
                        .iter()
                        .map(|(id, at)| (*id, *at))
                        .collect();
                    wanted.sort_by_key(|(id, at)| (!nearby.get(id).is_some_and(|n| *n), *at));
                    for (id, pressed) in wanted {
                        let pair = &stored.pairs[&id];
                        let test = ProbeAction {
                            to: id,
                            to_tester: pair.peer_tester.clone().unwrap_or_default(),
                            seq: BUTTON_SEQ_BASE.saturating_add(pair.button_next_seq),
                            day: day_string(pressed, offset),
                            planned: secs_of_day(pressed, offset),
                            button: Some(pressed),
                        };
                        if now.saturating_sub(pressed) >= PROBE_TTL_MS {
                            stored.later_button.remove(&id);
                            // A way that only just appeared, with places free, is not a full house.
                            let full = ways.get(&id).is_some_and(|way| *way)
                                && waiting_probes.max(held_until_now) >= MAX_WAITING_PROBES;
                            let reason = if full {
                                "probe_places_full"
                            } else {
                                "no_route"
                            };
                            let end = Some(("expired", reason));
                            Self::check_note_probe(stored, test, now, None, end);
                        } else if ways.get(&id).is_some_and(|way| *way)
                            && pair.waiting_probe.is_none()
                            && waiting_probes < MAX_WAITING_PROBES
                            && !probes.iter().any(|probe| probe.to == id)
                        {
                            probes.push(test);
                            waiting_probes += 1;
                        }
                    }
                    dirty |= stored.later_button.len() != before;
                }
                // iroh trial (D-97): direct rows join a due report; their store
                // saves only after this store saves below (M8).
                let direct_rows = if stored.last_report_day.as_deref() == Some(today.as_str()) {
                    Vec::new()
                } else {
                    self.direct.report_snapshot(offset)
                };
                if Self::check_build_report(
                    &self.check,
                    stored,
                    now,
                    &today,
                    false,
                    &self.direct,
                    direct_rows,
                ) {
                    dirty = true;
                    direct_report_built = true;
                }
                // Answers first (never gated by a way, by other waiting notes, or by
                // the daily attempts limit), then first notes: only to contacts
                // with a way now (ordered in the send phase below), at most
                // MAX_ON_ATTEMPTS_PER_DAY per contact a day. A contact that got our note
                // but never answered (switch was off, or an old phone that may never
                // tell us it is on) is asked again with a first note once per local
                // day, within the same first-note places.
                // A next-try time further ahead than the retry delay is ignored (the
                // device clock was corrected); only a nearer wait blocks.
                let next_try_blocks = |pair: &Pair| {
                    pair.on_next_try_ms
                        .is_some_and(|at| at > now && at <= now.saturating_add(ON_RETRY_DELAY_MS))
                };
                for (contact, pair) in stored.pairs.iter() {
                    if pair.pending_on.is_some() {
                        continue;
                    }
                    if next_try_blocks(pair) {
                        continue;
                    }
                    let has_way = ways.get(contact).copied().unwrap_or(false);
                    let is_nearby = nearby.get(contact).copied().unwrap_or(false);
                    if pair.need_on && pair.on_answer {
                        // Answers are counted in the daily attempts but never gated
                        // by them: a contact that just proved itself reachable must
                        // get its answer queued now.
                        answer_ons.push(OnAction { to: *contact });
                    } else if pair.need_on {
                        if has_way && pair.on_attempts_today < MAX_ON_ATTEMPTS_PER_DAY {
                            first_ons.push(FirstNote {
                                to: *contact,
                                nearby: is_nearby,
                                attempts_today: pair.on_attempts_today,
                                last_try_ms: pair.last_on_try_ms.unwrap_or(0),
                            });
                        }
                    } else if pair.we_on
                        && !pair.peer_on
                        && !pair.peer_off
                        && has_way
                        && pair.on_attempts_today < MAX_ON_ATTEMPTS_PER_DAY
                        && pair
                            .last_on_try_ms
                            .is_none_or(|at| day_string(at, offset) != today)
                    {
                        first_ons.push(FirstNote {
                            to: *contact,
                            nearby: is_nearby,
                            attempts_today: pair.on_attempts_today,
                            last_try_ms: pair.last_on_try_ms.unwrap_or(0),
                        });
                    }
                }
            }
            offs = stored.off_sends.clone();
            keep_outbox_ids = stored
                .sent
                .iter()
                .filter(|r| r.result.is_none() && !r.message_id.is_nil())
                .map(|r| r.message_id)
                .chain(
                    stored
                        .pairs
                        .values()
                        .filter_map(|p| p.pending_on.as_ref().map(|s| s.message_id)),
                )
                .chain(stored.off_waiting.values().copied())
                // iroh trial (D-97): direct `direct_on` rows the direct pass
                // has not read yet must survive the forget below (M1).
                .chain(self.direct.pending_on_ids())
                .collect();
            if dirty {
                self.check.save_locked(&self.identity, &mut inner);
            }
        }
        // iroh trial (D-97): the check store is saved first; only then may the
        // direct rows be marked saved. A crash between the two duplicates rows
        // in the next report (deduped by run and role), never loses them (M8).
        if direct_report_built && !self.check.inner.lock().unwrap().damaged {
            self.direct.save_after_report(&self.identity);
        }
        // H1: forget finished check outbox rows only AFTER their results are durably saved above,
        // freeing the 16-row per-channel outbox cap for the next probes and off/on messages.
        if has_finished_outbox {
            let _ = self
                .outbox
                .lock()
                .unwrap()
                .forget_finished_check_rows_except(&keep_outbox_ids);
        }
        // Send phase: answers and `off`s first (their own waiting places; never blocked by
        // first notes or probes), then first `on`s, then probes. Real messages always win
        // through the outbox caps.
        let (mut waiting_answers, mut waiting_first, mut waiting_probes) = {
            let inner = self.check.inner.lock().unwrap();
            let stored = &inner.stored;
            (
                Self::waiting_answer_count(stored),
                Self::waiting_first_count(stored),
                stored
                    .pairs
                    .values()
                    .filter(|pair| pair.waiting_probe.is_some())
                    .count(),
            )
        };
        for off in offs {
            if waiting_answers >= MAX_WAITING_ANSWERS {
                break;
            }
            if let Ok(message_id) = self
                .check_queue(
                    off.to,
                    wire_text("off", &off.tester, false, None, None),
                    ANSWER_TTL_MS,
                )
                .await
            {
                waiting_answers += 1;
                let mut inner = self.check.inner.lock().unwrap();
                inner
                    .stored
                    .off_sends
                    .retain(|pending| !(pending.to == off.to && pending.tester == off.tester));
                inner.stored.off_waiting.insert(off.to, message_id);
                self.check.save_locked(&self.identity, &mut inner);
            }
        }
        for on in answer_ons {
            if waiting_answers >= MAX_WAITING_ANSWERS {
                break;
            }
            let text = wire_text("on", &self.check_tester_or_default(), true, None, None);
            if let Ok(message_id) = self.check_queue(on.to, text, ANSWER_TTL_MS).await {
                waiting_answers += 1;
                let mut inner = self.check.inner.lock().unwrap();
                Self::check_note_on_queued(&mut inner.stored, on.to, message_id, &today, now, true);
                self.check.save_locked(&self.identity, &mut inner);
            }
        }
        // First notes: nearby, then fewest attempts today, then heard from most recently,
        // then least recently tried, then NodeId. "Heard from" reads the saved messages, so
        // it is worked out only when there is a first note to order and a place for it.
        if !first_ons.is_empty() && waiting_first < MAX_WAITING_FIRST_ON {
            let heard = self.check_last_heard();
            first_ons.sort_by_key(|on| {
                (
                    !on.nearby,
                    on.attempts_today,
                    std::cmp::Reverse(heard.get(&on.to).copied().unwrap_or(0)),
                    on.last_try_ms,
                    on.to,
                )
            });
        }
        let mut sent_first_this_pass = 0usize;
        for on in first_ons {
            if waiting_first >= MAX_WAITING_FIRST_ON || sent_first_this_pass >= MAX_SENDS_PER_PASS {
                break;
            }
            let text = wire_text("on", &self.check_tester_or_default(), false, None, None);
            if let Ok(message_id) = self.check_queue(on.to, text, FIRST_ON_TTL_MS).await {
                waiting_first += 1;
                sent_first_this_pass += 1;
                let mut inner = self.check.inner.lock().unwrap();
                Self::check_note_on_queued(
                    &mut inner.stored,
                    on.to,
                    message_id,
                    &today,
                    now,
                    false,
                );
                self.check.save_locked(&self.identity, &mut inner);
            }
        }
        for probe in probes {
            let queued = if waiting_probes >= MAX_WAITING_PROBES {
                Err(anyhow::anyhow!("probe waiting places full"))
            } else {
                self.check_queue(
                    probe.to,
                    wire_text(
                        "probe",
                        &self.check_tester_or_default(),
                        false,
                        Some(probe.seq),
                        Some(probe.planned),
                    ),
                    // 24 hours, for a button test counted from the press.
                    PROBE_TTL_MS.saturating_sub(now.saturating_sub(probe.button.unwrap_or(now))),
                )
                .await
            };
            let mut inner = self.check.inner.lock().unwrap();
            let stored = &mut inner.stored;
            match queued {
                Ok(message_id) => {
                    waiting_probes += 1;
                    if probe.button.is_some() {
                        stored.later_button.remove(&probe.to);
                    }
                    Self::check_note_probe(stored, probe, now, Some(message_id), None);
                }
                // A button test keeps its turn and is tried again on a later pass.
                Err(_) if probe.button.is_some() => continue,
                Err(_) => {
                    let end = Some(("skipped", "queue_failed"));
                    Self::check_note_probe(stored, probe, now, None, end);
                }
            }
            self.check.save_locked(&self.identity, &mut inner);
        }
    }

    /// Log the daily windows among `windows` that a button test held back (D-101) as skipped.
    fn check_log_held(
        sent: &mut Vec<SentRow>,
        contact: &NodeId,
        pair: &mut Pair,
        windows: u8,
        now: u64,
        offset: i32,
    ) {
        for w in (0..WINDOWS.len()).filter(|w| pair.held_mask & windows & (1 << w) != 0) {
            let day = pair.prog_day.clone();
            let planned = planned_secs(contact, &day, w);
            // A clock set back can bring the same day, and with it the same window, again:
            // a window that already has its row, sent or skipped, gets no second one.
            let logged = sent.iter().any(|row| {
                !row.is_button() && row.peer == *contact && row.day == day && row.planned == planned
            });
            if logged {
                continue;
            }
            // Not later than the end of its day, however long the app did not run after it.
            let at = local_ms(&day, 86_400, offset).map_or(now, |end| end.min(now));
            sent.push(SentRow::skipped(
                *contact,
                pair.peer_tester.clone().unwrap_or_default(),
                pair.next_seq,
                (day, planned),
                at,
                "button_test_waiting",
            ));
            pair.next_seq = pair.next_seq.saturating_add(1);
        }
    }

    /// Log a probe: queued under `message_id`, or ended without one (`end`: result, reason).
    fn check_note_probe(
        stored: &mut Stored,
        probe: ProbeAction,
        now: u64,
        message_id: Option<Uuid>,
        end: Option<(&str, &str)>,
    ) {
        if let Some(pair) = stored.pairs.get_mut(&probe.to) {
            pair.waiting_probe = message_id.or(pair.waiting_probe);
            if probe.button.is_some() {
                pair.button_next_seq = pair.button_next_seq.saturating_add(1);
            }
        }
        stored.sent.push(SentRow {
            peer: probe.to,
            to_tester: probe.to_tester,
            seq: probe.seq,
            planned: probe.planned,
            queued_ms: probe.button.unwrap_or(now),
            day: probe.day,
            message_id: message_id.unwrap_or_default(),
            left_ms: None,
            over: None,
            internet_ms: None,
            receipt_ms: None,
            tries: 0,
            last_error: end.map(|(_, reason)| reason.into()),
            result: end.map(|(result, _)| result.into()),
            reported: false,
            by: probe.button.map(|_| "button".into()),
        });
    }

    fn check_tester_or_default(&self) -> String {
        self.check
            .inner
            .lock()
            .unwrap()
            .stored
            .credentials
            .as_ref()
            .map(|c| c.tester.clone())
            .unwrap_or_default()
    }

    /// Waiting answer places in use: queued `on` answers plus waiting `off` notes.
    fn waiting_answer_count(stored: &Stored) -> usize {
        stored.off_waiting.len()
            + stored
                .pairs
                .values()
                .filter(|pair| pair.pending_on.is_some() && pair.pending_on_answer)
                .count()
    }

    /// Waiting first-`on` places in use.
    fn waiting_first_count(stored: &Stored) -> usize {
        stored
            .pairs
            .values()
            .filter(|pair| pair.pending_on.is_some() && !pair.pending_on_answer)
            .count()
    }

    /// Record a queued `on` (first note or answer) for its contact.
    fn check_note_on_queued(
        stored: &mut Stored,
        to: NodeId,
        message_id: Uuid,
        today: &str,
        now: u64,
        answer: bool,
    ) {
        if let Some(pair) = stored.pairs.get_mut(&to) {
            pair.pending_on = Some(PendingSend {
                message_id,
                day: today.to_owned(),
                queued_ms: now,
            });
            pair.pending_on_answer = answer;
            pair.we_on = true;
            pair.need_on = false;
            pair.on_answer = false;
            pair.last_on_try_ms = Some(now);
            if pair.on_attempt_day != today {
                pair.on_attempt_day.clone_from(&today.to_owned());
                pair.on_attempts_today = 0;
            }
            pair.on_attempts_today = pair.on_attempts_today.saturating_add(1);
        }
    }

    /// Settle waiting `off` notes whose outbox row is finished, gone or past its lifetime
    /// by the real clock (the outbox row's own clock, as in `check_resolve_pending_on`).
    fn check_resolve_off_waiting(
        stored: &mut Stored,
        infos: &BTreeMap<Uuid, crate::outbox::CheckEntryInfo>,
        now: u64,
    ) -> bool {
        let real_now = crate::outbox::now_ms().unwrap_or(now);
        let before = stored.off_waiting.len();
        stored.off_waiting.retain(|_, message_id| {
            infos.get(message_id).is_some_and(|info| {
                !matches!(
                    info.state,
                    DeliveryState::Delivered | DeliveryState::Expired | DeliveryState::Cancelled
                ) && real_now < info.expires_at_ms
            })
        });
        stored.off_waiting.len() != before
    }

    fn check_resolve_pending_on(
        &self,
        stored: &mut Stored,
        infos: &BTreeMap<Uuid, crate::outbox::CheckEntryInfo>,
        now: u64,
        today: &str,
    ) -> bool {
        let mut dirty = false;
        let real_now = crate::outbox::now_ms().ok();
        for pair in stored.pairs.values_mut() {
            let Some(pending) = pair.pending_on.clone() else {
                continue;
            };
            let was_answer = pair.pending_on_answer;
            // Past this note's own lifetime (2 h first notes, 24 h answers; a legacy
            // pending `on` has no queue time and always counts as aged out).
            let ttl_ms = if was_answer {
                ANSWER_TTL_MS
            } else {
                FIRST_ON_TTL_MS
            };
            let aged_out =
                pending.queued_ms == 0 || now >= pending.queued_ms.saturating_add(ttl_ms);
            let expire = |pair: &mut Pair| {
                // An answer owed (the peer's `on` arrived while ours was in flight)
                // goes out on the next pass, not after the retry delay. When the
                // expired note was itself an answer and nothing new is owed, the
                // answer is retried after the delay: its 24 h lifetime and the delay
                // keep it from looping fast (the daily limit does not apply).
                let owed = pair.need_on && pair.on_answer;
                pair.pending_on = None;
                pair.pending_on_answer = false;
                pair.we_on = false;
                pair.need_on = true;
                pair.on_answer = was_answer || owed;
                pair.on_next_try_ms = (!owed).then(|| now.saturating_add(ON_RETRY_DELAY_MS));
                pair.on_retry_day = None;
                pair.on_retry_count = 0;
            };
            match infos.get(&pending.message_id) {
                Some(info) if info.state == DeliveryState::Delivered => {
                    pair.pending_on = None;
                    pair.pending_on_answer = false;
                    pair.we_on = true;
                    // Keep an answer owed from a peer `on` that arrived while ours was
                    // still in flight (both phones turned on at the same moment).
                    if !(pair.need_on && pair.on_answer) {
                        pair.need_on = false;
                    }
                    pair.on_next_try_ms = None;
                    pair.on_retry_day = None;
                    pair.on_retry_count = 0;
                    dirty = true;
                }
                Some(info)
                    if info.state == DeliveryState::Expired
                        || info.state == DeliveryState::Cancelled
                        || real_now.is_some_and(|real| real >= info.expires_at_ms) =>
                {
                    // Expired/cancelled by the outbox, or past its lifetime by the real
                    // (outbox) clock: an `Unconfirmed` row otherwise holds its place for
                    // a day past its lifetime. Expiring by this clock alone is avoided
                    // (the clocks need not agree), but the real-clock arm is the row's
                    // own lifetime. The aged check below handles a gone row.
                    expire(pair);
                    dirty = true;
                }
                Some(_) => {}
                None => {
                    if aged_out || pending.day != today {
                        expire(pair);
                        dirty = true;
                    }
                }
            }
        }
        dirty
    }

    fn check_finalise_sent(
        &self,
        stored: &mut Stored,
        infos: &BTreeMap<Uuid, crate::outbox::CheckEntryInfo>,
        internet_seen: &BTreeMap<Uuid, u64>,
        now: u64,
    ) -> bool {
        let mut dirty = false;
        for row in stored.sent.iter_mut() {
            dirty |= Self::check_settle_row(row, infos, internet_seen, now);
        }
        // A place is held by an unfinished row only. One without a row (the clean-up can drop
        // it) would otherwise block its contact for good.
        let waiting: BTreeSet<Uuid> = stored
            .sent
            .iter()
            .filter(|row| row.result.is_none())
            .map(|row| row.message_id)
            .collect();
        for pair in stored.pairs.values_mut() {
            if pair.waiting_probe.is_some_and(|id| !waiting.contains(&id)) {
                pair.waiting_probe = None;
                dirty = true;
            }
        }
        dirty
    }

    /// Bring one sent row up to date with its outbox entry and the relay notes. `true` when it
    /// changed. Also used on copies by [`Self::check_status`].
    fn check_settle_row(
        row: &mut SentRow,
        infos: &BTreeMap<Uuid, crate::outbox::CheckEntryInfo>,
        internet_seen: &BTreeMap<Uuid, u64>,
        now: u64,
    ) -> bool {
        if row.message_id.is_nil() {
            return false;
        }
        let relay_ms = internet_seen.get(&row.message_id).map(|secs| secs * 1000);
        if row.result.is_some() {
            // A quick receipt can come before the relay's acceptance is noted; the row then
            // ended with the way unknown (`other`). The note corrects it (D-101).
            if row.reported || row.over.as_deref() != Some("other") || row.internet_ms.is_some() {
                return false;
            }
            let Some(at_ms) = relay_ms else {
                return false;
            };
            row.internet_ms = Some(at_ms);
            row.left_ms = Some(row.left_ms.map_or(at_ms, |left| left.min(at_ms)));
            row.over = Some("internet".into());
            return true;
        }
        let mut dirty = false;
        if relay_ms.is_some() && row.internet_ms.is_none() {
            row.internet_ms = relay_ms;
            dirty = true;
        }
        let Some(info) = infos.get(&row.message_id) else {
            // M5: the outbox row was swept before its result was recorded (e.g., phone off
            // >24h). Finalise as expired and release `waiting_probe` so the contact does not
            // get stuck skipping every future probe.
            row.result = Some("expired".into());
            if row.last_error.is_none() {
                row.last_error = Some("missing".into());
            }
            return true;
        };
        if info.attempts > row.tries {
            row.tries = info.attempts;
            dirty = true;
        }
        let new_error = info.last_error.map(failure_name).map(str::to_owned);
        if new_error != row.last_error {
            row.last_error = new_error;
            dirty = true;
        }
        // L5: pick the earliest departure across local and internet, and never overwrite an
        // earlier recorded departure after a restart/retry.
        let candidate = match (info.left, row.internet_ms) {
            (Some(left), Some(inet)) => {
                if inet < left.at_ms {
                    Some((inet, "internet"))
                } else {
                    Some((left.at_ms, over_name(left.over)))
                }
            }
            (Some(left), None) => Some((left.at_ms, over_name(left.over))),
            (None, Some(inet)) => Some((inet, "internet")),
            (None, None) => None,
        };
        if let Some((at_ms, over)) = candidate
            && row.left_ms.is_none_or(|prev| at_ms < prev)
        {
            row.left_ms = Some(at_ms);
            row.over = Some(over.into());
            dirty = true;
        }
        if info.state == DeliveryState::Delivered {
            row.result = Some("delivered".into());
            row.receipt_ms = info.confirmed_ms.or(Some(now));
            if row.over.is_none() {
                row.over = Some("other".into());
                row.left_ms = info.last_attempt_ms.or(row.left_ms);
            }
            row.last_error = None;
            dirty = true;
        } else if info.state == DeliveryState::Expired
            || info.state == DeliveryState::Cancelled
            || now >= info.expires_at_ms
            || (info.state == DeliveryState::Unconfirmed
                && crate::outbox::now_ms().is_ok_and(|real| real >= info.expires_at_ms))
        {
            row.result = Some("expired".into());
            if info.state == DeliveryState::Cancelled {
                row.last_error = Some("cancelled".into());
            }
            dirty = true;
        }
        dirty
    }

    /// Build and store today's sealed report if none was built today and a key is available.
    /// With `force` (the manual "Send now" operation) a report builds even when the automatic
    /// daily report was already built today; the eight-per-day id limit still applies either way.
    fn check_build_report(
        check: &CheckState,
        stored: &mut Stored,
        now: u64,
        today: &str,
        force: bool,
        // iroh trial (D-97): unreported direct rows plus their store; remove with it.
        direct: &super::direct_check::DirectState,
        direct_rows: Vec<super::direct_check::DirectReportRow>,
    ) -> bool {
        if !stored.on || (!force && stored.last_report_day.as_deref() == Some(today)) {
            return false;
        }
        let Some(public) = *check.owner_public.lock().unwrap() else {
            return false;
        };
        let Some(credentials) = stored.credentials.clone() else {
            return false;
        };
        let count = stored.report_count_for(today);
        if count > 7 {
            return false;
        }
        let offset = stored.device.utc_offset_secs;
        // Fixed format: every row carries its own `day`, and its times are whole seconds
        // after that day's local midnight (past 86400 when they fall on a following day).
        let mk_sent = |row: &SentRow| sent_value(row, offset);
        let mk_got = |row: &GotRow| got_value(row, offset);
        let mk_phone = |row: &PhoneRow| phone_value(row, offset);
        let mut sent: Vec<(usize, Value, u64)> = stored
            .sent
            .iter()
            .enumerate()
            .filter(|(_, r)| r.result.is_some() && !r.reported)
            .map(|(i, r)| (i, mk_sent(r), r.queued_ms))
            .collect();
        let mut got: Vec<(usize, Value, u64)> = stored
            .got
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.reported)
            .map(|(i, r)| (i, mk_got(r), r.at_ms))
            .collect();
        let mut phone: Vec<(usize, Value, u64)> = stored
            .phone
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.reported)
            .map(|(i, r)| (i, mk_phone(r), r.at_ms))
            .collect();
        // iroh trial (D-97): direct rows ride along under `direct`, capped at 16 KiB
        // serialized, oldest left out first. With no direct rows the key is absent and
        // the report's bytes are exactly as before.
        let mut direct_part: Vec<(super::direct_check::DirectRowKey, Value, u64)> = direct_rows
            .into_iter()
            .map(|row| (row.key, row.value, row.at_ms))
            .collect();
        let mut trimmed_direct: Vec<super::direct_check::DirectRowKey> = Vec::new();
        while !direct_part.is_empty() {
            let array: Vec<Value> = direct_part.iter().map(|(_, v, _)| v.clone()).collect();
            let Ok(bytes) = serde_json::to_vec(&array) else {
                break;
            };
            if bytes.len() <= super::direct_check::MAX_DIRECT_REPORT_BYTES {
                break;
            }
            let (key, _, _) = direct_part.remove(0);
            trimmed_direct.push(key);
        }
        let report_id = format!("{}-{}", today, count);
        let build = |sent: &[(usize, Value, u64)],
                     got: &[(usize, Value, u64)],
                     phone: &[(usize, Value, u64)],
                     direct_part: &[(super::direct_check::DirectRowKey, Value, u64)],
                     direct_present: bool,
                     trimmed: bool| {
            let mut value = json!({
                "v": 1,
                "id": report_id,
                "tester": credentials.tester,
                "app": stored.device.app.clone().unwrap_or_default(),
                "phone": stored.device.phone.clone().unwrap_or_default(),
                "android": stored.device.android.clone().unwrap_or_default(),
                "day": today,
                "utc_offset": offset_string(offset),
                "sent": sent.iter().map(|(_, v, _)| v.clone()).collect::<Vec<_>>(),
                "got": got.iter().map(|(_, v, _)| v.clone()).collect::<Vec<_>>(),
                "phone_events": phone.iter().map(|(_, v, _)| v.clone()).collect::<Vec<_>>(),
            });
            // iroh trial (D-97)
            if direct_present {
                value["direct"] = json!(
                    direct_part
                        .iter()
                        .map(|(_, v, _)| v.clone())
                        .collect::<Vec<_>>()
                );
            }
            if trimmed {
                value["trimmed"] = json!(true);
            }
            value
        };
        let mut trimmed_indices: Vec<(u8, usize)> = Vec::new();
        let mut trimmed = false;
        loop {
            let value = build(
                &sent,
                &got,
                &phone,
                &direct_part,
                !direct_part.is_empty() || !trimmed_direct.is_empty(), // iroh trial (D-97)
                trimmed,
            );
            let Ok(bytes) = serde_json::to_vec(&value) else {
                return false;
            };
            if bytes.len() + 48 <= MAX_REPORT_BYTES
                || (sent.is_empty() && got.is_empty() && phone.is_empty() && direct_part.is_empty())
            // iroh trial (D-97)
            {
                let Ok(sealed) = seal_anonymous(public, &bytes) else {
                    return false;
                };
                for (i, _, _) in &sent {
                    stored.sent[*i].reported = true;
                }
                for (i, _, _) in &got {
                    stored.got[*i].reported = true;
                }
                for (i, _, _) in &phone {
                    stored.phone[*i].reported = true;
                }
                for (kind, i) in trimmed_indices {
                    match kind {
                        0 => stored.sent[i].reported = true,
                        1 => stored.got[i].reported = true,
                        _ => stored.phone[i].reported = true,
                    }
                }
                // iroh trial (D-97): mark only included direct rows by key.
                // Trimmed rows stay unreported for the next report (Low).
                {
                    let keys: Vec<super::direct_check::DirectRowKey> =
                        direct_part.iter().map(|(k, _, _)| k.clone()).collect();
                    direct.mark_reported(&keys);
                }
                stored.reports.push(PendingReport {
                    id: report_id.clone(),
                    tester: credentials.tester.clone(),
                    sealed,
                });
                while stored.reports.len() > MAX_REPORTS_WAITING {
                    stored.reports.remove(0);
                }
                stored.last_report = Some(value);
                stored.last_report_day = Some(today.to_owned());
                stored.reports_day = today.to_owned();
                stored.reports_today = count + 1;
                stored.report_ids_used.insert(today.to_owned(), count + 1);
                stored.prune_report_days(today);
                let _ = now;
                return true;
            }
            trimmed = true;
            // L4: drop a proportional batch of oldest rows when far over the 64 KiB cap so a
            // flooded log converges in ~O(log N) serialisations instead of O(N).
            let excess = (bytes.len() + 48).saturating_sub(MAX_REPORT_BYTES);
            let total_rows = sent.len() + got.len() + phone.len() + direct_part.len(); // iroh trial (D-97)
            let drop_count = (excess / 128).clamp(1, total_rows.max(1));
            for _ in 0..drop_count {
                if sent.is_empty() && got.is_empty() && phone.is_empty() && direct_part.is_empty() {
                    break;
                }
                // Rows of button tests go first (D-101), then whatever is oldest.
                let button = |rows: &[(usize, Value, u64)], list: u8| {
                    let button = rows.iter().enumerate();
                    button
                        .filter(|(_, r)| r.1["seq"].as_u64() >= Some(BUTTON_SEQ_BASE))
                        .map(|(i, r)| (r.2, list, i))
                        .min()
                };
                let button = [button(&sent, 0), button(&got, 1)]
                    .into_iter()
                    .flatten()
                    .min();
                let (_, list, index) = button.unwrap_or_else(|| {
                    [
                        (sent.first().map_or(u64::MAX, |r| r.2), 0, 0),
                        (got.first().map_or(u64::MAX, |r| r.2), 1, 0),
                        (phone.first().map_or(u64::MAX, |r| r.2), 2, 0),
                        (direct_part.first().map_or(u64::MAX, |r| r.2), 3, 0), // iroh trial (D-97)
                    ]
                    .into_iter()
                    .min()
                    .expect("a row to trim")
                });
                match list {
                    0 => {
                        let (i, _, _) = sent.remove(index);
                        trimmed_indices.push((0, i));
                    }
                    1 => {
                        let (i, _, _) = got.remove(index);
                        trimmed_indices.push((1, i));
                    }
                    2 => {
                        let (i, _, _) = phone.remove(0);
                        trimmed_indices.push((2, i));
                    }
                    _ => {
                        let (key, _, _) = direct_part.remove(0); // iroh trial (D-97)
                        trimmed_direct.push(key);
                    }
                }
            }
        }
    }

    /// The status for the settings screen and the "What is sent" page. Contact IDs only, for
    /// display on this phone; never sent anywhere.
    pub(crate) fn check_status(&self) -> Value {
        let contacts = self.check_contacts();
        // Asked once a second while a button test runs: it writes nothing and takes the locks
        // one after the other, each released before the next, and the check lock last (as the
        // pass does; see `check_has_way`).
        let ways: BTreeMap<NodeId, bool> = contacts
            .iter()
            .map(|contact| (*contact, self.check_has_way(contact)))
            .collect();
        let bindings = self.check.internet_bindings.lock().unwrap().clone();
        let infos = self.outbox.lock().unwrap().check_entry_infos();
        let internet_seen = self.check.internet_seen.lock().unwrap().clone();
        let now = self.check.now();
        let inner = self.check.inner.lock().unwrap();
        let stored = &inner.stored;
        // Not `available()`: it would lock the inner mutex again while this guard is held.
        let available = !inner.damaged && self.check.has_key();
        let taking: Vec<NodeId> = contacts
            .iter()
            .copied()
            .filter(|id| stored.pairs.get(id).is_some_and(Self::taking_part))
            .collect();
        let not_taking: Vec<NodeId> = contacts
            .iter()
            .copied()
            .filter(|id| !taking.contains(id))
            .collect();
        // One entry per contact while the switch is on (empty while it is off: with no
        // pair state of our own there is no honest per-contact state), in the same sorted
        // order: taking_part, waiting_answer (our note was delivered, no answer yet),
        // waiting_delivery (our note is really on its way: queued in the outbox, or due
        // to queue on the next pass), waiting_retry (an expired note is in its retry
        // wait, or today's attempts are used up: nothing is on its way), no_way (no path
        // and no internet link now), off (they told us they turned it off). IDs only;
        // never sent anywhere.
        let places_full = stored
            .pairs
            .values()
            .filter(|pair| pair.waiting_probe.is_some())
            .count()
            >= MAX_WAITING_PROBES;
        let people: Vec<Value> = if !(stored.on && !inner.damaged) {
            Vec::new()
        } else {
            let today = day_string(now, stored.device.utc_offset_secs);
            contacts
                .iter()
                .map(|id| {
                    let pair = stored.pairs.get(id);
                    let way = ways.get(id).copied().unwrap_or(false);
                    let state = if pair.is_some_and(|pair| pair.peer_off) {
                        "off"
                    } else if pair.is_some_and(Self::taking_part) {
                        "taking_part"
                    } else if pair.is_some_and(|pair| pair.pending_on.is_some())
                        || stored.off_waiting.contains_key(id)
                    {
                        "waiting_delivery"
                    } else if pair.is_some_and(|pair| pair.we_on && !pair.need_on) {
                        "waiting_answer"
                    } else if !way {
                        "no_way"
                    } else if pair.is_some_and(|pair| pair.need_on) {
                        let attempts = pair
                            .map(|pair| {
                                if pair.on_attempt_day == today {
                                    pair.on_attempts_today
                                } else {
                                    0
                                }
                            })
                            .unwrap_or(0);
                        let retry_wait = pair.is_some_and(|pair| {
                            pair.on_next_try_ms.is_some_and(|at| {
                                at > now && at <= now.saturating_add(ON_RETRY_DELAY_MS)
                            })
                        });
                        // Answers are never gated by the daily limit, so exhausted
                        // attempts only make first notes wait.
                        let attempts_wait = attempts >= MAX_ON_ATTEMPTS_PER_DAY
                            && pair.is_some_and(|pair| !pair.on_answer);
                        if retry_wait || attempts_wait {
                            "waiting_retry"
                        } else {
                            "waiting_delivery"
                        }
                    } else if stored.on {
                        "waiting_delivery"
                    } else {
                        "no_way"
                    };
                    // The row as the next pass will leave it. One queued after `infos` was read
                    // is not in there yet and stays as it is.
                    let settled = |row: &SentRow| {
                        let mut row = row.clone();
                        if row.result.is_some() || infos.contains_key(&row.message_id) {
                            Self::check_settle_row(&mut row, &infos, &internet_seen, now);
                        }
                        row
                    };
                    let took =
                        |row: &SentRow| row.receipt_ms.map(|at| at.saturating_sub(row.queued_ms));
                    let mut rows = stored.sent.iter().rev().filter(|row| row.peer == *id);
                    let test = if let Some(pressed) = stored.later_button.get(id) {
                        // With a way there and every place taken, it is a place that is missing.
                        json!({"started_ms": pressed, "stage": "not_sent", "left_ms": null,
                               "over": null, "took_ms": null,
                               "error": (way && places_full).then_some("probe_places_full")})
                    } else {
                        // The test the newest press is about, until the next press.
                        let started = pair.and_then(|pair| pair.button_test_ms);
                        rows.clone()
                            .find(|row| {
                                Some(row.queued_ms) == started
                                    && row.result.as_deref() != Some("skipped")
                            })
                            .map(settled)
                            .map_or(Value::Null, |row| {
                                let stage = match row.result.as_deref() {
                                    Some("delivered") => "arrived",
                                    Some(_) => "not_arrived",
                                    None if row.left_ms.is_none() => "not_sent",
                                    None if row.over.as_deref() == Some("internet") => "at_relay",
                                    None => "left",
                                };
                                let error =
                                    row.last_error.as_ref().filter(|_| stage == "not_arrived");
                                json!({"started_ms": row.queued_ms, "stage": stage,
                                       "left_ms": row.left_ms, "over": row.over,
                                       "took_ms": took(&row), "error": error})
                            })
                    };
                    // The last probe that ended, by the button or the programme.
                    let last = rows
                        .find_map(|row| {
                            let row = settled(row);
                            let result = row.result.as_deref().filter(|r| *r != "skipped")?;
                            Some(json!({"at_ms": row.queued_ms, "over": row.over,
                                        "took_ms": took(&row), "result": result}))
                        })
                        .unwrap_or(Value::Null);
                    json!({"id": id, "state": state, "internet_set_up": bindings.contains(id),
                           "last": last, "test": test})
                })
                .collect()
        };
        json!({
            "available": available,
            "on": stored.on && !inner.damaged,
            "damaged": inner.damaged,
            "tester": stored.credentials.as_ref().map(|c| c.tester.clone()),
            "tester_display": stored.credentials.as_ref().map(|c| tester_display(&c.tester)),
            "taking_part": taking,
            "not_taking_part": not_taking,
            "people": people,
            "last_upload_ms": stored.last_upload_ms,
            "last_report": stored.last_report.clone().unwrap_or(Value::Null),
            "delete_pending": !stored.pending_deletes.is_empty(),
        })
    }

    // iroh trial (D-97): read-only snapshot for direct_check.rs; remove with it.
    pub(crate) fn check_pairs_snapshot(&self) -> super::direct_check::CheckSnap {
        let inner = self.check.inner.lock().unwrap();
        let stored = &inner.stored;
        super::direct_check::CheckSnap {
            on: stored.on && !inner.damaged,
            damaged: inner.damaged,
            utc_offset_secs: stored.device.utc_offset_secs,
            tester: stored
                .credentials
                .as_ref()
                .map(|c| c.tester.clone())
                .unwrap_or_default(),
            pairs: stored
                .pairs
                .iter()
                .map(|(id, pair)| {
                    (
                        *id,
                        super::direct_check::CheckPairSnap {
                            peer_tester: pair.peer_tester.clone(),
                            taking_part: Self::taking_part(pair),
                        },
                    )
                })
                .collect(),
        }
    }

    pub(crate) fn check_record_internet(&self, reason: &str) {
        let now = self.check.now();
        let mut inner = self.check.inner.lock().unwrap();
        if inner.damaged || !inner.stored.on {
            return;
        }
        if inner
            .stored
            .phone
            .iter()
            .rev()
            .find_map(|row| row.internet.as_deref())
            == Some(reason)
        {
            return;
        }
        let offset = inner.stored.device.utc_offset_secs;
        inner.stored.phone.push(PhoneRow {
            at_ms: now,
            day: day_string(now, offset),
            event: "internet".into(),
            internet: Some(reason.to_owned()),
            reported: false,
        });
        inner.stored.prune(now);
        self.check.save_locked(&self.identity, &mut inner);
    }

    /// Take the host's current phone values: at every start of the node, and when the time
    /// zone or the clock changes. Nothing is stored while the switch is off.
    pub(crate) async fn check_renew_device(&self, values: DeviceValues) {
        let _guard = self.check.pass_lock.lock().await;
        let now = self.check.now();
        let mut inner = self.check.inner.lock().unwrap();
        if inner.damaged || !inner.stored.on {
            return;
        }
        if inner.stored.set_device(now, &values) {
            self.check.save_locked(&self.identity, &mut inner);
        }
    }

    /// Switch the feature on or off. Turning on (from off) mints a new tester number and upload
    /// key; turning off drops waiting probes, stops recording and deletes the log, keeping the
    /// number and key only while a requested deletion is outstanding.
    pub(crate) async fn check_set(
        &self,
        on: bool,
        utc_offset_secs: i32,
        phone_model: Option<String>,
        android_version: Option<String>,
        app_version: Option<String>,
        delete_results: bool,
    ) -> Result<Value> {
        // M4: serialize with check passes so turning off cannot race an in-flight probe/on send.
        let _guard = self.check.pass_lock.lock().await;
        let now = self.check.now();
        let mut was_on = false;
        let mut cancel_off_rows: Vec<Uuid> = Vec::new();
        {
            let mut inner = self.check.inner.lock().unwrap();
            ensure!(!inner.damaged, "delivery check is unavailable");
            let stored = &mut inner.stored;
            stored.set_device(
                now,
                &DeviceValues {
                    utc_offset_secs,
                    phone_model,
                    android_version,
                    app_version,
                },
            );
            if on {
                ensure!(
                    self.check.owner_public.lock().unwrap().is_some(),
                    "delivery check is unavailable"
                );
                if !stored.on {
                    stored.credentials = Some(Credentials {
                        tester: new_tester(),
                        upload_key: *random_secret(),
                    });
                    stored.on = true;
                    stored.pairs.clear();
                    stored.sent.clear();
                    stored.got.clear();
                    stored.phone.clear();
                    stored.reports.clear();
                    stored.last_report = None;
                    stored.last_report_day = None;
                    // The per-day report count survives a switch off and on within the same
                    // day, so a report id (`<day>-<n>`) is never reused that day.
                    let today = day_string(now, utc_offset_secs);
                    if stored.reports_day != today {
                        stored.reports_day = today;
                        stored.reports_today = 0;
                    }
                    stored.last_upload_ms = None;
                    stored.off_sends.clear();
                    stored.later_button.clear();
                    stored.last_button_press_ms = None;
                    stored.windows_from = None;
                    // Turning on cancels waiting `off` notes (queued rows too, below).
                    cancel_off_rows.extend(stored.off_waiting.values().copied());
                    stored.off_waiting.clear();
                }
            } else if stored.on {
                was_on = true;
                // An offset in this same call may just have set it.
                stored.windows_from = None;
                let credentials = stored.credentials.take();
                let off_tester = credentials
                    .as_ref()
                    .map(|c| c.tester.clone())
                    .unwrap_or_default();
                let taking: Vec<NodeId> = stored
                    .pairs
                    .iter()
                    .filter(|(_, pair)| Self::taking_part(pair))
                    .map(|(id, _)| *id)
                    .collect();
                stored.on = false;
                stored.pairs.clear();
                // Waiting check rows are cancelled below, so no `off` note is waiting.
                stored.off_waiting.clear();
                stored.later_button.clear();
                stored.last_button_press_ms = None;
                stored.sent.clear();
                stored.got.clear();
                stored.phone.clear();
                stored.reports.clear();
                stored.last_report = None;
                stored.last_report_day = None;
                for to in taking {
                    stored.off_sends.retain(|o| o.to != to);
                    if stored.off_sends.len() < 256 {
                        stored.off_sends.push(OffSend {
                            to,
                            tester: off_tester.clone(),
                        });
                    }
                }
                if delete_results && let Some(credentials) = credentials {
                    stored
                        .pending_deletes
                        .retain(|c| c.tester != credentials.tester);
                    if stored.pending_deletes.len() >= MAX_PENDING_DELETES {
                        stored.pending_deletes.remove(0);
                    }
                    stored.pending_deletes.push(credentials);
                }
            }
            self.check.save_locked(&self.identity, &mut inner);
            ensure!(!inner.damaged, "delivery check is unavailable");
        }
        if on {
            // Cancel the waiting `off` rows captured at turn-on before the pass queues
            // fresh `on`s, so a stale `off` cannot land after them.
            if !cancel_off_rows.is_empty()
                && let Ok(real_now) = crate::outbox::now_ms()
            {
                let mut outbox = self.outbox.lock().unwrap();
                for id in &cancel_off_rows {
                    let _ = outbox.cancel_app(&check_channel(), *id, real_now);
                }
            }
            self.check.wake.notify_one();
            self.check_pass_inner().await;
        } else if was_on {
            // iroh trial (D-97): stop the direct trial first (run cancelled, rows
            // and pairs cleared, off sends saved); the sends go out after the
            // waiting-row cancellation below so they are not cancelled too (H7).
            self.direct_stop_delivery_off().await;
            // Drop waiting probes (and any in-flight `on`s) and forget finished/cancelled check
            // outbox rows so `off` notices have free slots immediately, then tell peers.
            {
                let mut outbox = self.outbox.lock().unwrap();
                let _ = outbox.cancel_waiting_for_app(&check_channel(), now);
                let _ = outbox.forget_finished_check_rows_except(&BTreeSet::new());
            }
            self.check_pass_inner().await;
            self.direct_send_offs_now().await; // iroh trial (D-97)
        }
        Ok(self.check_status())
    }

    /// What the host should do now about uploads: a pending deletion first, then the oldest
    /// waiting report, then nothing. Runs one pass first so a due report exists.
    pub(crate) async fn check_next_upload(&self) -> Value {
        self.check_pass().await;
        let inner = self.check.inner.lock().unwrap();
        let stored = &inner.stored;
        if let Some(pending) = stored.pending_deletes.first() {
            return json!({
                "action": "delete",
                "method": "DELETE",
                "url": format!("{CHECK_SERVER}/v1/{}", pending.tester),
                "path": format!("/v1/{}", pending.tester),
                "tester": pending.tester,
                "upload_key": hex::encode(pending.upload_key),
            });
        }
        if let Some(report) = stored.reports.first() {
            use base64::Engine as _;
            return json!({
                "action": "put",
                "method": "PUT",
                "url": format!("{CHECK_SERVER}/v1/{}/{}", report.tester, report.id),
                "path": format!("/v1/{}/{}", report.tester, report.id),
                "tester": report.tester,
                "id": report.id,
                "upload_key": hex::encode(
                    stored.credentials.as_ref().map_or([0; 32], |c| c.upload_key)
                ),
                "bytes_base64": base64::engine::general_purpose::STANDARD.encode(&report.sealed),
            });
        }
        json!({"action": "none"})
    }

    /// "Send now": one normal pass under the pass lock, then build one more sealed report when
    /// rows are still unreported or none was built today. The reply carries only the outcome:
    /// `made`, `waiting`, `nothing_new`, `limit` or `unavailable` (switch off, damaged, or no
    /// owner key or credentials; nothing changes then). The eight-per-day id limit is the
    /// server's too, so a ninth id is never minted.
    pub(crate) async fn check_send_now(&self) -> Value {
        let _guard = self.check.pass_lock.lock().await;
        self.check_pass_inner().await;
        let now = self.check.now();
        let mut inner = self.check.inner.lock().unwrap();
        if inner.damaged
            || !inner.stored.on
            || !self.check.has_key()
            || inner.stored.credentials.is_none()
        {
            return json!({"outcome": "unavailable"});
        }
        let today = day_string(now, inner.stored.device.utc_offset_secs);
        // iroh trial (D-97): snapshot before the mutable borrow below.
        let direct_rows = self
            .direct
            .report_snapshot(inner.stored.device.utc_offset_secs);
        let mut built = false;
        let outcome = {
            let stored = &mut inner.stored;
            let has_unreported = stored
                .sent
                .iter()
                .any(|row| row.result.is_some() && !row.reported)
                || stored.got.iter().any(|row| !row.reported)
                || stored.phone.iter().any(|row| !row.reported)
                // iroh trial (D-97): unreported direct rows also make "Send now" build.
                || self.direct.has_unreported();
            let no_report_today = stored.last_report_day.as_deref() != Some(today.as_str());
            if !has_unreported && !no_report_today {
                if stored.reports.is_empty() {
                    "nothing_new"
                } else {
                    "waiting"
                }
            } else {
                let used_today = stored.report_count_for(&today);
                if used_today >= 8 {
                    if stored.reports.is_empty() {
                        "limit"
                    } else {
                        "waiting"
                    }
                } else if stored.reports.len() >= MAX_REPORTS_WAITING_FORCED {
                    // A forced report builds only while fewer than two sealed reports wait:
                    // build nothing, and the rows stay unreported for a later report once
                    // uploads free a place. Presses can then never fill the waiting store,
                    // so the next automatic daily report cannot push a waiting one out.
                    "waiting"
                } else if Self::check_build_report(
                    &self.check,
                    stored,
                    now,
                    &today,
                    true,
                    &self.direct, // iroh trial (D-97)
                    direct_rows,  // iroh trial (D-97)
                ) {
                    built = true;
                    "made"
                } else if stored.reports.is_empty() {
                    "nothing_new"
                } else {
                    "waiting"
                }
            }
        };
        if built {
            // iroh trial (D-97): check store first, direct store second (M8).
            self.check.save_locked(&self.identity, &mut inner);
            if !inner.damaged {
                self.direct.save_after_report(&self.identity);
            }
            // A failed save marks the store damaged (and switches the feature off).
            if inner.damaged {
                return json!({"outcome": "unavailable"});
            }
        }
        json!({"outcome": outcome})
    }

    /// "Send a test message now" (D-101): note a test for every contact taking part and ask the
    /// silent ones again; the ordinary pass then sends both within its own places, limits and
    /// order. One test per contact waits at a time, and 30 seconds lie between two presses.
    pub(crate) async fn check_test_now(&self) -> Result<Value> {
        let _guard = self.check.pass_lock.lock().await;
        let now = self.check.now();
        {
            let inner = self.check.inner.lock().unwrap();
            ensure!(
                !inner.damaged && inner.stored.on,
                "delivery check is unavailable"
            );
            // A press "in the future" means the clock was set back: it blocks nothing.
            if inner.stored.last_button_press_ms.is_some_and(|last| {
                now.checked_sub(last)
                    .is_some_and(|gone| gone < TEST_NOW_COOLDOWN_MS)
            }) {
                bail!("cooldown");
            }
        }
        // Settle what has ended since the last pass, so it is not "still waiting".
        self.check_pass_inner().await;
        let contacts = self.check_contacts();
        let ways: BTreeSet<NodeId> = contacts
            .iter()
            .copied()
            .filter(|id| self.check_has_way(id))
            .collect();
        let (mut noted, mut still_waiting, mut not_sent) = (Vec::new(), Vec::new(), Vec::new());
        {
            let mut inner = self.check.inner.lock().unwrap();
            let stored = &mut inner.stored;
            for id in contacts {
                let waiting = stored.pairs.get(&id).and_then(|pair| pair.waiting_probe);
                let waiting_since = stored.later_button.get(&id).copied().or_else(|| {
                    let row = stored
                        .sent
                        .iter()
                        .find(|row| Some(row.message_id) == waiting);
                    row.map(|row| row.queued_ms)
                });
                if let Some(pair) = stored.pairs.get_mut(&id) {
                    if Self::taking_part(pair) {
                        pair.button_test_ms = waiting_since.or(Some(now));
                    } else if waiting_since.is_none() {
                        pair.button_test_ms = None;
                    }
                }
                match stored.pairs.get_mut(&id) {
                    Some(pair) if Self::taking_part(pair) => {
                        if waiting_since.is_some() {
                            still_waiting.push(id);
                        } else {
                            stored.later_button.insert(id, now);
                            noted.push(id);
                        }
                        continue;
                    }
                    // The pass above has put today's count of questions right.
                    Some(pair)
                        if !pair.peer_off
                            && pair.pending_on.is_none()
                            && ways.contains(&id)
                            && pair.on_attempts_today < MAX_ON_ATTEMPTS_PER_DAY
                            && pair.last_on_try_ms.is_none_or(|at| {
                                now.checked_sub(at)
                                    .is_none_or(|gone| gone >= BUTTON_REASK_MS)
                            }) =>
                    {
                        pair.need_on = true;
                        pair.on_next_try_ms = None;
                    }
                    _ => {}
                }
                not_sent.push(id);
            }
            stored.last_button_press_ms = Some(now);
            self.check.save_locked(&self.identity, &mut inner);
        }
        self.check_pass_inner().await;
        let inner = self.check.inner.lock().unwrap();
        ensure!(!inner.damaged, "delivery check is unavailable");
        let (later, sent): (Vec<NodeId>, Vec<NodeId>) = noted
            .into_iter()
            .partition(|id| inner.stored.later_button.contains_key(id));
        Ok(
            json!({"sent": sent, "later": later, "still_waiting": still_waiting,
                  "not_sent": not_sent, "next_press_ms": now + TEST_NOW_COOLDOWN_MS}),
        )
    }

    /// Record the host's upload outcome. A sealed report stays stored, unchanged, until its
    /// upload succeeds, so a retry sends the same bytes under the same id.
    pub(crate) fn check_uploaded(
        &self,
        id: Option<String>,
        deletion: bool,
        ok: bool,
    ) -> Result<Value> {
        let now = self.check.now();
        let mut inner = self.check.inner.lock().unwrap();
        ensure!(!inner.damaged, "delivery check is unavailable");
        let mut dirty = false;
        if ok {
            if deletion {
                if let Some(tester) = id {
                    let before = inner.stored.pending_deletes.len();
                    inner.stored.pending_deletes.retain(|c| c.tester != tester);
                    dirty = inner.stored.pending_deletes.len() != before;
                } else if !inner.stored.pending_deletes.is_empty() {
                    inner.stored.pending_deletes.remove(0);
                    dirty = true;
                }
            } else if let Some(id) = id {
                let active_tester = inner.stored.credentials.as_ref().map(|c| c.tester.clone());
                let before = inner.stored.reports.len();
                inner.stored.reports.retain(|report| {
                    !(report.id == id
                        && active_tester
                            .as_deref()
                            .is_none_or(|tester| report.tester == tester))
                });
                if inner.stored.reports.len() != before {
                    inner.stored.last_upload_ms = Some(now);
                    dirty = true;
                }
            }
        }
        if dirty {
            self.check.save_locked(&self.identity, &mut inner);
        }
        drop(inner); // check_status takes the same lock
        Ok(self.check_status())
    }
}

impl super::Node {
    /// Delivery check status for the settings screen (delivery check (D-94)).
    pub fn check_status(&self) -> Value {
        self.state.check_status()
    }

    /// Switch the delivery check on or off (delivery check (D-94)).
    pub async fn check_set(
        &self,
        on: bool,
        utc_offset_secs: i32,
        phone_model: Option<String>,
        android_version: Option<String>,
        app_version: Option<String>,
        delete_results: bool,
    ) -> Result<Value> {
        self.state
            .check_set(
                on,
                utc_offset_secs,
                phone_model,
                android_version,
                app_version,
                delete_results,
            )
            .await
    }

    /// The phone values changed while the node runs (time zone or clock).
    pub async fn check_renew_device(&self, values: DeviceValues) {
        self.state.check_renew_device(values).await
    }

    /// The next upload action for the host (delivery check (D-94)).
    pub async fn check_next_upload(&self) -> Value {
        self.state.check_next_upload().await
    }

    /// Build one more report now and report only the outcome (delivery check (D-94)).
    pub async fn check_send_now(&self) -> Value {
        self.state.check_send_now().await
    }

    /// Queue a manual test message to every contact taking part (delivery check (D-101)).
    pub async fn check_test_now(&self) -> Result<Value> {
        self.state.check_test_now().await
    }

    /// delivery check (D-101), tests only: set contacts with an active internet binding.
    #[cfg(any(test, feature = "test-support"))]
    pub fn check_set_internet_bindings_for_test(&self, peers: BTreeSet<NodeId>) {
        self.state.set_internet_bindings(peers);
    }

    /// Record an upload outcome (delivery check (D-94)).
    pub fn check_uploaded(&self, id: Option<String>, deletion: bool, ok: bool) -> Result<Value> {
        self.state.check_uploaded(id, deletion, ok)
    }

    /// Record an internet-state change for the report (delivery check (D-94)).
    pub fn check_record_internet(&self, reason: &str) {
        self.state.check_record_internet(reason);
    }

    /// tests only: drop sealed waiting reports (simulates uploads drained).
    #[cfg(any(test, feature = "test-support"))]
    pub fn check_drain_waiting_reports_for_test(&self) {
        self.state
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .reports
            .clear();
    }

    /// delivery check (D-94), tests only: install an owner key (derived from a test seed) after start.
    #[cfg(any(test, feature = "test-support"))]
    pub fn check_set_owner_key_for_test(&self, seed: [u8; 32]) {
        if let Ok(identity) = Identity::from_seed(seed) {
            self.state.check.set_key(identity.public_key());
        }
    }

    /// delivery check (D-94), tests only: fix the check clock at a wall time in milliseconds.
    #[cfg(any(test, feature = "test-support"))]
    pub fn check_set_now_for_test(&self, now: u64) {
        self.state.check.set_now(now);
    }

    /// delivery check (D-94), tests only: whether at least one probe is recorded delivered.
    #[cfg(any(test, feature = "test-support"))]
    pub fn check_has_delivered_probe_for_test(&self) -> bool {
        self.state
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .sent
            .iter()
            .any(|row| row.result.as_deref() == Some("delivered"))
    }

    /// delivery check (D-94), tests only: turn hook 2 off to stand in for an older build.
    #[cfg(any(test, feature = "test-support"))]
    pub fn check_set_hook2_off_for_test(&self, off: bool) {
        self.state.check.set_hook2_off(off);
    }
}

/// Create a delivery-check owner key file (mode 0600, never overwritten) and return only the
/// public key as 128 hex characters. The private key is never printed.
pub fn check_keygen(path: &Path) -> Result<String> {
    let identity = Identity::generate()?;
    storage::save_identity(path, &identity)?;
    Ok(identity.public_key().to_string())
}

/// Open one sealed report with the owner key file and return its sanitized compact JSON line.
pub fn check_open_report(key_path: &Path, sealed_path: &Path) -> Result<String> {
    let identity = storage::load_identity(key_path)?;
    let sealed = std::fs::read(sealed_path).context("read sealed report")?;
    let plain = identity.open_anonymous(&sealed)?;
    let value: Value = serde_json::from_slice(&plain).context("opened report is not valid JSON")?;
    let json = serde_json::to_string(&value)?;
    // L6: escape DEL, C1 controls and Unicode line separators so terminal output is safe.
    let mut safe = String::with_capacity(json.len());
    for ch in json.chars() {
        let code = ch as u32;
        if (0x7f..=0x9f).contains(&code) || code == 0x2028 || code == 0x2029 {
            use std::fmt::Write as _;
            let _ = write!(safe, "\\u{code:04x}");
        } else {
            safe.push(ch);
        }
    }
    Ok(safe)
}

#[cfg(test)]
#[path = "check_tests.rs"]
mod tests;
