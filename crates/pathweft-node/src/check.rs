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
use super::direct_check::DIRECT_REPORTS_PER_DAY;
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
const STORE_VERSION: u8 = storage::version::CHECK;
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
/// The server refuses a report whose day is further back than this.
const SERVER_REPORT_AGE_MS: u64 = 10 * 24 * 60 * 60 * 1000;
const MAX_PENDING_DELETES: usize = 16;
const MAX_DEVICE_FIELD_CHARS: usize = 80;
const MAX_REPORT_BYTES: usize = 64 * 1024;
/// testing telemetry (D-118): hard cap on serialized `"telemetry"` JSON inside a report.
const MAX_TELEMETRY_REPORT_BYTES: usize = 16 * 1024;
const MAX_TELEMETRY_DEVICE_STR_CHARS: usize = 40;
const MAX_TELEMETRY_MAP_KEYS: usize = 16;
const MAX_TELEMETRY_KEY_CHARS: usize = 32;
const MAX_TELEMETRY_LIST_PER_DAY: usize = 16;
const MAX_TELEMETRY_CRASH_NAME_CHARS: usize = 80;
const MAX_TELEMETRY_CRASH_WHERE_CHARS: usize = 100;
const MAX_TELEMETRY_CRASH_FRAMES: usize = 8;
const MAX_TELEMETRY_CRASH_FRAME_CHARS: usize = 120;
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
    utc_offset_secs: i32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peer_tester: Option<String>,
    /// We have sent `on` (or an answer to one) since we last turned on.
    we_on: bool,
    peer_on: bool,
    peer_off: bool,
    /// An `on` still has to go out (the first one, or an answer to theirs).
    need_on: bool,
    /// The `on` still to send is an answer to theirs.
    #[serde(default, skip_serializing_if = "is_false")]
    on_answer: bool,
    /// The `on` in flight: its outbox message id and the local day it was queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_on: Option<PendingSend>,
    /// When the last `on` to this contact was queued (fair order: least recent first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_on_try_ms: Option<u64>,
    /// Earliest time an expired `on` may be retried (6 hours; cleared when a nearby
    /// route newly appears or the contact contacts us).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    on_next_try_ms: Option<u64>,
    /// The local day `on_attempts_today` belongs to, and how many `on`s went out that day.
    on_attempt_day: String,
    on_attempts_today: u32,
    /// Whether a nearby route to this contact existed at the last pass (a false-to-true
    /// change means a nearby route newly appeared).
    had_nearby_route: bool,
    /// Whether the `on` in `pending_on` is an answer (answers have their own places).
    #[serde(default, skip_serializing_if = "is_false")]
    pending_on_answer: bool,
    /// Whether any way to this contact existed at the last pass (a false-to-true change
    /// clears the retry wait, like a newly appeared nearby route).
    had_way: bool,
    next_seq: u64,
    /// The same for button probes, counted from `BUTTON_SEQ_BASE`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    button_next_seq: u64,
    /// The local day `prog_mask` belongs to, and which of its windows are done.
    prog_day: String,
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
    tries: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
    /// `delivered`, `expired` or `skipped` once final.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<String>,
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
    on: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credentials: Option<Credentials>,
    /// Deletions the server has not confirmed yet (FIFO, bounded). The number and upload key
    /// survive only while listed here, and a later switch-on or second delete keeps earlier ones.
    pending_deletes: Vec<Credentials>,
    device: DeviceInfo,
    /// Set when a new UTC offset moved the local date back: no daily window is planned until
    /// the local date is this day again, so none runs twice. With the time it was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    windows_from: Option<(String, u64)>,
    pairs: BTreeMap<NodeId, Pair>,
    sent: Vec<SentRow>,
    got: Vec<GotRow>,
    phone: Vec<PhoneRow>,
    reports: Vec<PendingReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_report: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_report_day: Option<String>,
    /// Report ids used per local day (`day -> count`), kept for about ten days.
    report_ids_used: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_upload_ms: Option<u64>,
    off_sends: Vec<OffSend>,
    /// The local day an `off` answer was last sent to a contact (the once-a-day pacing of
    /// answers from a phone whose switch is off). Kept across switch-offs; it is not a log row.
    off_replies: BTreeMap<NodeId, String>,
    /// `off` notes queued in the outbox and still waiting, by contact (answers have their
    /// own places; this counts them).
    off_waiting: BTreeMap<NodeId, Uuid>,
    /// Button tests not queued yet, by contact, with the time of the press (D-101): they wait
    /// for a way to the contact and a free probe place, for 24 hours.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    later_button: BTreeMap<NodeId, u64>,
    /// The newest press of the button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_button_press_ms: Option<u64>,
    /// testing telemetry (D-118): kept optional with default so 0.3.20 stores upgrade cleanly.
    #[serde(default, skip_serializing_if = "TelemetryStore::is_empty")]
    telemetry: TelemetryStore,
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
            report_ids_used: BTreeMap::new(),
            last_upload_ms: None,
            off_sends: Vec::new(),
            off_replies: BTreeMap::new(),
            off_waiting: BTreeMap::new(),
            later_button: BTreeMap::new(),
            last_button_press_ms: None,
            telemetry: TelemetryStore::default(),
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

    /// How many report ids were used on `day`.
    fn report_count_for(&self, day: &str) -> u32 {
        self.report_ids_used.get(day).copied().unwrap_or(0)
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

    /// Drop log rows older than seven days, then rows past the hard cap: those of button tests
    /// first (D-101), and the oldest first.
    fn prune(&mut self, now_ms: u64) {
        let cutoff = now_ms.saturating_sub(7 * DAY_MS as u64);
        self.sent.retain(|row| row.queued_ms >= cutoff);
        self.got.retain(|row| row.at_ms >= cutoff);
        self.phone.retain(|row| row.at_ms >= cutoff);
        self.telemetry.prune(cutoff); // testing telemetry (D-118)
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
    /// testing telemetry (D-118): lock-free counters for engine, radios and message buckets.
    pub(crate) telemetry: Arc<TelemetryCounters>,
    /// testing telemetry (D-118, E-131): wall time of the last state save that included the
    /// counters, and whether moved counters still wait for a save (at most once a minute).
    telemetry_saved_ms: std::sync::atomic::AtomicU64,
    telemetry_unsaved: std::sync::atomic::AtomicBool,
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
    /// The host's current UTC offset in seconds (0 until a host reports one). Nearby uses
    /// it only to place its 4 a.m. day-key change.
    pub(crate) fn utc_offset_secs(&self) -> i32 {
        self.inner.lock().unwrap().stored.device.utc_offset_secs
    }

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
            telemetry: Arc::new(TelemetryCounters::default()), // testing telemetry (D-118)
            telemetry_saved_ms: std::sync::atomic::AtomicU64::new(0),
            telemetry_unsaved: std::sync::atomic::AtomicBool::new(false),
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

    /// testing telemetry (D-118, E-131): move the live counters into the saved `unreported`
    /// snapshot. The caller holds the inner lock; returns true when anything moved.
    fn drain_live_into(&self, stored: &mut Stored) -> bool {
        let taken = self.telemetry.take_live();
        if taken.is_zero() {
            return false;
        }
        stored.telemetry.unreported.add_from(&taken);
        self.telemetry_unsaved
            .store(true, std::sync::atomic::Ordering::Relaxed);
        true
    }

    /// Save the moved counters alone at most once a minute (the check state can be large).
    fn telemetry_save_due(&self, now: u64) -> bool {
        let last = self
            .telemetry_saved_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        last == 0 || now.saturating_sub(last) >= 60_000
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
        let stored: Stored = serde_json::from_slice(&plain)?;
        stored.validate(owner)?;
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
        // testing telemetry (D-118, E-131): whenever the state is saved anyway, include the
        // live counters waiting to be reported.
        if inner.stored.on {
            let taken = self.telemetry.take_live();
            if !taken.is_zero() {
                inner.stored.telemetry.unreported.add_from(&taken);
            }
        }
        let now = self.now();
        inner.stored.prune(now);
        if self.save_inner(identity, &inner.stored).is_err() {
            inner.damaged = true;
            inner.stored.on = false;
        } else if inner.stored.on {
            self.telemetry_unsaved
                .store(false, std::sync::atomic::Ordering::Relaxed);
            self.telemetry_saved_ms
                .store(now, std::sync::atomic::Ordering::Relaxed);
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

pub(crate) fn failure_name(failure: Failure) -> &'static str {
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
        crate::outbox::Over::Internet => "internet",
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
    pub(crate) fn check_contacts(&self) -> Vec<NodeId> {
        // Release the contacts read guard before calling `is_blocked` (blocks comes before
        // contacts) or `is_scoped_sender` (which re-reads contacts).
        let ids: Vec<NodeId> = self.contacts.read().unwrap().keys().copied().collect();
        let mut contacts: Vec<NodeId> = ids
            .into_iter()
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
                    sent_at_ms: crate::outbox::now_ms()?,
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
        let engine_now = self.engine_snapshot(); // testing telemetry (D-118): before check.inner lock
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
            // testing telemetry (D-118, E-131): move live counters into the saved snapshot on
            // the pass; save for that reason alone at most once a minute.
            if inner.stored.on {
                self.check.drain_live_into(&mut inner.stored);
                if self
                    .check
                    .telemetry_unsaved
                    .load(std::sync::atomic::Ordering::Relaxed)
                    && self.check.telemetry_save_due(now)
                {
                    self.check.save_locked(&self.identity, &mut inner);
                    if inner.damaged {
                        return;
                    }
                }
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
                    if ((is_nearby && !pair.had_nearby_route) || (is_way && !pair.had_way))
                        && pair.on_next_try_ms.take().is_some()
                    {
                        dirty = true;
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
                let lost = self.direct.take_lost_rows();
                if lost > 0 {
                    stored.phone.push(PhoneRow {
                        at_ms: now,
                        day: today.clone(),
                        event: format!("direct_rows_dropped {lost}"),
                        internet: None,
                        reported: false,
                    });
                    dirty = true;
                }
                let first_today = stored.last_report_day.as_deref() != Some(today.as_str());
                // A further report the same day while a full section of rows waits.
                // The saved count gates it too (four of the day's eight report
                // numbers stay free for other reports), so a restart, which
                // resets the in-memory row cap, cannot spend them all on rows.
                let more_rows = !first_today
                    && stored.reports.len() < MAX_REPORTS_WAITING_FORCED
                    && stored.report_count_for(&today) < DIRECT_REPORTS_PER_DAY
                    && self
                        .direct
                        .wants_report(&today, offset, stored.report_count_for(&today));
                let direct_rows = if first_today || more_rows {
                    self.direct.report_snapshot(offset)
                } else {
                    Vec::new()
                };
                if Self::check_build_report(
                    &self.check,
                    stored,
                    now,
                    &today,
                    more_rows,
                    &self.direct,
                    direct_rows,
                    engine_now,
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
    #[allow(clippy::too_many_arguments)]
    fn check_build_report(
        check: &CheckState,
        stored: &mut Stored,
        now: u64,
        today: &str,
        force: bool,
        // iroh trial (D-97): unreported direct rows plus their store; remove with it.
        direct: &super::direct_check::DirectState,
        direct_rows: Vec<super::direct_check::DirectReportRow>,
        // testing telemetry (D-118): snapshot of engine counters and bucket counts.
        engine_now: EngineSnapshot,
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
        // Only a report built with fewer than two waiting carries rows, so it is
        // never one of those pushed out below.
        if stored.reports.len() >= MAX_REPORTS_WAITING_FORCED || !direct.report_section_free(today)
        {
            direct_part.clear();
        }
        // The oldest rows go first; what does not fit waits for the next report.
        let mut size = 1;
        let fits = direct_part
            .iter()
            .take_while(|(_, v, _)| {
                size += v.to_string().len() + 1;
                size <= super::direct_check::MAX_DIRECT_REPORT_BYTES
            })
            .count();
        let direct_waits = fits < direct_part.len();
        direct_part.truncate(fits);
        let report_id = format!("{}-{}", today, count);
        // testing telemetry (D-118, E-131): move the live counters into `unreported` and take
        // everything not yet in a report. If the build fails they stay in `unreported`; when
        // the sealed report is stored, `unreported` is zeroed in the same state save. The
        // report itself is retried until accepted, so nothing is counted twice.
        check.drain_live_into(stored);
        let counts = stored.telemetry.unreported.clone();
        // testing telemetry (D-118): build optional telemetry section (omitted when empty).
        let (telemetry_value, telemetry_commit) = build_telemetry_report(
            &stored.telemetry,
            &check.telemetry,
            &engine_now,
            offset,
            today,
            &counts,
        );
        let build = |sent: &[(usize, Value, u64)],
                     got: &[(usize, Value, u64)],
                     phone: &[(usize, Value, u64)],
                     direct_part: &[(super::direct_check::DirectRowKey, Value, u64)],
                     direct_present: bool,
                     telemetry_value: Option<&Value>,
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
            // testing telemetry (D-118): omit when empty so 0.3.15-0.3.20 reports stay byte-compatible.
            if let Some(telemetry) = telemetry_value {
                value["telemetry"] = telemetry.clone();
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
                !direct_part.is_empty() || direct_waits, // iroh trial (D-97)
                telemetry_value.as_ref(),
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
                // testing telemetry (D-118, E-131): the report now carries these counts, so
                // clear `unreported` in the same save that stores it.
                stored.telemetry.unreported = TelemetrySnapshot::default();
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
                    if !keys.is_empty() {
                        direct.note_report_section(today);
                    }
                }
                // testing telemetry (D-118): commit deltas and mark reported entries.
                commit_telemetry_report(
                    &mut stored.telemetry,
                    &check.telemetry,
                    &engine_now,
                    telemetry_commit,
                );
                stored.reports.push(PendingReport {
                    id: report_id.clone(),
                    tester: credentials.tester.clone(),
                    sealed,
                });
                while stored.reports.len() > MAX_REPORTS_WAITING {
                    // The two oldest may hold test rows, which must not be lost, so
                    // the third goes. A head the server no longer takes (over 10
                    // days old) goes first, or it would block the queue for good.
                    let cutoff = day_string(now.saturating_sub(SERVER_REPORT_AGE_MS), offset);
                    let stale = stored.reports[0].id < cutoff;
                    stored.reports.remove(if stale { 0 } else { 2 });
                    stored.phone.push(PhoneRow {
                        at_ms: now,
                        day: today.to_owned(),
                        event: "report_dropped".into(),
                        internet: None,
                        reported: false,
                    });
                }
                stored.last_report = Some(value);
                stored.last_report_day = Some(today.to_owned());
                stored.report_ids_used.insert(today.to_owned(), count + 1);
                stored.prune_report_days(today);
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
                        // iroh trial (D-97): the newest waits; it stays unsent.
                        direct_part.pop();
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
        // Snapshot before taking the check lock: counters from while testing was off must
        // never appear as a delta in the first report after switching on.
        let engine_now = self.engine_snapshot();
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
                    stored.telemetry = TelemetryStore::default(); // testing telemetry (D-118)
                    self.check.telemetry.reset_all();
                    *self.check.telemetry.last_engine.lock().unwrap() = engine_now;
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
                stored.telemetry = TelemetryStore::default(); // testing telemetry (D-118)
                self.check.telemetry.reset_all();
                *self.check.telemetry.last_engine.lock().unwrap() = engine_now;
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
            self.direct_stop_delivery_off(delete_results).await;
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
        let engine_now = self.engine_snapshot(); // testing telemetry (D-118): before check.inner lock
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
                || self.direct.has_unreported()
                // testing telemetry (D-118)
                || stored.telemetry.has_unreported()
                || self.check.telemetry.has_unreported(&engine_now);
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
                    engine_now,   // testing telemetry (D-118)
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
                let uploaded: Vec<String> = inner
                    .stored
                    .reports
                    .iter()
                    .filter(|report| {
                        report.id == id
                            && active_tester
                                .as_deref()
                                .is_none_or(|tester| report.tester == tester)
                    })
                    .map(|report| report.id.clone())
                    .collect();
                if !uploaded.is_empty() {
                    // testing telemetry (D-118, E-131): the report is accepted; its counts
                    // were already cleared when it was built. Drop the report from the state.
                    inner
                        .stored
                        .reports
                        .retain(|report| !uploaded.contains(&report.id));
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

    /// testing telemetry (D-118, E-131): handle for relay code outside this crate.
    pub fn telemetry_handle(&self) -> TelemetryHandle {
        self.state.telemetry_handle()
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

    /// Ingest testing telemetry from the Android host (testing telemetry (D-118)).
    pub async fn check_ingest_telemetry(&self, input: TelemetryInput) -> Result<Value> {
        self.state.check_ingest_telemetry(input).await
    }

    /// Record a native panic op name without blocking or panicking (testing telemetry (D-118)).
    pub fn check_record_native_panic(&self, op: &str) {
        self.state.check_record_native_panic(op);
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

// --- testing telemetry (D-118) -----------------------------------------------------------------

const FREE_STORAGE_ALLOWLIST: &[&str] = &["lt500mb", "lt2gb", "ok", "unknown"];
const STANDBY_BUCKET_ALLOWLIST: &[&str] = &[
    "active",
    "working_set",
    "frequent",
    "rare",
    "restricted",
    "exempt",
    "unknown",
];
const KEEP_RUNNING_ALLOWLIST: &[&str] =
    &["allowed", "may_pause", "background_restricted", "unknown"];
const GUIDE_ALLOWLIST: &[&str] = &["unseen", "done", "skipped"];
const CRASH_KIND_ALLOWLIST: &[&str] = &[
    "kotlin_crash",
    "native_panic",
    "node_start_failed",
    "fgs_refused",
];
const EXIT_REASON_ALLOWLIST: &[&str] = &[
    "anr",
    "crash",
    "crash_native",
    "excessive_resource_usage",
    "freezer",
    "initialization_failure",
    "low_memory",
    "other",
    "permission_change",
    "self_exit",
    "signaled",
    "user_requested",
    "user_stopped",
    "unknown",
];
const EXIT_IMPORTANCE_ALLOWLIST: &[&str] = &[
    "foreground",
    "foreground_service",
    "visible",
    "perceptible",
    "cached",
    "gone",
    "other",
    "unknown",
];
const MARK_TAG_ALLOWLIST: &[&str] = &[
    "message_stuck",
    "bluetooth_dropped",
    "wifi_internet_issue",
    "app_froze_slow",
    "battery_killed",
];

fn allowlisted(value: &str, allowed: &[&str]) -> bool {
    allowed.contains(&value)
}

fn sanitize_printable_ascii(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn sanitize_safe_key(text: &str) -> Option<String> {
    let key: String = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
        .take(MAX_TELEMETRY_KEY_CHARS)
        .collect();
    if key.is_empty() { None } else { Some(key) }
}

fn merge_count_map(dst: &mut BTreeMap<String, u64>, src: &BTreeMap<String, u64>) {
    for (raw_key, &count) in src {
        if count == 0 {
            continue;
        }
        let Some(key) = sanitize_safe_key(raw_key) else {
            continue;
        };
        if let Some(existing) = dst.get_mut(&key) {
            *existing = existing.saturating_add(count);
        } else if dst.len() < MAX_TELEMETRY_MAP_KEYS {
            dst.insert(key, count);
        }
    }
}

fn merge_fail_map(dst: &mut BTreeMap<String, u32>, raw_reason: &str) {
    let Some(key) = sanitize_safe_key(raw_reason) else {
        return;
    };
    if let Some(existing) = dst.get_mut(&key) {
        *existing = existing.saturating_add(1);
    } else if dst.len() < MAX_TELEMETRY_MAP_KEYS {
        dst.insert(key, 1);
    }
}

fn contacts_bucket(count: usize) -> &'static str {
    match count {
        0 => "0",
        1..=3 => "1-3",
        4..=10 => "4-10",
        _ => "11+",
    }
}

fn groups_bucket(count: usize) -> &'static str {
    match count {
        0 => "0",
        1..=2 => "1-2",
        _ => "3+",
    }
}

fn path_index(left: Option<&crate::outbox::Left>) -> usize {
    use crate::outbox::Over;
    match left.map(|left| left.over) {
        Some(Over::Bluetooth) => 0,
        Some(Over::Lan) => 1,
        Some(Over::Internet | Over::Mailbox) => 3,
        _ => 4,
    }
}

fn hops_index(left: Option<&crate::outbox::Left>) -> usize {
    use crate::outbox::Over;
    match left {
        Some(left) => match left.hops {
            Some([1, 1]) => 0,
            Some(_) => 1,
            None => match left.over {
                Over::Bluetooth | Over::Lan => 0,
                _ => 1,
            },
        },
        None => 1,
    }
}

fn latency_index(ms: u64) -> usize {
    if ms < 5_000 {
        0
    } else if ms < 30_000 {
        1
    } else if ms < 300_000 {
        2
    } else if ms < 3_600_000 {
        3
    } else {
        4
    }
}

/// Top-level input for `"check_telemetry"` (docs/testing-telemetry-design.md).
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryInput {
    #[serde(default)]
    pub device: Option<TelemetryDeviceInput>,
    #[serde(default)]
    pub health: Option<TelemetryHealthInput>,
    #[serde(default)]
    pub radios: Option<TelemetryRadiosInput>,
    #[serde(default)]
    pub crashes: Vec<TelemetryCrashInput>,
    #[serde(default)]
    pub exits: Vec<TelemetryExitInput>,
    #[serde(default)]
    pub marks: Vec<TelemetryMarkInput>,
    #[serde(default)]
    pub urgent: bool,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryDeviceInput {
    #[serde(default)]
    pub brand: Option<String>,
    #[serde(default)]
    pub manufacturer: Option<String>,
    #[serde(default)]
    pub api: Option<u32>,
    #[serde(default)]
    pub patch: Option<String>,
    #[serde(default)]
    pub play_services: Option<bool>,
    #[serde(default)]
    pub ble_central: Option<bool>,
    #[serde(default)]
    pub wifi_aware: Option<bool>,
    #[serde(default)]
    pub wifi_direct: Option<bool>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryPermsInput {
    #[serde(default)]
    pub ble_connect: Option<bool>,
    #[serde(default)]
    pub ble_advertise: Option<bool>,
    #[serde(default)]
    pub ble_scan: Option<bool>,
    #[serde(default)]
    pub nearby_wifi: Option<bool>,
    #[serde(default)]
    pub notifications: Option<bool>,
    #[serde(default)]
    pub local_network: Option<bool>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetrySwitchesInput {
    #[serde(default)]
    pub network: Option<bool>,
    #[serde(default)]
    pub internet: Option<bool>,
    #[serde(default)]
    pub mobile_data: Option<bool>,
    #[serde(default)]
    pub protected_links: Option<bool>,
    #[serde(default)]
    pub forward_secrecy: Option<bool>,
    #[serde(default)]
    pub start_by_itself: Option<bool>,
    #[serde(default)]
    pub direct_trial: Option<bool>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryMilestonesInput {
    #[serde(default)]
    pub guide: Option<String>,
    #[serde(default)]
    pub has_contact: Option<bool>,
    #[serde(default)]
    pub has_group: Option<bool>,
    #[serde(default)]
    pub invite_link_app: Option<u32>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryHealthInput {
    #[serde(default)]
    pub standby_bucket: Option<String>,
    #[serde(default)]
    pub keep_running: Option<String>,
    #[serde(default)]
    pub power_save: Option<bool>,
    #[serde(default)]
    pub ram_median_mb: Option<u32>,
    #[serde(default)]
    pub ram_peak_mb: Option<u32>,
    #[serde(default)]
    pub data_kb: Option<u64>,
    #[serde(default)]
    pub free_storage: Option<String>,
    #[serde(default)]
    pub perms: Option<TelemetryPermsInput>,
    #[serde(default)]
    pub switches: Option<TelemetrySwitchesInput>,
    #[serde(default)]
    pub milestones: Option<TelemetryMilestonesInput>,
    #[serde(default)]
    pub doze_entries_delta: Option<u64>,
    #[serde(default)]
    pub uptime_min_delta: Option<u64>,
    #[serde(default)]
    pub boot_restores_delta: Option<u64>,
    #[serde(default)]
    pub boot_refusals_delta: Option<u64>,
    #[serde(default)]
    pub cpu_ms_delta: Option<u64>,
    #[serde(default)]
    pub tx_kb_delta: Option<u64>,
    #[serde(default)]
    pub rx_kb_delta: Option<u64>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryRadiosInput {
    #[serde(default)]
    pub ble_accepted: Option<u64>,
    #[serde(default)]
    pub ble_dialled: Option<u64>,
    #[serde(default)]
    pub ble_dial_fail: Option<u64>,
    #[serde(default)]
    pub ble_short_drop: Option<u64>,
    #[serde(default)]
    pub ble_peak_links: Option<u32>,
    #[serde(default)]
    pub ble_errors: Option<BTreeMap<String, u64>>,
    #[serde(default)]
    pub lan_peers: Option<u32>,
    #[serde(default)]
    pub aware_ok: Option<u64>,
    #[serde(default)]
    pub aware_fail: Option<u64>,
    #[serde(default)]
    pub p2p_ok: Option<u64>,
    #[serde(default)]
    pub p2p_fail: Option<u64>,
    #[serde(default)]
    pub wifi_errors: Option<BTreeMap<String, u64>>,
    #[serde(default)]
    pub relay_connects: Option<u64>,
    #[serde(default)]
    pub relay_disconnects: Option<u64>,
    #[serde(default)]
    pub relay_429: Option<u64>,
    #[serde(default)]
    pub relay_pub_fail: Option<u64>,
    #[serde(default)]
    pub relay_qualify: Option<BTreeMap<String, u64>>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryCrashInput {
    pub at_ms: u64,
    pub kind: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, rename = "where")]
    pub where_: Option<String>,
    #[serde(default)]
    pub frames: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryExitInput {
    pub at_ms: u64,
    pub reason: String,
    pub importance: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryMarkInput {
    pub at_ms: u64,
    pub tag: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetryDevice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brand: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manufacturer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    play_services: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ble_central: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wifi_aware: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wifi_direct: Option<bool>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetryPerms {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ble_connect: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ble_advertise: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ble_scan: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nearby_wifi: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notifications: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_network: Option<bool>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetrySwitches {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    internet: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mobile_data: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protected_links: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    forward_secrecy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_by_itself: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    direct_trial: Option<bool>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetryMilestones {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    guide: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    has_contact: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    has_group: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invite_link_app: Option<u32>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetryHealth {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    standby_bucket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep_running: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    power_save: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ram_median_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ram_peak_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data_kb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    free_storage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    perms: Option<TelemetryPerms>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    switches: Option<TelemetrySwitches>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    milestones: Option<TelemetryMilestones>,
    doze_entries_delta: u64,
    uptime_min_delta: u64,
    boot_restores_delta: u64,
    boot_refusals_delta: u64,
    cpu_ms_delta: u64,
    tx_kb_delta: u64,
    rx_kb_delta: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetryRadios {
    ble_accepted: u64,
    ble_dialled: u64,
    ble_dial_fail: u64,
    ble_short_drop: u64,
    ble_peak_links: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ble_errors: BTreeMap<String, u64>,
    lan_peers: u32,
    aware_ok: u64,
    aware_fail: u64,
    p2p_ok: u64,
    p2p_fail: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    wifi_errors: BTreeMap<String, u64>,
    relay_connects: u64,
    relay_disconnects: u64,
    relay_429: u64,
    relay_pub_fail: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    relay_qualify: BTreeMap<String, u64>,
}

impl TelemetryRadios {
    fn is_empty(&self) -> bool {
        self.ble_accepted == 0
            && self.ble_dialled == 0
            && self.ble_dial_fail == 0
            && self.ble_short_drop == 0
            && self.ble_peak_links == 0
            && self.ble_errors.is_empty()
            && self.lan_peers == 0
            && self.aware_ok == 0
            && self.aware_fail == 0
            && self.p2p_ok == 0
            && self.p2p_fail == 0
            && self.wifi_errors.is_empty()
            && self.relay_connects == 0
            && self.relay_disconnects == 0
            && self.relay_429 == 0
            && self.relay_pub_fail == 0
            && self.relay_qualify.is_empty()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetryCrash {
    at_ms: u64,
    day: String,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    where_: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    frames: Vec<String>,
    reported: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetryExit {
    at_ms: u64,
    day: String,
    reason: String,
    importance: String,
    reported: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetryMark {
    at_ms: u64,
    day: String,
    tag: String,
    reported: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TelemetryStore {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device: Option<TelemetryDevice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    health: Option<TelemetryHealth>,
    #[serde(default, skip_serializing_if = "TelemetryRadios::is_empty")]
    radios: TelemetryRadios,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    crashes: Vec<TelemetryCrash>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    exits: Vec<TelemetryExit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    marks: Vec<TelemetryMark>,
    /// testing telemetry (D-118, E-131): aggregate message and relay counters not yet in a
    /// sealed report. Saved with this store; omitted when zero so old stores read unchanged.
    #[serde(default, skip_serializing_if = "TelemetrySnapshot::is_zero")]
    unreported: TelemetrySnapshot,
    dirty: bool,
}

impl TelemetryStore {
    fn is_empty(&self) -> bool {
        self.device.is_none()
            && self.health.is_none()
            && self.radios.is_empty()
            && self.crashes.is_empty()
            && self.exits.is_empty()
            && self.marks.is_empty()
            && self.unreported.is_zero()
            && !self.dirty
    }

    fn has_unreported(&self) -> bool {
        self.dirty
            || !self.unreported.is_zero()
            || self.crashes.iter().any(|c| !c.reported)
            || self.exits.iter().any(|e| !e.reported)
            || self.marks.iter().any(|m| !m.reported)
    }

    fn prune(&mut self, cutoff_ms: u64) {
        self.crashes.retain(|c| c.at_ms >= cutoff_ms);
        self.exits.retain(|e| e.at_ms >= cutoff_ms);
        self.marks.retain(|m| m.at_ms >= cutoff_ms);
    }

    fn ingest(&mut self, input: TelemetryInput, offset_secs: i32) -> bool {
        let mut changed = false;
        if let Some(d) = input.device {
            let dev = self.device.get_or_insert_with(TelemetryDevice::default);
            if let Some(v) = d.brand {
                dev.brand = Some(sanitize_printable_ascii(&v, MAX_TELEMETRY_DEVICE_STR_CHARS));
            }
            if let Some(v) = d.manufacturer {
                dev.manufacturer =
                    Some(sanitize_printable_ascii(&v, MAX_TELEMETRY_DEVICE_STR_CHARS));
            }
            if let Some(v) = d.api {
                dev.api = Some(v);
            }
            if let Some(v) = d.patch {
                dev.patch = Some(sanitize_printable_ascii(&v, MAX_TELEMETRY_DEVICE_STR_CHARS));
            }
            if let Some(v) = d.play_services {
                dev.play_services = Some(v);
            }
            if let Some(v) = d.ble_central {
                dev.ble_central = Some(v);
            }
            if let Some(v) = d.wifi_aware {
                dev.wifi_aware = Some(v);
            }
            if let Some(v) = d.wifi_direct {
                dev.wifi_direct = Some(v);
            }
            changed = true;
        }
        if let Some(h) = input.health {
            let health = self.health.get_or_insert_with(TelemetryHealth::default);
            if let Some(v) = h.standby_bucket
                && allowlisted(&v, STANDBY_BUCKET_ALLOWLIST)
            {
                health.standby_bucket = Some(v);
            }
            if let Some(v) = h.keep_running
                && allowlisted(&v, KEEP_RUNNING_ALLOWLIST)
            {
                health.keep_running = Some(v);
            }
            if let Some(v) = h.power_save {
                health.power_save = Some(v);
            }
            if let Some(v) = h.ram_median_mb {
                health.ram_median_mb = Some(v);
            }
            if let Some(v) = h.ram_peak_mb {
                health.ram_peak_mb = Some(health.ram_peak_mb.map_or(v, |prev| prev.max(v)));
            }
            if let Some(v) = h.data_kb {
                health.data_kb = Some(v);
            }
            if let Some(v) = h.free_storage
                && allowlisted(&v, FREE_STORAGE_ALLOWLIST)
            {
                health.free_storage = Some(v);
            }
            if let Some(p) = h.perms {
                let perms = health.perms.get_or_insert_with(TelemetryPerms::default);
                if let Some(v) = p.ble_connect {
                    perms.ble_connect = Some(v);
                }
                if let Some(v) = p.ble_advertise {
                    perms.ble_advertise = Some(v);
                }
                if let Some(v) = p.ble_scan {
                    perms.ble_scan = Some(v);
                }
                if let Some(v) = p.nearby_wifi {
                    perms.nearby_wifi = Some(v);
                }
                if let Some(v) = p.notifications {
                    perms.notifications = Some(v);
                }
                if let Some(v) = p.local_network {
                    perms.local_network = Some(v);
                }
            }
            if let Some(s) = h.switches {
                let sw = health
                    .switches
                    .get_or_insert_with(TelemetrySwitches::default);
                if let Some(v) = s.network {
                    sw.network = Some(v);
                }
                if let Some(v) = s.internet {
                    sw.internet = Some(v);
                }
                if let Some(v) = s.mobile_data {
                    sw.mobile_data = Some(v);
                }
                if let Some(v) = s.protected_links {
                    sw.protected_links = Some(v);
                }
                if let Some(v) = s.forward_secrecy {
                    sw.forward_secrecy = Some(v);
                }
                if let Some(v) = s.start_by_itself {
                    sw.start_by_itself = Some(v);
                }
                if let Some(v) = s.direct_trial {
                    sw.direct_trial = Some(v);
                }
            }
            if let Some(m) = h.milestones {
                let ms = health
                    .milestones
                    .get_or_insert_with(TelemetryMilestones::default);
                if let Some(v) = m.guide
                    && allowlisted(&v, GUIDE_ALLOWLIST)
                {
                    ms.guide = Some(v);
                }
                if let Some(v) = m.has_contact {
                    ms.has_contact = Some(v);
                }
                if let Some(v) = m.has_group {
                    ms.has_group = Some(v);
                }
                if let Some(v) = m.invite_link_app {
                    ms.invite_link_app = Some(ms.invite_link_app.unwrap_or(0).saturating_add(v));
                }
            }
            if let Some(v) = h.doze_entries_delta {
                health.doze_entries_delta = health.doze_entries_delta.saturating_add(v);
            }
            if let Some(v) = h.uptime_min_delta {
                health.uptime_min_delta = health.uptime_min_delta.saturating_add(v);
            }
            if let Some(v) = h.boot_restores_delta {
                health.boot_restores_delta = health.boot_restores_delta.saturating_add(v);
            }
            if let Some(v) = h.boot_refusals_delta {
                health.boot_refusals_delta = health.boot_refusals_delta.saturating_add(v);
            }
            if let Some(v) = h.cpu_ms_delta {
                health.cpu_ms_delta = health.cpu_ms_delta.saturating_add(v);
            }
            if let Some(v) = h.tx_kb_delta {
                health.tx_kb_delta = health.tx_kb_delta.saturating_add(v);
            }
            if let Some(v) = h.rx_kb_delta {
                health.rx_kb_delta = health.rx_kb_delta.saturating_add(v);
            }
            changed = true;
        }
        if let Some(r) = input.radios {
            let rad = &mut self.radios;
            if let Some(v) = r.ble_accepted {
                rad.ble_accepted = rad.ble_accepted.saturating_add(v);
            }
            if let Some(v) = r.ble_dialled {
                rad.ble_dialled = rad.ble_dialled.saturating_add(v);
            }
            if let Some(v) = r.ble_dial_fail {
                rad.ble_dial_fail = rad.ble_dial_fail.saturating_add(v);
            }
            if let Some(v) = r.ble_short_drop {
                rad.ble_short_drop = rad.ble_short_drop.saturating_add(v);
            }
            if let Some(v) = r.ble_peak_links {
                rad.ble_peak_links = rad.ble_peak_links.max(v);
            }
            if let Some(ref map) = r.ble_errors {
                merge_count_map(&mut rad.ble_errors, map);
            }
            if let Some(v) = r.lan_peers {
                rad.lan_peers = rad.lan_peers.max(v);
            }
            if let Some(v) = r.aware_ok {
                rad.aware_ok = rad.aware_ok.saturating_add(v);
            }
            if let Some(v) = r.aware_fail {
                rad.aware_fail = rad.aware_fail.saturating_add(v);
            }
            if let Some(v) = r.p2p_ok {
                rad.p2p_ok = rad.p2p_ok.saturating_add(v);
            }
            if let Some(v) = r.p2p_fail {
                rad.p2p_fail = rad.p2p_fail.saturating_add(v);
            }
            if let Some(ref map) = r.wifi_errors {
                merge_count_map(&mut rad.wifi_errors, map);
            }
            if let Some(v) = r.relay_connects {
                rad.relay_connects = rad.relay_connects.saturating_add(v);
            }
            if let Some(v) = r.relay_disconnects {
                rad.relay_disconnects = rad.relay_disconnects.saturating_add(v);
            }
            if let Some(v) = r.relay_429 {
                rad.relay_429 = rad.relay_429.saturating_add(v);
            }
            if let Some(v) = r.relay_pub_fail {
                rad.relay_pub_fail = rad.relay_pub_fail.saturating_add(v);
            }
            if let Some(ref map) = r.relay_qualify {
                merge_count_map(&mut rad.relay_qualify, map);
            }
            changed = true;
        }
        for c in input.crashes {
            if !allowlisted(&c.kind, CRASH_KIND_ALLOWLIST) {
                continue;
            }
            let day = day_string(c.at_ms, offset_secs);
            if self.crashes.iter().filter(|x| x.day == day).count() >= MAX_TELEMETRY_LIST_PER_DAY {
                continue;
            }
            let name = c
                .name
                .map(|s| sanitize_printable_ascii(&s, MAX_TELEMETRY_CRASH_NAME_CHARS))
                .filter(|s| !s.is_empty());
            let where_ = c
                .where_
                .map(|s| sanitize_printable_ascii(&s, MAX_TELEMETRY_CRASH_WHERE_CHARS))
                .filter(|s| !s.is_empty());
            let frames: Vec<String> = c
                .frames
                .into_iter()
                .take(MAX_TELEMETRY_CRASH_FRAMES)
                .map(|s| sanitize_printable_ascii(&s, MAX_TELEMETRY_CRASH_FRAME_CHARS))
                .filter(|s| !s.is_empty())
                .collect();
            self.crashes.push(TelemetryCrash {
                at_ms: c.at_ms,
                day,
                kind: c.kind,
                name,
                where_,
                frames,
                reported: false,
            });
            changed = true;
        }
        for e in input.exits {
            if !allowlisted(&e.reason, EXIT_REASON_ALLOWLIST)
                || !allowlisted(&e.importance, EXIT_IMPORTANCE_ALLOWLIST)
            {
                continue;
            }
            let day = day_string(e.at_ms, offset_secs);
            if self.exits.iter().filter(|x| x.day == day).count() >= MAX_TELEMETRY_LIST_PER_DAY {
                continue;
            }
            self.exits.push(TelemetryExit {
                at_ms: e.at_ms,
                day,
                reason: e.reason,
                importance: e.importance,
                reported: false,
            });
            changed = true;
        }
        for m in input.marks {
            if !allowlisted(&m.tag, MARK_TAG_ALLOWLIST) {
                continue;
            }
            let day = day_string(m.at_ms, offset_secs);
            if self.marks.iter().filter(|x| x.day == day).count() >= MAX_TELEMETRY_LIST_PER_DAY {
                continue;
            }
            self.marks.push(TelemetryMark {
                at_ms: m.at_ms,
                day,
                tag: m.tag,
                reported: false,
            });
            changed = true;
        }
        if changed {
            self.dirty = true;
        }
        changed
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct EngineSnapshot {
    pub forwarded: u64,
    pub duplicates: u64,
    pub rejected: u64,
    pub connect_retries: u64,
    pub undecryptable: u64,
    pub resets_sent: u64,
    pub resets_received: u64,
    pub session_full: u64,
    pub slow_saves: u64,
    pub contacts_count: usize,
    pub groups_count: usize,
}

/// testing telemetry (D-118, E-131): the message and relay counters that survive a restart and
/// wait for an accepted report. Only aggregate counts; no ids, times or text.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct TelemetrySnapshot {
    #[serde(default)]
    dm_sent: u64,
    #[serde(default)]
    dm_delivered: u64,
    #[serde(default)]
    dm_expired: u64,
    #[serde(default)]
    dm_by_path: [u64; 5],
    #[serde(default)]
    dm_latency: [u64; 5],
    #[serde(default)]
    dm_hops: [u64; 2],
    #[serde(default)]
    dm_fail: BTreeMap<String, u32>,
    #[serde(default)]
    grp_sent: u64,
    #[serde(default)]
    grp_delivered: u64,
    #[serde(default)]
    grp_expired: u64,
    #[serde(default)]
    grp_by_path: [u64; 5],
    #[serde(default)]
    grp_latency: [u64; 5],
    #[serde(default)]
    grp_fail: BTreeMap<String, u32>,
    #[serde(default)]
    relay_connects: u64,
    #[serde(default)]
    relay_disconnects: u64,
    #[serde(default)]
    relay_429: u64,
    #[serde(default)]
    relay_pub_fail: u64,
    #[serde(default)]
    relay_qualify: BTreeMap<String, u32>,
}

impl TelemetrySnapshot {
    fn is_zero(&self) -> bool {
        self.dm_sent == 0
            && self.dm_delivered == 0
            && self.dm_expired == 0
            && self.dm_by_path.iter().all(|&v| v == 0)
            && self.dm_latency.iter().all(|&v| v == 0)
            && self.dm_hops.iter().all(|&v| v == 0)
            && self.dm_fail.is_empty()
            && self.grp_sent == 0
            && self.grp_delivered == 0
            && self.grp_expired == 0
            && self.grp_by_path.iter().all(|&v| v == 0)
            && self.grp_latency.iter().all(|&v| v == 0)
            && self.grp_fail.is_empty()
            && self.relay_connects == 0
            && self.relay_disconnects == 0
            && self.relay_429 == 0
            && self.relay_pub_fail == 0
            && self.relay_qualify.is_empty()
    }

    fn add_from(&mut self, other: &Self) {
        self.dm_sent = self.dm_sent.saturating_add(other.dm_sent);
        self.dm_delivered = self.dm_delivered.saturating_add(other.dm_delivered);
        self.dm_expired = self.dm_expired.saturating_add(other.dm_expired);
        for (a, b) in self.dm_by_path.iter_mut().zip(other.dm_by_path) {
            *a = a.saturating_add(b);
        }
        for (a, b) in self.dm_latency.iter_mut().zip(other.dm_latency) {
            *a = a.saturating_add(b);
        }
        for (a, b) in self.dm_hops.iter_mut().zip(other.dm_hops) {
            *a = a.saturating_add(b);
        }
        add_count_map(&mut self.dm_fail, &other.dm_fail);
        self.grp_sent = self.grp_sent.saturating_add(other.grp_sent);
        self.grp_delivered = self.grp_delivered.saturating_add(other.grp_delivered);
        self.grp_expired = self.grp_expired.saturating_add(other.grp_expired);
        for (a, b) in self.grp_by_path.iter_mut().zip(other.grp_by_path) {
            *a = a.saturating_add(b);
        }
        for (a, b) in self.grp_latency.iter_mut().zip(other.grp_latency) {
            *a = a.saturating_add(b);
        }
        add_count_map(&mut self.grp_fail, &other.grp_fail);
        self.relay_connects = self.relay_connects.saturating_add(other.relay_connects);
        self.relay_disconnects = self
            .relay_disconnects
            .saturating_add(other.relay_disconnects);
        self.relay_429 = self.relay_429.saturating_add(other.relay_429);
        self.relay_pub_fail = self.relay_pub_fail.saturating_add(other.relay_pub_fail);
        add_count_map(&mut self.relay_qualify, &other.relay_qualify);
    }
}

fn add_count_map(dst: &mut BTreeMap<String, u32>, src: &BTreeMap<String, u32>) {
    for (key, &count) in src {
        if count == 0 {
            continue;
        }
        if let Some(existing) = dst.get_mut(key) {
            *existing = existing.saturating_add(count);
        } else if dst.len() < MAX_TELEMETRY_MAP_KEYS {
            dst.insert(key.clone(), count);
        }
    }
}

/// Lock-free counters updated from hot paths (node, outbox, group outbox, LAN, internet).
pub(crate) struct TelemetryCounters {
    pub ble_silent_closed: std::sync::atomic::AtomicU64,
    pub lan_unreachable: std::sync::atomic::AtomicU64,
    pub peak_outbox: std::sync::atomic::AtomicU64,
    // Bucket 5a: DM aggregates (excludes CHECK_CHANNEL and hello/reset)
    pub dm_sent: std::sync::atomic::AtomicU64,
    pub dm_delivered: std::sync::atomic::AtomicU64,
    pub dm_expired: std::sync::atomic::AtomicU64,
    pub dm_by_path: [std::sync::atomic::AtomicU64; 5],
    pub dm_latency: [std::sync::atomic::AtomicU64; 5],
    pub dm_hops: [std::sync::atomic::AtomicU64; 2],
    pub dm_fail: Mutex<BTreeMap<String, u32>>,
    // Bucket 5a: Group message aggregates
    pub grp_sent: std::sync::atomic::AtomicU64,
    pub grp_delivered: std::sync::atomic::AtomicU64,
    pub grp_expired: std::sync::atomic::AtomicU64,
    pub grp_by_path: [std::sync::atomic::AtomicU64; 5],
    pub grp_latency: [std::sync::atomic::AtomicU64; 5],
    pub grp_fail: Mutex<BTreeMap<String, u32>>,
    // Internet relay aggregates (E-131)
    pub relay_connects: std::sync::atomic::AtomicU64,
    pub relay_disconnects: std::sync::atomic::AtomicU64,
    pub relay_429: std::sync::atomic::AtomicU64,
    pub relay_pub_fail: std::sync::atomic::AtomicU64,
    pub relay_qualify: Mutex<BTreeMap<String, u32>>,
    // Last reported engine baseline (memory-only)
    last_engine: Mutex<EngineSnapshot>,
}

impl Default for TelemetryCounters {
    fn default() -> Self {
        Self {
            ble_silent_closed: std::sync::atomic::AtomicU64::new(0),
            lan_unreachable: std::sync::atomic::AtomicU64::new(0),
            peak_outbox: std::sync::atomic::AtomicU64::new(0),
            dm_sent: std::sync::atomic::AtomicU64::new(0),
            dm_delivered: std::sync::atomic::AtomicU64::new(0),
            dm_expired: std::sync::atomic::AtomicU64::new(0),
            dm_by_path: Default::default(),
            dm_latency: Default::default(),
            dm_hops: Default::default(),
            dm_fail: Mutex::new(BTreeMap::new()),
            grp_sent: std::sync::atomic::AtomicU64::new(0),
            grp_delivered: std::sync::atomic::AtomicU64::new(0),
            grp_expired: std::sync::atomic::AtomicU64::new(0),
            grp_by_path: Default::default(),
            grp_latency: Default::default(),
            grp_fail: Mutex::new(BTreeMap::new()),
            relay_connects: std::sync::atomic::AtomicU64::new(0),
            relay_disconnects: std::sync::atomic::AtomicU64::new(0),
            relay_429: std::sync::atomic::AtomicU64::new(0),
            relay_pub_fail: std::sync::atomic::AtomicU64::new(0),
            relay_qualify: Mutex::new(BTreeMap::new()),
            last_engine: Mutex::new(EngineSnapshot::default()),
        }
    }
}

impl TelemetryCounters {
    pub(crate) fn record_outbox_len(&self, len: usize) {
        self.peak_outbox
            .fetch_max(len as u64, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_ble_silent_closed(&self) {
        self.ble_silent_closed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_lan_unreachable(&self, count: usize) {
        if count > 0 {
            self.lan_unreachable
                .fetch_add(count as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(crate) fn record_relay_connect(&self) {
        self.relay_connects
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_relay_disconnect(&self) {
        self.relay_disconnects
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_relay_429(&self) {
        self.relay_429
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_relay_pub_fail(&self) {
        self.relay_pub_fail
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_relay_qualify(&self, code: &str) {
        if let Ok(mut map) = self.relay_qualify.lock() {
            merge_fail_map(&mut map, code);
        }
    }

    pub(crate) fn record_dm_sent(&self) {
        self.dm_sent
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_dm_delivered(
        &self,
        left: Option<crate::outbox::Left>,
        latency_ms: Option<u64>,
    ) {
        use std::sync::atomic::Ordering::Relaxed;
        self.dm_delivered.fetch_add(1, Relaxed);
        self.dm_by_path[path_index(left.as_ref())].fetch_add(1, Relaxed);
        if let Some(ms) = latency_ms {
            self.dm_latency[latency_index(ms)].fetch_add(1, Relaxed);
        }
        self.dm_hops[hops_index(left.as_ref())].fetch_add(1, Relaxed);
    }

    pub(crate) fn record_dm_expired(&self, reason: Option<&str>) {
        self.dm_expired
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(reason) = reason
            && let Ok(mut map) = self.dm_fail.lock()
        {
            merge_fail_map(&mut map, reason);
        }
    }

    pub(crate) fn record_grp_sent(&self, count: usize) {
        if count > 0 {
            self.grp_sent
                .fetch_add(count as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(crate) fn record_grp_delivered(
        &self,
        left: Option<crate::outbox::Left>,
        latency_ms: Option<u64>,
    ) {
        use std::sync::atomic::Ordering::Relaxed;
        self.grp_delivered.fetch_add(1, Relaxed);
        self.grp_by_path[path_index(left.as_ref())].fetch_add(1, Relaxed);
        if let Some(ms) = latency_ms {
            self.grp_latency[latency_index(ms)].fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn record_grp_expired(&self, reason: Option<&str>) {
        self.grp_expired
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(reason) = reason
            && let Ok(mut map) = self.grp_fail.lock()
        {
            merge_fail_map(&mut map, reason);
        }
    }

    /// Move the live counters into one snapshot; concurrent new counts stay live.
    fn take_live(&self) -> TelemetrySnapshot {
        use std::sync::atomic::Ordering::Relaxed;
        let take = |a: &[std::sync::atomic::AtomicU64; 5]| {
            [
                a[0].swap(0, Relaxed),
                a[1].swap(0, Relaxed),
                a[2].swap(0, Relaxed),
                a[3].swap(0, Relaxed),
                a[4].swap(0, Relaxed),
            ]
        };
        TelemetrySnapshot {
            dm_sent: self.dm_sent.swap(0, Relaxed),
            dm_delivered: self.dm_delivered.swap(0, Relaxed),
            dm_expired: self.dm_expired.swap(0, Relaxed),
            dm_by_path: take(&self.dm_by_path),
            dm_latency: take(&self.dm_latency),
            dm_hops: [
                self.dm_hops[0].swap(0, Relaxed),
                self.dm_hops[1].swap(0, Relaxed),
            ],
            dm_fail: std::mem::take(&mut *self.dm_fail.lock().unwrap()),
            grp_sent: self.grp_sent.swap(0, Relaxed),
            grp_delivered: self.grp_delivered.swap(0, Relaxed),
            grp_expired: self.grp_expired.swap(0, Relaxed),
            grp_by_path: take(&self.grp_by_path),
            grp_latency: take(&self.grp_latency),
            grp_fail: std::mem::take(&mut *self.grp_fail.lock().unwrap()),
            relay_connects: self.relay_connects.swap(0, Relaxed),
            relay_disconnects: self.relay_disconnects.swap(0, Relaxed),
            relay_429: self.relay_429.swap(0, Relaxed),
            relay_pub_fail: self.relay_pub_fail.swap(0, Relaxed),
            relay_qualify: std::mem::take(&mut *self.relay_qualify.lock().unwrap()),
        }
    }

    fn has_unreported(&self, _engine_now: &EngineSnapshot) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.ble_silent_closed.load(Relaxed) > 0
            || self.lan_unreachable.load(Relaxed) > 0
            || self.peak_outbox.load(Relaxed) > 0
            || self.dm_sent.load(Relaxed) > 0
            || self.dm_delivered.load(Relaxed) > 0
            || self.dm_expired.load(Relaxed) > 0
            || !self.dm_fail.lock().unwrap().is_empty()
            || self.grp_sent.load(Relaxed) > 0
            || self.grp_delivered.load(Relaxed) > 0
            || self.grp_expired.load(Relaxed) > 0
            || !self.grp_fail.lock().unwrap().is_empty()
            || self.relay_connects.load(Relaxed) > 0
            || self.relay_disconnects.load(Relaxed) > 0
            || self.relay_429.load(Relaxed) > 0
            || self.relay_pub_fail.load(Relaxed) > 0
            || !self.relay_qualify.lock().unwrap().is_empty()
    }

    fn reset_all(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        self.ble_silent_closed.store(0, Relaxed);
        self.lan_unreachable.store(0, Relaxed);
        self.peak_outbox.store(0, Relaxed);
        self.dm_sent.store(0, Relaxed);
        self.dm_delivered.store(0, Relaxed);
        self.dm_expired.store(0, Relaxed);
        for a in &self.dm_by_path {
            a.store(0, Relaxed);
        }
        for a in &self.dm_latency {
            a.store(0, Relaxed);
        }
        for a in &self.dm_hops {
            a.store(0, Relaxed);
        }
        self.dm_fail.lock().unwrap().clear();
        self.grp_sent.store(0, Relaxed);
        self.grp_delivered.store(0, Relaxed);
        self.grp_expired.store(0, Relaxed);
        for a in &self.grp_by_path {
            a.store(0, Relaxed);
        }
        for a in &self.grp_latency {
            a.store(0, Relaxed);
        }
        self.grp_fail.lock().unwrap().clear();
        self.relay_connects.store(0, Relaxed);
        self.relay_disconnects.store(0, Relaxed);
        self.relay_429.store(0, Relaxed);
        self.relay_pub_fail.store(0, Relaxed);
        self.relay_qualify.lock().unwrap().clear();
        *self.last_engine.lock().unwrap() = EngineSnapshot::default();
    }
}

/// A cheap handle for the relay code to count internet relay results in the node's telemetry.
#[derive(Clone)]
pub struct TelemetryHandle {
    counters: Arc<TelemetryCounters>,
}

impl TelemetryHandle {
    pub(crate) fn new(counters: Arc<TelemetryCounters>) -> Self {
        Self { counters }
    }
    pub fn record_relay_connect(&self) {
        self.counters.record_relay_connect();
    }
    pub fn record_relay_disconnect(&self) {
        self.counters.record_relay_disconnect();
    }
    pub fn record_relay_429(&self) {
        self.counters.record_relay_429();
    }
    pub fn record_relay_pub_fail(&self) {
        self.counters.record_relay_pub_fail();
    }
    /// Fixed outcome codes only; never a relay address, key, event id or relay reason text.
    pub fn record_relay_qualification(
        &self,
        result: Option<&crate::internet::qualify::Qualification>,
    ) {
        use crate::internet::qualify::Qualification;
        let code = match result {
            Some(Qualification::Open) => "open",
            Some(Qualification::AuthOneKey) => "auth_one_key",
            Some(Qualification::NotStored) => "not_stored",
            Some(Qualification::Refused(_)) => "refused",
            Some(Qualification::Unreadable(_)) => "unreadable",
            None => "error",
        };
        self.counters.record_relay_qualify(code);
    }
}

struct TelemetryCommit {
    crash_indices: Vec<usize>,
    exit_indices: Vec<usize>,
    mark_indices: Vec<usize>,
    had_health: bool,
    had_radios: bool,
    had_engine: bool,
}

fn path_map(arr: &[u64; 5]) -> Value {
    json!({
        "bluetooth": arr[0],
        "lan": arr[1],
        "direct_wifi": arr[2],
        "internet": arr[3],
        "other": arr[4],
    })
}

fn latency_map(arr: &[u64; 5]) -> Value {
    json!({
        "lt5s": arr[0],
        "5_30s": arr[1],
        "30s_5m": arr[2],
        "5_60m": arr[3],
        "gt1h": arr[4],
    })
}

fn build_telemetry_report(
    store: &TelemetryStore,
    counters: &TelemetryCounters,
    engine_now: &EngineSnapshot,
    offset: i32,
    _today: &str,
    counts: &TelemetrySnapshot,
) -> (Option<Value>, TelemetryCommit) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut obj = serde_json::Map::new();
    if let Some(ref device) = store.device
        && let Ok(v) = serde_json::to_value(device)
    {
        obj.insert("device".into(), v);
    }
    let had_health = store.health.is_some();
    if let Some(ref health) = store.health
        && let Ok(v) = serde_json::to_value(health)
    {
        obj.insert("health".into(), v);
    }
    let ble_silent_closed = counters.ble_silent_closed.load(Relaxed);
    let lan_unreachable = counters.lan_unreachable.load(Relaxed);
    let mut radios = store.radios.clone();
    radios.relay_connects = radios.relay_connects.saturating_add(counts.relay_connects);
    radios.relay_disconnects = radios
        .relay_disconnects
        .saturating_add(counts.relay_disconnects);
    radios.relay_429 = radios.relay_429.saturating_add(counts.relay_429);
    radios.relay_pub_fail = radios.relay_pub_fail.saturating_add(counts.relay_pub_fail);
    for (key, &count) in &counts.relay_qualify {
        let entry = radios.relay_qualify.entry(key.clone()).or_insert(0);
        *entry = entry.saturating_add(u64::from(count));
    }
    let had_radios = !radios.is_empty() || ble_silent_closed > 0 || lan_unreachable > 0;
    if had_radios {
        let mut rad = serde_json::to_value(&radios)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        if ble_silent_closed > 0 {
            rad.insert("ble_silent_closed".into(), json!(ble_silent_closed));
        }
        if lan_unreachable > 0 {
            rad.insert("lan_unreachable".into(), json!(lan_unreachable));
        }
        obj.insert("radios".into(), Value::Object(rad));
    }
    let last = *counters.last_engine.lock().unwrap();
    let forwarded = engine_now.forwarded.saturating_sub(last.forwarded);
    let duplicates = engine_now.duplicates.saturating_sub(last.duplicates);
    let rejected = engine_now.rejected.saturating_sub(last.rejected);
    let connect_retries = engine_now
        .connect_retries
        .saturating_sub(last.connect_retries);
    let undecryptable = engine_now.undecryptable.saturating_sub(last.undecryptable);
    let resets_sent = engine_now.resets_sent.saturating_sub(last.resets_sent);
    let resets_received = engine_now
        .resets_received
        .saturating_sub(last.resets_received);
    let session_full = engine_now.session_full.saturating_sub(last.session_full);
    let slow_saves = engine_now.slow_saves.saturating_sub(last.slow_saves);
    let dm_sent = counts.dm_sent;
    let dm_delivered = counts.dm_delivered;
    let dm_expired = counts.dm_expired;
    let grp_sent = counts.grp_sent;
    let grp_delivered = counts.grp_delivered;
    let grp_expired = counts.grp_expired;
    let had_messages = dm_sent > 0
        || dm_delivered > 0
        || dm_expired > 0
        || !counts.dm_fail.is_empty()
        || counts.dm_by_path.iter().any(|&v| v > 0)
        || counts.dm_latency.iter().any(|&v| v > 0)
        || counts.dm_hops.iter().any(|&v| v > 0)
        || grp_sent > 0
        || grp_delivered > 0
        || grp_expired > 0
        || !counts.grp_fail.is_empty()
        || counts.grp_by_path.iter().any(|&v| v > 0)
        || counts.grp_latency.iter().any(|&v| v > 0);
    let peak_outbox = counters.peak_outbox.load(Relaxed);
    let had_engine = !store.is_empty() || had_messages || had_radios || peak_outbox > 0;
    if had_engine {
        obj.insert(
            "engine".into(),
            json!({
                "forwarded": forwarded,
                "duplicates": duplicates,
                "rejected": rejected,
                "connect_retries": connect_retries,
                "undecryptable": undecryptable,
                "resets_sent": resets_sent,
                "resets_received": resets_received,
                "session_full": session_full,
                "slow_saves": slow_saves,
                "contacts_bucket": contacts_bucket(engine_now.contacts_count),
                "groups_bucket": groups_bucket(engine_now.groups_count),
                "peak_outbox": peak_outbox,
            }),
        );
    }
    if had_messages {
        obj.insert(
            "messages".into(),
            json!({
                "dm_sent": dm_sent,
                "dm_delivered": dm_delivered,
                "dm_expired": dm_expired,
                "dm_fail": counts.dm_fail,
                "dm_by_path": path_map(&counts.dm_by_path),
                "dm_latency": latency_map(&counts.dm_latency),
                "dm_hops": {
                    "one": counts.dm_hops[0],
                    "multi": counts.dm_hops[1],
                },
                "grp_sent": grp_sent,
                "grp_delivered": grp_delivered,
                "grp_expired": grp_expired,
                "grp_fail": counts.grp_fail,
                "grp_by_path": path_map(&counts.grp_by_path),
                "grp_latency": latency_map(&counts.grp_latency),
            }),
        );
    }
    let mut crash_indices = Vec::new();
    let mut crashes_json: Vec<Value> = Vec::new();
    for (i, c) in store.crashes.iter().enumerate() {
        if c.reported {
            continue;
        }
        crash_indices.push(i);
        let mut entry = json!({
            "day": c.day,
            "at": secs_on(&c.day, c.at_ms, offset),
            "kind": c.kind,
        });
        if let Some(ref n) = c.name {
            entry["name"] = json!(n);
        }
        if let Some(ref w) = c.where_ {
            entry["where"] = json!(w);
        }
        if !c.frames.is_empty() {
            entry["frames"] = json!(c.frames);
        }
        crashes_json.push(entry);
    }
    let mut exit_indices = Vec::new();
    let mut exits_json: Vec<Value> = Vec::new();
    for (i, e) in store.exits.iter().enumerate() {
        if e.reported {
            continue;
        }
        exit_indices.push(i);
        exits_json.push(json!({
            "day": e.day,
            "at": secs_on(&e.day, e.at_ms, offset),
            "reason": e.reason,
            "importance": e.importance,
        }));
    }
    let mut mark_indices = Vec::new();
    let mut marks_json: Vec<Value> = Vec::new();
    for (i, m) in store.marks.iter().enumerate() {
        if m.reported {
            continue;
        }
        mark_indices.push(i);
        marks_json.push(json!({
            "day": m.day,
            "at": secs_on(&m.day, m.at_ms, offset),
            "tag": m.tag,
        }));
    }
    if !crashes_json.is_empty() {
        obj.insert("crashes".into(), Value::Array(crashes_json));
    }
    if !exits_json.is_empty() {
        obj.insert("exits".into(), Value::Array(exits_json));
    }
    if !marks_json.is_empty() {
        obj.insert("marks".into(), Value::Array(marks_json));
    }
    let commit = TelemetryCommit {
        crash_indices,
        exit_indices,
        mark_indices,
        had_health,
        had_radios,
        had_engine,
    };
    if obj.is_empty() {
        return (None, commit);
    }
    // Enforce MAX_TELEMETRY_REPORT_BYTES (16 KiB): trim oldest marks -> exits -> crashes frames -> crashes entries.
    let fits = |map: &serde_json::Map<String, Value>| {
        serde_json::to_vec(map).is_ok_and(|b| b.len() <= MAX_TELEMETRY_REPORT_BYTES)
    };
    while !fits(&obj) {
        if let Some(Value::Array(marks)) = obj.get_mut("marks")
            && !marks.is_empty()
        {
            marks.remove(0);
            if marks.is_empty() {
                obj.remove("marks");
            }
            continue;
        }
        if let Some(Value::Array(exits)) = obj.get_mut("exits")
            && !exits.is_empty()
        {
            exits.remove(0);
            if exits.is_empty() {
                obj.remove("exits");
            }
            continue;
        }
        let mut trimmed_frame = false;
        if let Some(Value::Array(crashes)) = obj.get_mut("crashes") {
            for crash in crashes.iter_mut() {
                if let Some(Value::Array(frames)) = crash.get_mut("frames")
                    && !frames.is_empty()
                {
                    frames.pop();
                    if frames.is_empty() {
                        crash.as_object_mut().map(|m| m.remove("frames"));
                    }
                    trimmed_frame = true;
                    break;
                }
            }
            if trimmed_frame {
                continue;
            }
            if !crashes.is_empty() {
                crashes.remove(0);
                if crashes.is_empty() {
                    obj.remove("crashes");
                }
                continue;
            }
        }
        break;
    }
    (Some(Value::Object(obj)), commit)
}

fn commit_telemetry_report(
    store: &mut TelemetryStore,
    counters: &TelemetryCounters,
    engine_now: &EngineSnapshot,
    commit: TelemetryCommit,
) {
    use std::sync::atomic::Ordering::Relaxed;
    store.dirty = false;
    for i in commit.crash_indices {
        if let Some(c) = store.crashes.get_mut(i) {
            c.reported = true;
        }
    }
    for i in commit.exit_indices {
        if let Some(e) = store.exits.get_mut(i) {
            e.reported = true;
        }
    }
    for i in commit.mark_indices {
        if let Some(m) = store.marks.get_mut(i) {
            m.reported = true;
        }
    }
    if commit.had_health
        && let Some(ref mut h) = store.health
    {
        h.doze_entries_delta = 0;
        h.uptime_min_delta = 0;
        h.boot_restores_delta = 0;
        h.boot_refusals_delta = 0;
        h.cpu_ms_delta = 0;
        h.tx_kb_delta = 0;
        h.rx_kb_delta = 0;
        if let Some(ref mut ms) = h.milestones {
            ms.invite_link_app = Some(0);
        }
    }
    if commit.had_radios {
        store.radios = TelemetryRadios::default();
        counters.ble_silent_closed.store(0, Relaxed);
        counters.lan_unreachable.store(0, Relaxed);
    }
    if commit.had_engine {
        *counters.last_engine.lock().unwrap() = *engine_now;
        counters.peak_outbox.store(0, Relaxed);
    }
}

impl State {
    fn engine_snapshot(&self) -> EngineSnapshot {
        use std::sync::atomic::Ordering::Relaxed;
        EngineSnapshot {
            forwarded: self.counters.forwarded.load(Relaxed),
            duplicates: self.counters.duplicates.load(Relaxed),
            rejected: self.counters.rejected.load(Relaxed),
            connect_retries: self.counters.connect_retries.load(Relaxed),
            undecryptable: self.counters.undecryptable.load(Relaxed),
            resets_sent: self.counters.resets_sent.load(Relaxed),
            resets_received: self.counters.resets_received.load(Relaxed),
            session_full: self.counters.session_full.load(Relaxed),
            slow_saves: storage::slow_saves(),
            contacts_count: self.check_contacts().len(),
            groups_count: self.groups.held_groups().len(),
        }
    }

    pub(crate) async fn check_ingest_telemetry(&self, input: TelemetryInput) -> Result<Value> {
        let _guard = self.check.pass_lock.lock().await;
        let urgent = input.urgent;
        let now = self.check.now();
        let engine_now = self.engine_snapshot();
        let direct_rows = if urgent {
            let offset = self
                .check
                .inner
                .lock()
                .unwrap()
                .stored
                .device
                .utc_offset_secs;
            self.direct.report_snapshot(offset)
        } else {
            Vec::new()
        };
        let mut inner = self.check.inner.lock().unwrap();
        if inner.damaged || !inner.stored.on {
            return Ok(json!({"accepted": false, "urgent_ready": false}));
        }
        let offset = inner.stored.device.utc_offset_secs;
        let changed = inner.stored.telemetry.ingest(input, offset);
        if changed {
            self.check.save_locked(&self.identity, &mut inner);
        }
        let mut urgent_ready = false;
        let mut direct_built = false;
        if urgent && !inner.damaged && inner.stored.on {
            let today = day_string(now, offset);
            if inner.stored.report_count_for(&today) < 8
                && inner.stored.reports.len() < MAX_REPORTS_WAITING
                && Self::check_build_report(
                    &self.check,
                    &mut inner.stored,
                    now,
                    &today,
                    true,
                    &self.direct,
                    direct_rows,
                    engine_now,
                )
            {
                self.check.save_locked(&self.identity, &mut inner);
                if !inner.damaged {
                    urgent_ready = true;
                    direct_built = true;
                }
            }
        }
        drop(inner);
        if direct_built {
            self.direct.save_after_report(&self.identity);
        }
        Ok(json!({"accepted": true, "urgent_ready": urgent_ready}))
    }

    /// testing telemetry (D-118, E-131): handle for the node's internet code to count relays.
    pub(crate) fn telemetry_handle(&self) -> TelemetryHandle {
        TelemetryHandle::new(Arc::clone(&self.check.telemetry))
    }

    /// testing telemetry (D-118, E-131): move the live counters into the saved snapshot and
    /// save them when the node shuts down.
    pub(crate) fn flush_telemetry_pending(&self) {
        let mut inner = self.check.inner.lock().unwrap();
        if inner.damaged || !inner.stored.on {
            return;
        }
        self.check.drain_live_into(&mut inner.stored);
        if self
            .check
            .telemetry_unsaved
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            self.check.save_locked(&self.identity, &mut inner);
        }
    }

    /// Record a native panic op name without blocking or panicking (called from catch_unwind).
    pub(crate) fn check_record_native_panic(&self, op: &str) {
        let Ok(mut inner) = self.check.inner.try_lock() else {
            return;
        };
        if inner.damaged || !inner.stored.on {
            return;
        }
        let now = crate::outbox::now_ms().unwrap_or(0);
        let offset = inner.stored.device.utc_offset_secs;
        let input = TelemetryInput {
            crashes: vec![TelemetryCrashInput {
                at_ms: now,
                kind: "native_panic".into(),
                name: Some("native_panic".into()),
                where_: Some(op.to_owned()),
                frames: Vec::new(),
            }],
            ..Default::default()
        };
        if inner.stored.telemetry.ingest(input, offset) {
            self.check.save_locked(&self.identity, &mut inner);
        }
    }
}

#[cfg(test)]
#[path = "check_tests.rs"]
mod tests;
