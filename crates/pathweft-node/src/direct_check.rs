//! Direct-check trial (iroh trial (D-97), design D-98): step 1, the rules without iroh.
//!
//! This module is the whole trial on the node side: its own sealed store (`.check/direct`,
//! never fields in the delivery-check store), the `direct_on` / `direct_off` / `direct_ask` /
//! `direct_ready` kinds on the reserved check channel, the schedule, the limits, the run
//! state machine and the report rows. Delete this file, the hooks marked `iroh trial (D-97)`
//! in `check.rs` and `node.rs`, and the trial is gone. Step 1 ships no runner: with none
//! installed the switch is unavailable and hidden, and no run ever happens.
//!
//! Host API (step 3 connects it; all on `State`, with thin `Node` wrappers below):
//! - `direct_set_runner(Option<Arc<dyn DirectRunner>>)` — install the runner at start.
//!   `None` (the default) means unavailable and hidden.
//! - `direct_set_network_facts(impl Into<Option<DirectNetworkFacts>>)` — the host's
//!   current network facts, or `None` to take them away. Not set means no runs.
//!   Call it again whenever the network changes; a change that breaks the rules
//!   (or clearing the facts) ends any run as `network_changed` at the next pass.
//! - `direct_status()` — JSON for the settings row: fixed words and local contact ids
//!   only (never sent anywhere, as with the delivery-check status).
//! - `direct_set(on)` — turn the trial on or off. On requires the delivery check on, a
//!   runner, and no three-error stop. Off cancels any run (a `stopped` row), then sends
//!   `direct_off` to paired contacts. Turning the delivery check off forces this off.
//! - `direct_test_now()` — queue one run with each taking-part contact, in turn.
//!
//! Nothing here logs, emits or returns a key, a contact address or a raw operator name:
//! errors are fixed words, events are never emitted, and report rows carry only enums,
//! numbers, bools, the run number and tester numbers.
//!
//! Safer readings where the design is unclear or wrong (design section references):
//! - `direct_off` is never answered (the `answer` field exists for symmetry). Answering an
//!   `off` from a phone that is still on would falsely claim that phone is off, and two
//!   phones turning off together would loop.
//! - An answerer whose relay never comes online sends no `direct_ready` (the ready
//!   reasons are only `busy`/`network`/`limit`); it writes a local `relay_down` row and
//!   the asker times out as `no_answer`. Both are excluded from the rate.
//! - Per-phase hard backstops (each phase has its own start): asker waits 5 min for
//!   ready; the answerer gets 45 s before ready (15 s online wait plus grace, then
//!   `error`). After ready the runner owns its 180 s wait for the dial (ending as
//!   `nobody_connected`, its own result word, never counted in the three-error
//!   stop — the owner's script joins by run number, uses the asker's row for the
//!   rate, and counts an asker's `no_connection` only when the answerer's row
//!   says `nobody_connected`); the module's only cap after ready is 250 s in all
//!   from accepting the ask, so a late connection still completes. The dial gets
//!   80 s from the dial itself (20 s dial + 30 s measure + verdicts and close,
//!   with margin). A backstop firing is `error` unless the phone slept meanwhile,
//!   when it is `slept`.
//! - The per-run secret never travels: messages carry only
//!   `DirectRunner::public_key(secret)`; the secret itself is zeroized on drop
//!   and appears in no message, row, status or error.
//! - `slept` is measured from the dial (asker) or from ready going out (answerer),
//!   and overrides every result but a user-visible stop or decline — including
//!   `nobody_connected` and `error` returned after sleeping (N3).
//! - Verdicts: `direct` only when both sides say direct. Verdicts exchanged but not
//!   both direct is `relay`; our verdict alone (the exchange may have been lost) is
//!   `unconfirmed`, shown apart and counted as a failure in the rate. Rows report
//!   `verdicts: both|own` for measured runs. Every result but `direct` is held
//!   3 s before settling so a late-reported network change can still claim it
//!   (H3/N2). A held result is lost if Pathweft stops within those few seconds
//!   (no row is written); only failures can be lost this way (R6).
//! - Counters: a valid ask (accepted or declined `busy`/`network`) starts the pair's
//!   1-minute and 50-a-day counts on both sides; a phone's 150-a-day counts runs that
//!   actually started on this phone (D-121). The answerer's gap is 30 s (tolerance
//!   for a slow first ask). Over-limit asks get one `limit` reply per minute, then
//!   silence with no counter or write (flood protection). Both tapping "Test now"
//!   at once: the lower tester number's ask wins, the other yields.
//! - `direct_ask` also carries `by` (`button`/`schedule`) so the answerer's row can say
//!   how the run started; older builds ignore the extra field.
//! - A missed schedule window stays missed: asks only start inside their window,
//!   at or after the pair's planned second (the delivery check sends late probes;
//!   a late direct ask would pair badly with the answerer's own window). A window
//!   that comes due during a run is kept and fires after the run, still inside
//!   its window; a window attempted with a full outbox is spent, not retried.
//! - Network facts carry fields beyond the design's list — `validated` and
//!   `network` (bumped by the host on every network change; any difference ends
//!   a run) — because section 6 makes both conditions of any run. Mobile data
//!   and metered networks count like any other (D-121).
//! - Turning the delivery check off stops this trial, clears its rows and pairs
//!   (so nothing reports under a new tester number), saves the off sends, and only
//!   then sends them, after waiting check rows are cancelled.
use super::State;
use crate::outbox::DeliveryState;
use crate::storage;
use anyhow::{Context, Result, ensure};
use pathweft_core::{Identity, NodeId, random_secret};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;
use zeroize::Zeroizing;

// --- constants --------------------------------------------------------------------------------

const STORE_LABEL: &[u8] = b"pathweft/direct-check/v1";
const STORE_VERSION: u8 = 2;
const MAX_STORE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ROWS: usize = 1024;
const MAX_PAIRS: usize = 512;
/// How long queued "Test now" contacts wait for a usable network.
const QUEUE_WAIT_MS: u64 = 5 * 60 * 1000;
/// Serialized `direct` section of one report at most (design section 10).
pub(crate) const MAX_DIRECT_REPORT_BYTES: usize = 16 * 1024;
const DAY_MS: u64 = 86_400_000;
/// `direct_on` / `direct_off` lifetime: 24 hours (design section 2).
const TTL_ON_OFF_MS: u64 = 24 * 60 * 60 * 1000;
/// `direct_ask` / `direct_ready` lifetime: 5 minutes (design section 2).
const TTL_ASK_READY_MS: u64 = 5 * 60 * 1000;
/// Ask send-time skew tolerance, and the asker's wait for `direct_ready`.
const SKEW_MS: u64 = 5 * 60 * 1000;
const ASK_WAIT_MS: u64 = 5 * 60 * 1000;
/// Before ready the module caps the runner at 45 s (15 s online wait plus
/// grace, then `error`). After ready the runner owns its 180 s wait; the
/// module's only cap is the 250 s total below (N5).
const PRE_READY_HARD_MS: u64 = 45 * 1000;
/// Non-`direct` results are held this long before settling (late network
/// reports, H3/N2).
const FAIL_HOLD_MS: u64 = 3_000;
/// Dial hard cap from the dial itself: 20 s dial + 30 s measure + verdicts and
/// close, with margin (step-2 spec M3: 80 s in all).
const DIAL_HARD_MS: u64 = 80 * 1000;
/// Answerer total cap from accepting the ask: 15 s online + 180 s waiting + the
/// run itself, still under the design's 5 minutes (M3). After ready this is
/// the module's only hard cap (N5); firing is `error` (or `slept`).
const ANSWER_TOTAL_MS: u64 = 250 * 1000;
/// Wall-vs-monotonic gap over this means the phone was suspended (`slept`).
const SLEPT_GAP_MS: u64 = 2_000;
const PAIR_GAP_MS: u64 = 60 * 1000;
/// Answerer's shorter gap (30 s, M5); the asker keeps the full minute. Thirty
/// leaves room for a first ask that reaches the answerer 20 s late: the second
/// ask, sent when the asker's minute is up, is then 40 s after the stamp.
const PAIR_GAP_ANSWER_MS: u64 = 30 * 1000;
const PAIR_DAY_LIMIT: u32 = 50;
const PHONE_DAY_LIMIT: u32 = 150;
/// How long "Test now" leaves a contact alone after their phone answered
/// `limit`. A build with the older limits takes no test for up to 150 s and
/// answers only one ask in 3 minutes.
const PEER_REFUSED_HOLD_MS: u64 = 3 * 60 * 1000;
/// Reports with test rows a day at most: 16 KiB holds about 45 rows, so this
/// covers the 150 tests a phone may do.
pub(crate) const DIRECT_REPORTS_PER_DAY: u32 = 4;
const MAX_SENDS_PER_PASS: usize = 4;
const MAX_WAITING_ON_OFF: usize = 3;
/// Daytime windows [09:00, 12:00) and [16:00, 21:00), local seconds of day.
const WINDOWS: [(u64, u64); 2] = [(32_400, 43_200), (57_600, 75_600)];
const TESTER_ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";

fn valid_tester(tester: &str) -> bool {
    tester.len() == 8 && tester.bytes().all(|b| TESTER_ALPHABET.contains(&b))
}

// --- fixed-word types (the only shapes a row or a fact may take) -------------------------------

/// Which network a run happened on. Fixed words only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectNetKind {
    Mobile,
    Wifi,
    #[default]
    Other,
}

/// The mobile operator category. Mapped in Kotlin (step 3, C1) from the raw
/// operator name there; only this fixed word crosses JNI, and the raw name is
/// never stored anywhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectOperator {
    Airtel,
    Jio,
    Vi,
    Bsnl,
    #[default]
    Other,
}

/// The host's current network facts, set from outside (step 3). Not set means no runs.
/// `operator` is only consulted on mobile data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectNetworkFacts {
    pub kind: DirectNetKind,
    pub metered: bool,
    pub roaming: bool,
    pub vpn: bool,
    pub captive: bool,
    pub validated: bool,
    /// The host's internet-chat switch: the agreeing messages must reach a
    /// phone elsewhere, so no run starts or continues while it is off (C2).
    pub internet_chat: bool,
    pub operator: Option<DirectOperator>,
    pub v4: bool,
    pub v6: bool,
    /// Changes on every network change (any difference ends a run). The host sets
    /// it from its own network callback counter; 0 before any change is fine.
    pub network: u64,
}

/// Why a network forbids a run, as fixed words for status only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NetworkBlock {
    InternetChat,
    NotValidated,
    Captive,
    Vpn,
    Roaming,
}

impl DirectNetworkFacts {
    fn block(&self) -> Option<NetworkBlock> {
        if !self.internet_chat {
            return Some(NetworkBlock::InternetChat);
        }
        if !self.validated {
            return Some(NetworkBlock::NotValidated);
        }
        if self.captive {
            return Some(NetworkBlock::Captive);
        }
        if self.vpn {
            return Some(NetworkBlock::Vpn);
        }
        if self.roaming {
            return Some(NetworkBlock::Roaming);
        }
        None
    }
}

/// One side's verdict in a measured run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectVerdict {
    Direct,
    Relay,
}

/// What a finished run concluded. Fixed words only (design section 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DirectResult {
    Direct,
    Relay,
    Unconfirmed,
    NobodyConnected,
    NoConnection,
    NoAnswer,
    Slept,
    NetworkChanged,
    RelayDown,
    Declined,
    Stopped,
    Error,
}

/// Whether both verdicts were exchanged in a measured run, or only our own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DirectVerdicts {
    Both,
    Own,
}

/// The kind of direct path a run used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectPath {
    V4,
    V6,
    Other,
}

/// Who started a run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DirectBy {
    #[default]
    Schedule,
    Button,
}

impl DirectBy {
    fn parse(text: Option<&str>) -> Self {
        match text {
            Some("button") => Self::Button,
            _ => Self::Schedule,
        }
    }
}

/// This phone's role in a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectRole {
    Ask,
    Answer,
}

/// Why an answerer declined an ask (`direct_ready` reason words).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum DeclineReason {
    Busy,
    Network,
    Limit,
}

impl DeclineReason {
    fn parse(text: Option<&str>) -> Option<Self> {
        match text {
            Some("busy") => Some(Self::Busy),
            Some("network") => Some(Self::Network),
            Some("limit") => Some(Self::Limit),
            _ => None,
        }
    }
}

/// What the runner measured, in fixed words and numbers only: no address, key or raw
/// operator name can be put in here by mistake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectMeasured {
    pub verdict: DirectVerdict,
    pub connect_ms: Option<u64>,
    pub direct_ms: Option<u64>,
    pub path: Option<DirectPath>,
    pub same_lan: bool,
    pub rtt_relay_ms: Option<u64>,
    pub rtt_direct_ms: Option<u64>,
    pub dropped_back: bool,
    /// The other side's verdict, if the two exchanged verdicts inside the session.
    pub peer_verdict: Option<DirectVerdict>,
}

/// The outcome of one runner call. `Error` covers a panic or hang inside the runner:
/// the module also turns a panicked task and a hard-timer firing into `error`. Error
/// texts from the runner layer never reach here, so no address or key can leak through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectRunnerOutcome {
    Measured(DirectMeasured),
    /// The dial never connected (asker side, after `direct_ready`).
    DialFailed,
    /// Nobody ever connected to this side (answerer side): not a runner fault.
    NobodyConnected,
    /// The other phone stopped the run (its switch off, or its runner stopped):
    /// recorded `stopped`, never an error (M4).
    PeerStopped,
    /// The relay could not be reached at all.
    RelayDown,
    Error,
}

/// One run's inputs, either side. The secret is zeroized on drop and has no
/// `Debug`; only `public_key(secret)` may ever leave this phone. The peer key
/// here is the other side's public key, received over the check channel.
#[derive(Clone)]
pub struct DirectRunRequest {
    pub run: String,
    pub peer_key: [u8; 32],
    pub own_secret: Zeroizing<[u8; 32]>,
    pub facts: DirectNetworkFacts,
}

/// The runner signals this once its relay reports online; the module then sends
/// `direct_ready` and wakes its pass. Dropping it without signalling means the
/// run got no `ready`.
pub struct DirectReadySignal {
    tx: oneshot::Sender<()>,
    wake: Arc<Notify>,
}

impl DirectReadySignal {
    /// Build a signal plus its receiver (step 2 tests construct this from
    /// outside the node; the module builds its own the same way).
    pub fn new(wake: Arc<Notify>) -> (Self, oneshot::Receiver<()>) {
        let (tx, rx) = oneshot::channel();
        (Self { tx, wake }, rx)
    }

    pub fn signal(self) {
        let _ = self.tx.send(());
        self.wake.notify_one();
    }
}

/// The iroh side of the trial (step 2). Object-safe and async without a new crate:
/// each call returns a boxed future owned by a short-lived task the module spawns, so
/// no lock of the node or a store is ever held while it runs. Dropping the future
/// cancels the run, and the endpoint must be closed before the future returns.
/// Who enforces the short timers: the runner enforces its own 15 s online
/// wait, 20 s dial limit and 180 s wait for the dial after ready (that wait
/// is the runner's own, R5); the module enforces hard backstops around the
/// whole call (45 s before ready, at most 250 s answering in all, 80 s for
/// the dial phase) and sets no cap of its own after ready.
/// The per-run secret never travels: the module sends only `public_key(secret)`
/// in `direct_ask`/`direct_ready`, and implementations must never put an address,
/// key, secret or error text into a return value.
pub trait DirectRunner: Send + Sync {
    /// Where the call for `run` is, for the screen only. `None` when the runner
    /// does not say (the screen then shows the step before it). Must be quick.
    fn progress(&self, _run: &str) -> Option<DirectProgress> {
        None
    }
    /// The public key for a per-run secret (step 2: `SecretKey::from_bytes(s)
    /// .public()`). Must be a pure, deterministic function of the secret.
    fn public_key(&self, secret: &[u8; 32]) -> [u8; 32];
    fn answer<'a>(
        &'a self,
        req: DirectRunRequest,
        ready: DirectReadySignal,
    ) -> Pin<Box<dyn Future<Output = DirectRunnerOutcome> + Send + 'a>>;
    fn dial<'a>(
        &'a self,
        req: DirectRunRequest,
    ) -> Pin<Box<dyn Future<Output = DirectRunnerOutcome> + Send + 'a>>;
    /// Ask any running call to wind down now. Must be quick, idempotent, safe to
    /// call when nothing runs, and must not affect a later call. The module aborts
    /// the future as well; either path ends the run as `stopped` while the switch
    /// is being turned off.
    fn stop(&self);
}

/// The stage of a running call, as a fixed word. No address or key is in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectStage {
    /// Finding each other through the relay.
    Connecting,
    /// Connected; the path goes through the relay, a direct one is tried.
    Trying,
    /// Connected and the selected path is direct right now.
    DirectNow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectProgress {
    pub stage: DirectStage,
    /// How long ago the step began (for `Trying` and `DirectNow`: the trying).
    pub for_ms: u64,
    /// Time to connect, once connected.
    pub connect_ms: Option<u64>,
}

// --- delivery-check snapshot (built in check.rs, iroh trial (D-97)) ----------------------------

/// One delivery-check pair as direct_check needs it. Holds tester numbers only.
pub(crate) struct CheckPairSnap {
    pub peer_tester: Option<String>,
    pub taking_part: bool,
}

/// Everything direct_check reads from the delivery-check store, in one brief lock.
pub(crate) struct CheckSnap {
    pub on: bool,
    pub damaged: bool,
    pub utc_offset_secs: i32,
    pub tester: String,
    pub pairs: BTreeMap<NodeId, CheckPairSnap>,
}

// --- the saved state --------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectPendingSend {
    message_id: Uuid,
    day: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectPair {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peer_tester: Option<String>,
    /// We have sent `direct_on` (or an answer to one) since we last turned on.
    #[serde(default)]
    we_on: bool,
    #[serde(default)]
    peer_on: bool,
    #[serde(default)]
    peer_off: bool,
    /// A `direct_on` still has to go out (the first one, or an answer to theirs).
    #[serde(default)]
    need_on: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    on_answer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_on: Option<DirectPendingSend>,
    /// Earliest local day an expired `direct_on` may be retried (1, 3, 7 days).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    on_retry_day: Option<String>,
    #[serde(default)]
    on_retry_count: u8,
    /// Last valid ask for this pair (sent by us or received), wall milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_ask_ms: Option<u64>,
    /// Valid asks for this pair on `asks_day`.
    #[serde(default)]
    asks_day: String,
    #[serde(default)]
    asks_today: u32,
    /// Schedule windows already used today, one ask per pair per window.
    #[serde(default)]
    sched_day: String,
    #[serde(default)]
    sched_mask: u8,
    /// Last paced limit reply to this pair (flood protection, M13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_limit_reply_ms: Option<u64>,
}

/// A `direct_off` still to send (saved list, like the delivery check's off sends).
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectOffSend {
    to: NodeId,
    tester: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl DirectPair {
    fn roll_day(&mut self, today: &str) {
        if self.asks_day != today {
            self.asks_day = today.to_owned();
            self.asks_today = 0;
        }
        if self.sched_day != today {
            self.sched_day = today.to_owned();
            self.sched_mask = 0;
        }
    }

    /// Both sides sent `direct_on` and neither turned off since.
    fn paired(&self) -> bool {
        self.we_on && self.peer_on && !self.peer_off
    }
}

/// One finished run. Typed fields with fixed words only, so an address, a key or a raw
/// operator name cannot be stored by mistake. `peer` and `at_ms` are internal only.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectRow {
    peer: NodeId,
    peer_tester: String,
    run: String,
    role: DirectRole,
    by: DirectBy,
    day: String,
    at_ms: u64,
    net: DirectNetKind,
    #[serde(default)]
    metered: bool,
    operator: Option<DirectOperator>,
    v4: bool,
    v6: bool,
    result: DirectResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connect_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    direct_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<DirectPath>,
    #[serde(default)]
    same_lan: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rtt_relay_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rtt_direct_ms: Option<u64>,
    #[serde(default)]
    dropped_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verdicts: Option<DirectVerdicts>,
    #[serde(default)]
    reported: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectStored {
    version: u8,
    owner: NodeId,
    #[serde(default)]
    on: bool,
    #[serde(default)]
    pairs: BTreeMap<NodeId, DirectPair>,
    #[serde(default)]
    rows: Vec<DirectRow>,
    /// Unsent rows pruned and not yet noted in the check log. Never saved.
    #[serde(skip)]
    lost_rows: usize,
    /// Runs started on this phone on `phone_day` (the 150-a-day limit).
    #[serde(default)]
    phone_day: String,
    #[serde(default)]
    phone_runs_today: u32,
    /// `direct_off` messages not yet queued successfully; retried by later passes.
    #[serde(default)]
    off_sends: Vec<DirectOffSend>,
}

impl DirectStored {
    fn fresh(owner: NodeId) -> Self {
        Self {
            version: STORE_VERSION,
            owner,
            on: false,
            pairs: BTreeMap::new(),
            rows: Vec::new(),
            lost_rows: 0,
            phone_day: String::new(),
            phone_runs_today: 0,
            off_sends: Vec::new(),
        }
    }

    fn validate(&self, owner: NodeId) -> Result<()> {
        ensure!(self.version == STORE_VERSION, "direct state version");
        ensure!(self.owner == owner, "{}", storage::OLDER_IDENTITY);
        ensure!(self.pairs.len() <= MAX_PAIRS, "direct state pairs");
        ensure!(self.rows.len() <= MAX_ROWS, "direct state rows");
        ensure!(self.phone_runs_today <= 10_000, "direct state phone count");
        ensure!(self.off_sends.len() <= MAX_PAIRS, "direct state off sends");
        for row in &self.rows {
            ensure!(parse_run(&row.run).is_some(), "direct state run");
            ensure!(
                row.peer_tester.is_empty() || valid_tester(&row.peer_tester),
                "direct state tester"
            );
        }
        Ok(())
    }

    /// Contacts to tell on switch-off: every pair either side had announced (M14).
    fn off_recipients(&self) -> Vec<NodeId> {
        self.pairs
            .iter()
            .filter(|(_, pair)| {
                !pair.peer_off && (pair.we_on || pair.peer_on || pair.pending_on.is_some())
            })
            .map(|(id, _)| *id)
            .collect()
    }

    fn roll_phone_day(&mut self, today: &str) {
        if self.phone_day != today {
            self.phone_day = today.to_owned();
            self.phone_runs_today = 0;
        }
    }

    fn prune(&mut self, now_ms: u64) {
        let cutoff = now_ms.saturating_sub(7 * DAY_MS);
        let unsent = self.unsent();
        self.rows.retain(|row| row.at_ms >= cutoff);
        while self.rows.len() > MAX_ROWS {
            // What the team already has goes first.
            let sent = self.rows.iter().position(|row| row.reported);
            self.rows.remove(sent.unwrap_or(0));
        }
        self.lost_rows += unsent - self.unsent();
    }

    fn unsent(&self) -> usize {
        self.rows.iter().filter(|row| !row.reported).count()
    }
}

/// Why this phone would not ask one contact now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PairLimit {
    PhoneDay,
    PairDay,
    /// Still inside the gap after the last ask, with this long to go.
    Gap(u64),
    /// The contact's phone said `limit`; held for this long.
    Refused(u64),
    Unpaired,
}

impl DirectStored {
    /// The pair and phone limits for starting an ask now, read without recording.
    /// The gap counts from the last ask on any day, so midnight never resets it.
    fn pair_limit(&self, peer: &NodeId, today: &str, wall_now: u64) -> Option<PairLimit> {
        if self.phone_day == today && self.phone_runs_today >= PHONE_DAY_LIMIT {
            return Some(PairLimit::PhoneDay);
        }
        let Some(pair) = self.pairs.get(peer) else {
            return Some(PairLimit::Unpaired);
        };
        if pair.asks_day == today && pair.asks_today >= PAIR_DAY_LIMIT {
            return Some(PairLimit::PairDay);
        }
        let stamp = pair.last_ask_ms?;
        State::direct_within_gap(Some(stamp), wall_now, PAIR_GAP_MS)
            .then(|| PairLimit::Gap(PAIR_GAP_MS - (wall_now - stamp)))
    }

    /// Why "Test now" would start nothing: set only when every taking-part contact
    /// is over a limit. The soonest gap wins over contacts done for the day.
    fn own_limit(
        &self,
        taking: &[NodeId],
        today: &str,
        wall_now: u64,
        held: &BTreeMap<NodeId, u64>,
    ) -> Value {
        let mut limits = Vec::new();
        for peer in taking {
            let limit = match (self.pair_limit(peer, today, wall_now), held.get(peer)) {
                (None, Some(&left)) => Some(PairLimit::Refused(left)),
                (Some(PairLimit::Gap(gap)), Some(&left)) if left >= gap => {
                    Some(PairLimit::Refused(left))
                }
                (limit, _) => limit,
            };
            match limit {
                None => return Value::Null,
                Some(PairLimit::PhoneDay) => return json!({"kind": "phone_day", "peers": []}),
                Some(limit) => limits.push((*peer, limit)),
            }
        }
        let soonest = limits
            .iter()
            .filter_map(|(peer, limit)| match limit {
                PairLimit::Gap(left) => Some((*left, "gap", *peer)),
                PairLimit::Refused(left) => Some((*left, "peer", *peer)),
                _ => None,
            })
            .min();
        match soonest {
            Some((left, kind, peer)) => {
                json!({"kind": kind, "peers": [peer], "seconds": left.div_ceil(1000)})
            }
            None if limits.is_empty() => Value::Null,
            None => json!({"kind": "pair_day", "peers": taking}),
        }
    }
}

/// The outer JSON of the sealed direct file: the sealed state as base64.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectOuterFile {
    version: u8,
    owner: NodeId,
    #[serde(with = "storage::base64_bytes")]
    sealed: Vec<u8>,
}

/// A stable identity for one stored row (run number and role are unique per
/// phone), used to mark reported rows after a report build.
pub(crate) type DirectRowKey = (String, DirectRole);

/// One unreported row ready for the daily report.
pub(crate) struct DirectReportRow {
    pub key: DirectRowKey,
    pub value: Value,
    pub at_ms: u64,
}

/// One parsed incoming direct message, queued for the pass to act on. Keys live only
/// in this memory queue and in the active run, never in a store or a row.
enum DirectEvent {
    Ask {
        from: NodeId,
        run: String,
        at_ms: u64,
        key: [u8; 32],
        by: DirectBy,
        tester: Option<String>,
    },
    Ready {
        from: NodeId,
        run: String,
        key: Option<[u8; 32]>,
        reason: Option<DeclineReason>,
    },
}

/// Where one run got to. At most one run per phone at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectPhase {
    /// Ask sent, waiting for `direct_ready`.
    Asking,
    /// Ask accepted, runner answering.
    Answering,
    /// `direct_ready` got, runner dialling and measuring.
    Dialing,
}

#[derive(Clone)]
struct ActiveRun {
    peer: NodeId,
    peer_tester: String,
    run: String,
    role: DirectRole,
    by: DirectBy,
    phase: DirectPhase,
    /// When the current phase began (ask sent, ask accepted, ready sent out,
    /// dial started): each phase has its own hard timer.
    phase_wall_ms: u64,
    phase_mono_ms: u64,
    /// When measuring began (the dial, or ready going out): the `slept` baseline.
    measure_wall_ms: Option<u64>,
    measure_mono_ms: Option<u64>,
    /// When the ask was sent or accepted: the answerer's total cap (250 s).
    accept_mono_ms: u64,
    facts: DirectNetworkFacts,
    /// Per-run secret, zeroized on drop; only its public key ever travels.
    own_secret: Zeroizing<[u8; 32]>,
    peer_key: Option<[u8; 32]>,
    ready_sent: bool,
    ask_message_id: Option<Uuid>,
    /// How long the first step took: ask to ready (asker) or ask to our ready
    /// sent (answerer). For the screen only, never saved or reported.
    ready_ms: Option<u64>,
}

#[derive(Default)]
struct DirectRuntime {
    runner: Option<Arc<dyn DirectRunner>>,
    facts: Option<DirectNetworkFacts>,
    active: Option<ActiveRun>,
    task: Option<JoinHandle<DirectRunnerOutcome>>,
    /// Fired by the runner when its relay is online; the pass then sends `direct_ready`.
    ready_rx: Option<oneshot::Receiver<()>>,
    /// A non-`direct` runner outcome held briefly before settling (H3/N2),
    /// with the monotonic time it was first seen and the `slept` decision
    /// taken at that moment (R1: sleep during the hold must not hide it).
    pending: Option<(DirectRunnerOutcome, u64, bool)>,
    events: VecDeque<DirectEvent>,
    seen_runs: VecDeque<String>,
    consecutive_errors: u8,
    error_disabled: bool,
    test_now_queue: VecDeque<NodeId>,
    /// Since when queued contacts have waited for a usable network.
    queue_blocked_ms: Option<u64>,
    /// The last pass that saw contacts queued.
    queue_seen_ms: Option<u64>,
    /// Run number and first-step time of the last finished run (screen only).
    last_ready: Option<(String, u64)>,
    /// Contacts whose phone answered `limit`, and when.
    refused: BTreeMap<NodeId, u64>,
    /// Reports with test rows built on this local day (since the node started).
    report_sections: (String, u32),
    /// Last own tester number seen while the delivery check was on; the off
    /// sends need it after the delivery check has cleared its credentials.
    last_tester: String,
}

/// The direct-check state of one node: stored rows behind a lock, the runner and the
/// active run in memory, and the wake-up for the direct pass. Nothing secret is ever
/// printed: `Debug` shows counts only.
pub(crate) struct DirectState {
    path: PathBuf,
    owner: NodeId,
    // Lock order (never reversed, N1/R4): the pass lock outside all, then
    // the check store's lock, then `inner`, then `runtime`. Never take the
    // check store's lock while holding `inner` or `runtime`. (check.rs does
    // hold its lock while briefly taking `inner` for snapshots.)
    inner: Mutex<DirectInner>,
    runtime: Mutex<DirectRuntime>,
    pub(crate) wake: Arc<Notify>,
    pass_lock: tokio::sync::Mutex<()>,
    anchor: Instant,
    #[cfg(any(test, feature = "test-support"))]
    wall_override: Mutex<Option<u64>>,
    #[cfg(any(test, feature = "test-support"))]
    mono_override: Mutex<Option<u64>>,
    #[cfg(test)]
    pub(crate) sent_counts: Mutex<BTreeMap<(NodeId, String), usize>>,
    #[cfg(test)]
    pub(crate) pass_count: Mutex<usize>,
}

struct DirectInner {
    stored: DirectStored,
    /// The file was damaged or unreadable: the trial is off and stays off.
    damaged: bool,
    /// The plain bytes last loaded or written; an unchanged store is never
    /// rewritten, so a tester who never used the trial gets no file (M9).
    saved_plain: Option<Vec<u8>>,
}

impl fmt::Debug for DirectState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.lock().unwrap();
        f.debug_struct("DirectState")
            .field("on", &inner.stored.on)
            .field("damaged", &inner.damaged)
            .field("pairs", &inner.stored.pairs.len())
            .field("rows", &inner.stored.rows.len())
            .finish_non_exhaustive()
    }
}

// --- small helpers --------------------------------------------------------------------------------

/// Parse a run number (16 bytes of hex) and return its lowercase form.
fn parse_run(text: &str) -> Option<String> {
    let bytes = hex::decode(text).ok()?;
    if bytes.len() != 16 {
        return None;
    }
    Some(hex::encode(bytes))
}

fn parse_key(text: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(text).ok()?;
    bytes.try_into().ok()
}

fn new_run() -> String {
    let secret = random_secret();
    hex::encode(&secret[..16])
}

/// One random second inside one schedule window for one contact on one day, derived
/// from the contact, the day and the window so it survives restarts unstated.
fn planned_secs(contact: &NodeId, day: &str, window: usize) -> u64 {
    let (start, end) = WINDOWS[window];
    let mut hash = Sha256::new();
    hash.update(b"pathweft/direct-check/window/v1");
    hash.update(contact.as_bytes());
    hash.update(day.as_bytes());
    hash.update([window as u8]);
    let digest = hash.finalize();
    let span = end - start;
    start + u64::from(u16::from_be_bytes([digest[0], digest[1]])) % span
}

/// The newest day with tests, counted for the page. Words and numbers only.
fn direct_summary(rows: &[DirectRow], wall_now: u64, offset_secs: i32) -> Value {
    let Some(day) = rows.iter().map(|row| row.day.as_str()).max() else {
        return Value::Null;
    };
    // Rows are kept for 7 days; an older day keeps its date.
    let age_days = (0..=7).find(|age| {
        super::check::day_string(wall_now.saturating_sub(age * DAY_MS), offset_secs) == day
    });
    let (mut total, mut direct, mut relay, mut failed, mut not_counted, mut no_answer) =
        (0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
    let mut times = Vec::new();
    for row in rows.iter().filter(|row| row.day == day) {
        total += 1;
        match row.result {
            DirectResult::Direct => {
                direct += 1;
                times.extend(row.direct_ms);
            }
            DirectResult::Relay => relay += 1,
            DirectResult::Unconfirmed | DirectResult::NoConnection => failed += 1,
            other => {
                not_counted += 1;
                if other == DirectResult::NoAnswer {
                    no_answer += 1;
                }
            }
        }
    }
    times.sort_unstable();
    let median = match times.len() {
        0 => None,
        n if n % 2 == 1 => Some(times[n / 2]),
        n => Some((times[n / 2 - 1] + times[n / 2]) / 2),
    };
    json!({
        "day": day,
        "age_days": age_days,
        "total": total,
        "direct": direct,
        "direct_median_ms": median,
        "relay": relay,
        "failed": failed,
        "not_counted": not_counted,
        "no_answer": no_answer,
    })
}

/// The report JSON for one row: fixed words, numbers and bools only.
fn report_value(row: &DirectRow, offset_secs: i32) -> Value {
    let mut value = json!({
        "run": row.run,
        "peer": row.peer_tester,
        "role": row.role,
        "day": row.day,
        "at": super::check::secs_on(&row.day, row.at_ms, offset_secs),
        "by": row.by,
        "net": row.net,
        "v4": row.v4,
        "v6": row.v6,
        "result": row.result,
        "same_lan": row.same_lan,
        "dropped_back": row.dropped_back,
    });
    if let Some(operator) = row.operator {
        value["operator"] = json!(operator);
    }
    if let Some(verdicts) = row.verdicts {
        value["verdicts"] = json!(verdicts);
    }
    if row.net == DirectNetKind::Wifi && row.metered {
        value["metered"] = json!(true);
    }
    if let Some(connect_ms) = row.connect_ms {
        value["connect_ms"] = json!(connect_ms);
    }
    if let Some(direct_ms) = row.direct_ms {
        value["direct_ms"] = json!(direct_ms);
    }
    if let Some(path) = row.path {
        value["path"] = json!(path);
    }
    if let Some(rtt) = row.rtt_relay_ms {
        value["rtt_relay_ms"] = json!(rtt);
    }
    if let Some(rtt) = row.rtt_direct_ms {
        value["rtt_direct_ms"] = json!(rtt);
    }
    value
}

impl DirectState {
    fn path_for(control: &Path) -> Result<PathBuf> {
        storage::state_path(control, ".check/direct")
    }

    /// Open the sealed file if there is one. A missing, damaged or future-version file
    /// means the trial is off; it never fails the node.
    pub(crate) fn open(control: &Path, owner: NodeId, identity: &Identity) -> Arc<Self> {
        let path = Self::path_for(control).unwrap_or_else(|_| control.to_path_buf());
        let (stored, damaged) = match Self::load(&path, owner, identity) {
            Ok(Some(stored)) => (stored, false),
            Ok(None) => (DirectStored::fresh(owner), false),
            Err(_) => {
                let mut fresh = DirectStored::fresh(owner);
                fresh.on = false;
                (fresh, true)
            }
        };
        // The loaded (or fresh) bytes are the baseline: saving an unchanged
        // store writes nothing, so never-users get no file (M9).
        let saved_plain = if damaged {
            None
        } else {
            pathweft_core::to_zeroizing_json(&stored)
                .ok()
                .map(|plain| plain.to_vec())
        };
        Arc::new(Self {
            path,
            owner,
            inner: Mutex::new(DirectInner {
                stored,
                damaged,
                saved_plain,
            }),
            runtime: Mutex::new(DirectRuntime::default()),
            wake: Arc::new(Notify::new()),
            pass_lock: tokio::sync::Mutex::new(()),
            anchor: Instant::now(),
            #[cfg(any(test, feature = "test-support"))]
            wall_override: Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            mono_override: Mutex::new(None),
            #[cfg(test)]
            sent_counts: Mutex::new(BTreeMap::new()),
            #[cfg(test)]
            pass_count: Mutex::new(0),
        })
    }

    fn load(path: &Path, owner: NodeId, identity: &Identity) -> Result<Option<DirectStored>> {
        let outer: Option<DirectOuterFile> = storage::read_private_json(path, MAX_STORE_BYTES)?;
        let Some(outer) = outer else {
            return Ok(None);
        };
        ensure!(outer.version == STORE_VERSION, "direct state version");
        ensure!(outer.owner == owner, "{}", storage::OLDER_IDENTITY);
        let plain = identity
            .open_at_rest(STORE_LABEL, &outer.sealed)
            .context("direct state failed authentication")?;
        let stored: DirectStored = serde_json::from_slice(&plain)?;
        stored.validate(owner)?;
        Ok(Some(stored))
    }

    /// Seal and save plain bytes. The caller holds the inner lock.
    fn save_inner(&self, identity: &Identity, plain: &[u8]) -> Result<()> {
        let sealed = identity.seal_at_rest(STORE_LABEL, plain)?;
        let outer = DirectOuterFile {
            version: STORE_VERSION,
            owner: self.owner,
            sealed,
        };
        let bytes = serde_json::to_vec(&outer)?;
        storage::write_private_state(&self.path, self.owner, &bytes, MAX_STORE_BYTES)
    }

    /// Save after a change; prunes first, and writes nothing when unchanged. A
    /// failed save switches the trial off and tries to delete the stale file, so
    /// a later start cannot revive an `on` nobody can turn off (H5). Caller holds
    /// the inner lock.
    fn save_locked(&self, identity: &Identity, inner: &mut DirectInner) {
        if inner.damaged {
            return;
        }
        inner.stored.prune(self.wall_ms());
        let Ok(plain) = pathweft_core::to_zeroizing_json(&inner.stored) else {
            inner.damaged = true;
            inner.stored.on = false;
            return;
        };
        if inner.saved_plain.as_deref() == Some(&plain[..]) {
            return;
        }
        if self.save_inner(identity, &plain).is_err() {
            inner.damaged = true;
            inner.stored.on = false;
            let _ = storage::remove_private_state(&self.path, self.owner, MAX_STORE_BYTES);
            return;
        }
        inner.saved_plain = Some(plain.to_vec());
    }

    /// Persist an explicit off: Err when neither the save nor deleting the file
    /// worked, so the caller can refuse a false "off" (H5).
    fn persist_off_locked(&self, identity: &Identity, inner: &mut DirectInner) -> Result<()> {
        self.save_locked(identity, inner);
        if !inner.damaged {
            return Ok(());
        }
        // Damaged here means the save just failed (or the store already was):
        // the file on disk may still say on, so remove it outright.
        storage::remove_private_state(&self.path, self.owner, MAX_STORE_BYTES)?;
        Ok(())
    }

    /// Save after the daily report marked rows reported. A failed save switches the
    /// trial off (the marked rows then simply go again in a later report).
    pub(crate) fn save_after_report(&self, identity: &Identity) {
        let mut inner = self.inner.lock().unwrap();
        self.save_locked(identity, &mut inner);
    }

    fn wall_ms(&self) -> u64 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(now) = *self.wall_override.lock().unwrap() {
            return now;
        }
        crate::outbox::now_ms().unwrap_or(0)
    }

    fn mono_ms(&self) -> u64 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(now) = *self.mono_override.lock().unwrap() {
            return now;
        }
        self.anchor
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    #[cfg(test)]
    pub(crate) fn set_now(&self, now: u64) {
        *self.wall_override.lock().unwrap() = Some(now);
    }

    #[cfg(test)]
    pub(crate) fn set_mono(&self, now: u64) {
        *self.mono_override.lock().unwrap() = Some(now);
    }

    fn runner(&self) -> Option<Arc<dyn DirectRunner>> {
        self.runtime.lock().unwrap().runner.clone()
    }

    fn facts(&self) -> Option<DirectNetworkFacts> {
        self.runtime.lock().unwrap().facts
    }

    /// Waiting `direct_on` outbox ids, so the check pass never forgets a finished
    /// row before the direct pass has read its outcome (M1).
    pub(crate) fn pending_on_ids(&self) -> Vec<Uuid> {
        let inner = self.inner.lock().unwrap();
        inner
            .stored
            .pairs
            .values()
            .filter_map(|pair| pair.pending_on.as_ref().map(|p| p.message_id))
            .collect()
    }

    /// Waiting direct rows of our own (`direct_on`s still pending): the send pacing
    /// below counts only these, never delivery-check rows of any kind, so waiting
    /// check notes/probes cannot block direct sends (and vice versa).
    fn direct_waiting_count(&self) -> usize {
        let inner = self.inner.lock().unwrap();
        inner
            .stored
            .pairs
            .values()
            .filter(|pair| pair.pending_on.is_some())
            .count()
    }

    pub(crate) fn has_unreported(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        !inner.damaged && inner.stored.rows.iter().any(|row| !row.reported)
    }

    /// Unreported rows for the next daily report, oldest first.
    pub(crate) fn report_snapshot(&self, offset_secs: i32) -> Vec<DirectReportRow> {
        let inner = self.inner.lock().unwrap();
        if inner.damaged {
            return Vec::new();
        }
        inner
            .stored
            .rows
            .iter()
            .filter(|row| !row.reported)
            .map(|row| DirectReportRow {
                key: (row.run.clone(), row.role),
                value: report_value(row, offset_secs),
                at_ms: row.at_ms,
            })
            .collect()
    }

    /// Whether one more report may carry test rows on `today`.
    pub(crate) fn report_section_free(&self, today: &str) -> bool {
        let runtime = self.runtime.lock().unwrap();
        runtime.report_sections.0 != today || runtime.report_sections.1 < DIRECT_REPORTS_PER_DAY
    }

    pub(crate) fn note_report_section(&self, today: &str) {
        let mut runtime = self.runtime.lock().unwrap();
        if runtime.report_sections.0 != today {
            runtime.report_sections = (today.to_owned(), 0);
        }
        runtime.report_sections.1 += 1;
    }

    /// Unsent rows lost since the last call.
    pub(crate) fn take_lost_rows(&self) -> usize {
        std::mem::take(&mut self.inner.lock().unwrap().stored.lost_rows)
    }

    /// Contacts still held after their `limit` answer, with the time left.
    fn held(&self, wall_now: u64) -> BTreeMap<NodeId, u64> {
        self.runtime
            .lock()
            .unwrap()
            .refused
            .iter()
            .filter(|&(_, &at)| State::direct_within_gap(Some(at), wall_now, PEER_REFUSED_HOLD_MS))
            .map(|(peer, &at)| (*peer, PEER_REFUSED_HOLD_MS - (wall_now - at)))
            .collect()
    }

    /// Whether the unsent rows are more than one report can carry today. The
    /// saved count gates first, before any row JSON is built: the in-memory
    /// cap resets on a restart, so row reports may take at most
    /// DIRECT_REPORTS_PER_DAY of the day's eight report numbers, and four
    /// numbers always stay free for other reports (check.rs).
    pub(crate) fn wants_report(&self, today: &str, offset_secs: i32, saved_today: u32) -> bool {
        if saved_today >= DIRECT_REPORTS_PER_DAY || !self.report_section_free(today) {
            return false;
        }
        let mut size = 1;
        self.report_snapshot(offset_secs).iter().any(|row| {
            size += row.value.to_string().len() + 1;
            size > MAX_DIRECT_REPORT_BYTES
        })
    }

    /// Test support (D-121 review): add one unreported test row.
    #[cfg(test)]
    pub(crate) fn insert_test_row(&self, peer: NodeId, run: String, day: String, at_ms: u64) {
        let mut inner = self.inner.lock().unwrap();
        inner.stored.on = true;
        inner.stored.rows.push(DirectRow {
            peer,
            peer_tester: String::new(),
            run,
            role: DirectRole::Ask,
            by: DirectBy::Schedule,
            day,
            at_ms,
            net: DirectNetKind::Wifi,
            metered: false,
            operator: None,
            v4: true,
            v6: false,
            result: DirectResult::Direct,
            connect_ms: None,
            direct_ms: None,
            path: None,
            same_lan: false,
            rtt_relay_ms: None,
            rtt_direct_ms: None,
            dropped_back: false,
            verdicts: None,
            reported: false,
        });
    }

    pub(crate) fn mark_reported(&self, keys: &[DirectRowKey]) {
        if keys.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        for row in &mut inner.stored.rows {
            if keys.contains(&(row.run.clone(), row.role)) {
                row.reported = true;
            }
        }
    }
}

// --- wire messages --------------------------------------------------------------------------------

/// Direct-check wire shape. Unknown fields are ignored, as older builds do.
#[derive(Serialize, Deserialize)]
struct DirectWireMsg {
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tester: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answer: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pad: Option<String>,
}

impl DirectWireMsg {
    fn new(kind: &str, tester: Option<String>, answer: Option<bool>) -> Self {
        Self {
            kind: kind.to_owned(),
            tester,
            answer,
            run: None,
            at_ms: None,
            key: None,
            by: None,
            reason: None,
            pad: None,
        }
    }
}

fn direct_wire_text(msg: DirectWireMsg) -> String {
    let base = serde_json::to_string(&msg).unwrap_or_default();
    let target = 20 + usize::from(random_below(181));
    let pad_len = target.saturating_sub(base.len() + 11);
    let mut msg = msg;
    if pad_len > 0 {
        msg.pad = Some("p".repeat(pad_len));
    }
    serde_json::to_string(&msg).unwrap_or(base)
}

fn random_below(limit: u8) -> u8 {
    // Rejection sampling below the largest multiple of `limit` that fits a byte.
    let bound = 256u16 - (256u16 % u16::from(limit));
    loop {
        let byte = random_secret()[0];
        if u16::from(byte) < bound {
            return byte % limit;
        }
    }
}

impl State {
    fn direct_wall_ms(&self) -> u64 {
        self.direct.wall_ms()
    }

    fn direct_mono_ms(&self) -> u64 {
        self.direct.mono_ms()
    }

    /// Install the runner (step 3, at start). `None` means unavailable and hidden,
    /// and aborts any running call at once (M10).
    pub fn direct_set_runner(&self, runner: Option<Arc<dyn DirectRunner>>) {
        let mut runtime = self.direct.runtime.lock().unwrap();
        let old = runtime.runner.take();
        if runner.is_none()
            && let Some(task) = runtime.task.take()
        {
            task.abort();
            runtime.pending = None;
            runtime.ready_rx = None;
            drop(runtime);
            if let Some(old) = old {
                Self::direct_stop_runner(&old);
            }
            self.direct.wake.notify_one();
            return;
        }
        runtime.runner = runner;
    }

    /// Set the host's current network facts, or clear them with `None` (C3).
    /// Not set means no runs; clearing them ends any run as `network_changed`
    /// at the next pass, like any other facts change.
    pub fn direct_set_network_facts(&self, facts: impl Into<Option<DirectNetworkFacts>>) {
        self.direct.runtime.lock().unwrap().facts = facts.into();
        self.direct.wake.notify_one();
    }

    /// Handle one validated direct-check text from a pinned contact (called from
    /// `check_handle`). Synchronous: `direct_on`/`direct_off` update the saved state
    /// here; `direct_ask`/`direct_ready` are queued for the direct pass, which owns
    /// every timer and every runner call. A phone whose switch is off consumes and
    /// forgets all four kinds without recording anything.
    pub(crate) fn direct_handle(&self, source: NodeId, text: &str) {
        if self.contact(&source).is_none() || self.is_blocked(&source) {
            return;
        }
        let Ok(msg) = serde_json::from_str::<DirectWireMsg>(text) else {
            return;
        };
        // The delivery check must be on (its snapshot holds the pairs this needs).
        let snap = self.check_pairs_snapshot();
        if !snap.on {
            return;
        }
        match msg.kind.as_str() {
            "direct_on" | "direct_off" => {
                let mut inner = self.direct.inner.lock().unwrap();
                if inner.damaged || !inner.stored.on {
                    return;
                }
                let from_snap = snap.pairs.get(&source);
                let tester = msg
                    .tester
                    .as_deref()
                    .filter(|t| valid_tester(t))
                    .map(str::to_owned)
                    .or_else(|| from_snap.and_then(|p| p.peer_tester.clone()));
                let pair = inner.stored.pairs.entry(source).or_default();
                if let Some(tester) = tester {
                    pair.peer_tester = Some(tester);
                }
                if msg.kind == "direct_on" {
                    pair.peer_on = true;
                    pair.peer_off = false;
                    if msg.answer == Some(true) {
                        // An answer proves our `direct_on` arrived; never answer an answer.
                        if pair.pending_on.is_none() {
                            pair.we_on = true;
                        }
                    } else {
                        // Every `direct_on` that is not an answer is answered (C1),
                        // even if ours already went out: theirs may have been sent
                        // while we were off and only this one proves us to them.
                        // An owed answer never waits out an old retry wait (N6).
                        pair.need_on = true;
                        pair.on_answer = true;
                        pair.on_retry_day = None;
                        pair.on_retry_count = 0;
                    }
                } else {
                    // `direct_off` is never answered (see the module note): no loops.
                    pair.peer_off = true;
                    pair.peer_on = false;
                }
                self.direct.save_locked(&self.identity, &mut inner);
                drop(inner);
                self.direct.wake.notify_one();
            }
            "direct_ask" => {
                let (Some(run_raw), Some(at_ms), Some(key_raw)) =
                    (msg.run.as_deref(), msg.at_ms, msg.key.as_deref())
                else {
                    return;
                };
                let (Some(run), Some(key)) = (parse_run(run_raw), parse_key(key_raw)) else {
                    return;
                };
                // Clock-skew refusal: a send time more than 5 minutes from this clock
                // is stale and dropped without a reply, a row or a counter.
                let now = self.direct_wall_ms();
                if now.abs_diff(at_ms) > SKEW_MS {
                    return;
                }
                {
                    let inner = self.direct.inner.lock().unwrap();
                    if inner.damaged || !inner.stored.on {
                        return;
                    }
                }
                let mut runtime = self.direct.runtime.lock().unwrap();
                // Asks and readys have separate caps, so asks cannot starve a ready.
                let asks = runtime
                    .events
                    .iter()
                    .filter(|event| matches!(event, DirectEvent::Ask { .. }))
                    .count();
                if asks < 32 {
                    runtime.events.push_back(DirectEvent::Ask {
                        from: source,
                        run,
                        at_ms,
                        key,
                        by: DirectBy::parse(msg.by.as_deref()),
                        tester: msg.tester.clone(),
                    });
                }
                drop(runtime);
                self.direct.wake.notify_one();
            }
            "direct_ready" => {
                let Some(run_raw) = msg.run.as_deref() else {
                    return;
                };
                let Some(run) = parse_run(run_raw) else {
                    return;
                };
                let key = match msg.key.as_deref() {
                    Some(raw) => parse_key(raw),
                    None => None,
                };
                if msg.key.is_some() && key.is_none() {
                    return;
                }
                let reason = DeclineReason::parse(msg.reason.as_deref());
                if key.is_none() && reason.is_none() {
                    return;
                }
                {
                    let inner = self.direct.inner.lock().unwrap();
                    if inner.damaged || !inner.stored.on {
                        return;
                    }
                }
                let mut runtime = self.direct.runtime.lock().unwrap();
                let readys = runtime
                    .events
                    .iter()
                    .filter(|event| matches!(event, DirectEvent::Ready { .. }))
                    .count();
                if readys < 32 {
                    runtime.events.push_back(DirectEvent::Ready {
                        from: source,
                        run,
                        key,
                        reason,
                    });
                }
                drop(runtime);
                self.direct.wake.notify_one();
            }
            _ => {}
        }
    }

    /// Queue one direct-check message on the reserved channel.
    async fn direct_queue(
        &self,
        to: NodeId,
        kind: &'static str,
        text: String,
        ttl_ms: u64,
    ) -> Result<Uuid> {
        let id = self.check_queue(to, text, ttl_ms).await?;
        #[cfg(not(test))]
        let _ = kind;
        #[cfg(test)]
        {
            *self
                .direct
                .sent_counts
                .lock()
                .unwrap()
                .entry((to, kind.to_owned()))
                .or_insert(0) += 1;
        }
        Ok(id)
    }

    fn direct_take_active(&self) -> Option<ActiveRun> {
        self.direct.runtime.lock().unwrap().active.take()
    }

    fn direct_take_task(&self) -> Option<JoinHandle<DirectRunnerOutcome>> {
        let mut runtime = self.direct.runtime.lock().unwrap();
        runtime.ready_rx.take();
        runtime.task.take()
    }

    /// Tell a runner to stop; a panicking runner must not take the node down (M11).
    fn direct_stop_runner(runner: &Arc<dyn DirectRunner>) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runner.stop()));
    }

    /// Abort the runner task and tell the runner to stop. No lock is held afterwards.
    fn direct_cancel_task(&self) {
        let (task, runner) = {
            let mut runtime = self.direct.runtime.lock().unwrap();
            runtime.pending = None;
            (runtime.task.take(), runtime.runner.clone())
        };
        if let Some(task) = task {
            task.abort();
        }
        if let Some(runner) = runner {
            Self::direct_stop_runner(&runner);
        }
    }

    /// Cancel the active run (runner stopped, task aborted) and finish it.
    async fn direct_cancel_active(&self, result: DirectResult) {
        if let Some(active) = self.direct_take_active() {
            self.direct_cancel_task();
            self.direct_finish(active, result, None).await;
        }
    }

    /// True when wall time outran monotonic time by over 2 s since a baseline
    /// (the measure start, else the phase start): the phone was suspended.
    fn direct_slept(&self, active: &ActiveRun) -> bool {
        let (wall0, mono0) = match (active.measure_wall_ms, active.measure_mono_ms) {
            (Some(wall), Some(mono)) => (wall, mono),
            _ => (active.phase_wall_ms, active.phase_mono_ms),
        };
        let wall_delta = self.direct_wall_ms() as i128 - wall0 as i128;
        let mono_delta = self.direct_mono_ms() as i128 - mono0 as i128;
        (wall_delta - mono_delta).unsigned_abs() > SLEPT_GAP_MS as u128
    }

    /// The pair gap for a last-ask stamp (any day; a stamp in the future
    /// from a clock once set ahead never blocks, Low).
    fn direct_within_gap(last: Option<u64>, now: u64, gap_ms: u64) -> bool {
        last.is_some_and(|stamp| stamp <= now && now - stamp < gap_ms)
    }

    fn direct_seen(run: &str, runtime: &mut DirectRuntime) -> bool {
        runtime.seen_runs.iter().any(|seen| seen == run)
    }

    fn direct_remember(run: String, runtime: &mut DirectRuntime) {
        if runtime.seen_runs.len() >= 256 {
            runtime.seen_runs.pop_front();
        }
        runtime.seen_runs.push_back(run);
    }

    /// Finish one run: apply the `slept` rule, write exactly one row, and update the
    /// consecutive-error count (three in a row stop the trial until restart). Callers
    /// take the active run and any task out first and cancel them when the finish is
    /// a cancellation, so no lock is held while the runner winds down.
    async fn direct_finish(
        &self,
        active: ActiveRun,
        base: DirectResult,
        measured: Option<DirectMeasured>,
    ) {
        let slept = self.direct_slept(&active);
        self.direct_finish_decided(active, base, measured, slept)
            .await;
    }

    /// `direct_finish` with the `slept` decision already taken (held results
    /// settle with the decision from when the outcome was first seen, R1).
    async fn direct_finish_decided(
        &self,
        active: ActiveRun,
        base: DirectResult,
        measured: Option<DirectMeasured>,
        slept: bool,
    ) {
        let wall_now = self.direct_wall_ms();
        let result = if slept
            && matches!(
                base,
                DirectResult::Direct
                    | DirectResult::Relay
                    | DirectResult::Unconfirmed
                    | DirectResult::NoConnection
                    | DirectResult::NobodyConnected
                    | DirectResult::NoAnswer
                    | DirectResult::Error
            ) {
            DirectResult::Slept
        } else {
            base
        };
        // The day a row belongs to uses the delivery check's UTC offset.
        let snap = self.check_pairs_snapshot();
        let today = super::check::day_string(wall_now, snap.utc_offset_secs);
        let facts = active.facts;
        let row = DirectRow {
            peer: active.peer,
            peer_tester: active.peer_tester.clone(),
            run: active.run.clone(),
            role: active.role,
            by: active.by,
            day: today,
            at_ms: wall_now,
            net: facts.kind,
            metered: facts.metered,
            operator: if facts.kind == DirectNetKind::Mobile {
                facts.operator
            } else {
                None
            },
            v4: facts.v4,
            v6: facts.v6,
            result,
            connect_ms: measured.and_then(|m| m.connect_ms),
            direct_ms: measured.and_then(|m| m.direct_ms),
            path: measured.and_then(|m| m.path),
            same_lan: measured.is_some_and(|m| m.same_lan),
            rtt_relay_ms: measured.and_then(|m| m.rtt_relay_ms),
            rtt_direct_ms: measured.and_then(|m| m.rtt_direct_ms),
            dropped_back: measured.is_some_and(|m| m.dropped_back),
            verdicts: measured.map(|m| {
                if m.peer_verdict.is_some() {
                    DirectVerdicts::Both
                } else {
                    DirectVerdicts::Own
                }
            }),
            reported: false,
        };
        {
            let mut inner = self.direct.inner.lock().unwrap();
            if !inner.damaged {
                inner.stored.rows.push(row);
                inner.stored.prune(wall_now);
                self.direct.save_locked(&self.identity, &mut inner);
            }
        }
        {
            let mut runtime = self.direct.runtime.lock().unwrap();
            if result == DirectResult::Error {
                runtime.consecutive_errors = runtime.consecutive_errors.saturating_add(1);
                if runtime.consecutive_errors >= 3 {
                    runtime.error_disabled = true;
                    runtime.test_now_queue.clear();
                }
            } else {
                runtime.consecutive_errors = 0;
            }
            runtime.active = None;
            runtime.ready_rx = None;
            runtime.pending = None;
            runtime.last_ready = active.ready_ms.map(|ms| (active.run.clone(), ms));
        }
    }

    /// Start an asker run: counters first (both limits count it), then the ask itself.
    /// A failed queue rolls the counters back and leaves no row.
    async fn direct_start_ask(
        &self,
        peer: NodeId,
        peer_tester: String,
        by: DirectBy,
        snap: &CheckSnap,
    ) -> bool {
        // One run at a time, checked before any counter moves (M2).
        if self.direct.runtime.lock().unwrap().active.is_some() {
            return false;
        }
        let wall_now = self.direct_wall_ms();
        let today = super::check::day_string(wall_now, snap.utc_offset_secs);
        let Some(facts) = self.direct.facts() else {
            return false;
        };
        if facts.block().is_some() {
            return false;
        }
        let Some(runner) = self.direct.runner() else {
            return false;
        };
        let run = new_run();
        // Only the public key travels; the secret stays here (M1).
        let own_secret = random_secret();
        let own_public = Self::direct_public_key(&runner, &own_secret);
        let prev_last: Option<u64>;
        {
            let mut inner = self.direct.inner.lock().unwrap();
            if inner.damaged || !inner.stored.on {
                return false;
            }
            let stored = &mut inner.stored;
            stored.roll_phone_day(&today);
            stored.phone_runs_today = stored.phone_runs_today.saturating_add(1);
            let pair = stored.pairs.entry(peer).or_default();
            pair.roll_day(&today);
            prev_last = pair.last_ask_ms;
            pair.last_ask_ms = Some(wall_now);
            pair.asks_today = pair.asks_today.saturating_add(1);
            if !peer_tester.is_empty() {
                pair.peer_tester = Some(peer_tester.clone());
            }
            self.direct.save_locked(&self.identity, &mut inner);
            if inner.damaged {
                return false;
            }
        }
        {
            let mut runtime = self.direct.runtime.lock().unwrap();
            if runtime.active.is_some() || Self::direct_seen(&run, &mut runtime) {
                return false;
            }
            Self::direct_remember(run.clone(), &mut runtime);
            runtime.active = Some(ActiveRun {
                peer,
                peer_tester,
                run: run.clone(),
                role: DirectRole::Ask,
                by,
                phase: DirectPhase::Asking,
                phase_wall_ms: wall_now,
                phase_mono_ms: self.direct_mono_ms(),
                measure_wall_ms: None,
                measure_mono_ms: None,
                accept_mono_ms: self.direct_mono_ms(),
                facts,
                own_secret,
                peer_key: None,
                ready_sent: false,
                ask_message_id: None,
                ready_ms: None,
            });
        }
        // A panicking `public_key` ends the run as `error` (N8); counters were
        // spent starting it, exactly as for a runner that faults at once.
        let Some(own_public) = own_public else {
            if let Some(active) = self.direct_take_active() {
                self.direct_finish(active, DirectResult::Error, None).await;
            }
            return true;
        };
        let mut ask = DirectWireMsg::new("direct_ask", Some(snap.tester.clone()), None);
        ask.run = Some(run.clone());
        ask.at_ms = Some(wall_now);
        ask.key = Some(hex::encode(own_public));
        ask.by = Some(
            serde_json::to_value(by)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned(),
        );
        let text = direct_wire_text(ask);
        let queued = self
            .direct_queue(peer, "direct_ask", text, TTL_ASK_READY_MS)
            .await;
        if let Ok(message_id) = queued {
            let mut runtime = self.direct.runtime.lock().unwrap();
            if let Some(active) = runtime.active.as_mut() {
                active.ask_message_id = Some(message_id);
            }
            return true;
        }
        // Roll the counters back; no run happened and no row is written.
        self.direct_take_active();
        let mut inner = self.direct.inner.lock().unwrap();
        if !inner.damaged {
            let stored = &mut inner.stored;
            if stored.phone_day == today {
                stored.phone_runs_today = stored.phone_runs_today.saturating_sub(1);
            }
            if let Some(pair) = stored.pairs.get_mut(&peer) {
                pair.roll_day(&today);
                pair.last_ask_ms = prev_last;
                pair.asks_today = pair.asks_today.saturating_sub(1);
            }
            self.direct.save_locked(&self.identity, &mut inner);
        }
        false
    }

    fn direct_request(active: &ActiveRun, peer_key: [u8; 32]) -> DirectRunRequest {
        DirectRunRequest {
            run: active.run.clone(),
            peer_key,
            own_secret: active.own_secret.clone(),
            facts: active.facts,
        }
    }

    /// A panicking `public_key` is `None`, never a dead worker (N8, as M11
    /// for `stop`).
    fn direct_public_key(runner: &Arc<dyn DirectRunner>, secret: &[u8; 32]) -> Option<[u8; 32]> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runner.public_key(secret))).ok()
    }

    /// Spawn a runner call; the wrapper wakes the pass when it finishes (H1).
    /// The wake rides a drop guard, so a panicking runner future wakes the
    /// pass too instead of leaving settling to the 5 s check loop (Low).
    fn direct_spawn(&self, fut: impl Future<Output = DirectRunnerOutcome> + Send + 'static) {
        struct WakeOnDrop(Arc<Notify>);
        impl Drop for WakeOnDrop {
            fn drop(&mut self) {
                self.0.notify_one();
            }
        }
        let wake = self.direct.wake.clone();
        let task = tokio::spawn(async move {
            let _guard = WakeOnDrop(wake);
            fut.await
        });
        self.direct.runtime.lock().unwrap().task = Some(task);
    }

    fn direct_spawn_answer(&self, active: ActiveRun, peer_key: [u8; 32]) {
        let Some(runner) = self.direct.runner() else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        let req = Self::direct_request(&active, peer_key);
        let signal = DirectReadySignal {
            tx,
            wake: self.direct.wake.clone(),
        };
        self.direct_spawn(async move { runner.answer(req, signal).await });
        self.direct.runtime.lock().unwrap().ready_rx = Some(rx);
    }

    fn direct_spawn_dial(&self, active: ActiveRun) {
        let (Some(runner), Some(peer_key)) = (self.direct.runner(), active.peer_key) else {
            return;
        };
        let req = Self::direct_request(&active, peer_key);
        self.direct_spawn(async move { runner.dial(req).await });
    }

    async fn direct_send_wire(
        &self,
        to: NodeId,
        kind: &'static str,
        msg: DirectWireMsg,
        ttl_ms: u64,
    ) -> bool {
        self.direct_queue(to, kind, direct_wire_text(msg), ttl_ms)
            .await
            .is_ok()
    }

    /// Send `direct_ready` with a decline reason (no key travels with a reason).
    async fn direct_send_ready_reason(
        &self,
        to: NodeId,
        run: &str,
        reason: DeclineReason,
        tester: &str,
    ) {
        let mut ready = DirectWireMsg::new("direct_ready", Some(tester.to_owned()), None);
        ready.run = Some(run.to_owned());
        ready.reason = Some(
            serde_json::to_value(reason)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned(),
        );
        let _ = self
            .direct_send_wire(to, "direct_ready", ready, TTL_ASK_READY_MS)
            .await;
    }

    /// If the runner reported online, send `direct_ready` with our per-run key once.
    async fn direct_send_ready_key(&self, tester: &str) {
        let active = {
            let mut runtime = self.direct.runtime.lock().unwrap();
            let Some(active) = runtime.active.as_mut() else {
                return;
            };
            if active.role != DirectRole::Answer
                || active.phase != DirectPhase::Answering
                || active.ready_sent
            {
                return;
            }
            active.ready_sent = true;
            active.ready_ms = Some(self.direct_mono_ms().saturating_sub(active.accept_mono_ms));
            // The answerer's waiting and measuring budgets start here (M6, M7).
            active.phase_wall_ms = self.direct_wall_ms();
            active.phase_mono_ms = self.direct_mono_ms();
            active.measure_wall_ms = Some(active.phase_wall_ms);
            active.measure_mono_ms = Some(active.phase_mono_ms);
            active.clone()
        };
        // Only the public key travels; the secret stays here (M1).
        let Some(runner) = self.direct.runner() else {
            return;
        };
        let mut ready = DirectWireMsg::new("direct_ready", Some(tester.to_owned()), None);
        ready.run = Some(active.run.clone());
        let Some(public) = Self::direct_public_key(&runner, &active.own_secret) else {
            self.direct_cancel_active(DirectResult::Error).await;
            return;
        };
        ready.key = Some(hex::encode(public));
        let _ = self
            .direct_send_wire(active.peer, "direct_ready", ready, TTL_ASK_READY_MS)
            .await;
    }

    /// Record one valid ask for a pair (and the paced limit-reply stamp when
    /// `limit_reply`). False when the store is damaged or the trial is off.
    fn direct_record_ask(
        &self,
        peer: NodeId,
        today: &str,
        wall_now: u64,
        limit_reply: bool,
    ) -> bool {
        let mut inner = self.direct.inner.lock().unwrap();
        if inner.damaged || !inner.stored.on {
            return false;
        }
        let pair = inner.stored.pairs.entry(peer).or_default();
        pair.roll_day(today);
        pair.last_ask_ms = Some(wall_now);
        pair.asks_today = pair.asks_today.saturating_add(1);
        if limit_reply {
            pair.last_limit_reply_ms = Some(wall_now);
        }
        self.direct.save_locked(&self.identity, &mut inner);
        !inner.damaged
    }

    /// Act on one accepted `direct_ask`. Every valid ask (right contact, eligible pair,
    /// fresh enough) starts the pair's counters on this side too; declines reply with a
    /// fixed reason and write no row here. Stale, repeated, unknown and ineligible asks
    /// are dropped silently, and over-limit asks get at most one reply per minute.
    async fn direct_handle_ask(
        &self,
        from: NodeId,
        run: String,
        at_ms: u64,
        key: [u8; 32],
        by: DirectBy,
        tester_in: Option<String>,
    ) {
        // Still fresh by the time the pass acts on it (rechecked, design section 2).
        if self.direct_wall_ms().abs_diff(at_ms) > SKEW_MS {
            return;
        }
        // Fresh contact state, not a snapshot from the start of the pass (H4).
        if self.contact(&from).is_none() || self.is_blocked(&from) {
            return;
        }
        {
            let mut runtime = self.direct.runtime.lock().unwrap();
            if runtime.runner.is_none() || runtime.error_disabled {
                return;
            }
            if Self::direct_seen(&run, &mut runtime) {
                return;
            }
        }
        let snap = self.check_pairs_snapshot();
        if !snap.on {
            return;
        }
        let Some(pair_snap) = snap.pairs.get(&from) else {
            return;
        };
        if !pair_snap.taking_part {
            return;
        }
        let wall_now = self.direct_wall_ms();
        let today = super::check::day_string(wall_now, snap.utc_offset_secs);
        // The paired tester number wins over the one in the ask: a contact
        // must not spoof another number into our row or the tie-break (Low).
        let incoming_tester = pair_snap
            .peer_tester
            .clone()
            .or_else(|| tester_in.filter(|t| valid_tester(t)));
        // Limit readings before this ask touches any counter.
        let (prev_last, prev_asks, prev_phone, last_limit_reply, peer_tester) = {
            let inner = self.direct.inner.lock().unwrap();
            if inner.damaged || !inner.stored.on {
                return;
            }
            let stored = &inner.stored;
            let Some(pair) = stored.pairs.get(&from) else {
                return;
            };
            if !pair.paired() {
                return;
            }
            let prev_phone = if stored.phone_day == today {
                stored.phone_runs_today
            } else {
                0
            };
            let prev_asks = if pair.asks_day == today {
                pair.asks_today
            } else {
                0
            };
            let peer_tester = incoming_tester
                .clone()
                .or_else(|| pair.peer_tester.clone())
                .unwrap_or_default();
            (
                pair.last_ask_ms,
                prev_asks,
                prev_phone,
                pair.last_limit_reply_ms,
                peer_tester,
            )
        };
        {
            let mut runtime = self.direct.runtime.lock().unwrap();
            Self::direct_remember(run.clone(), &mut runtime);
        }
        // Both tapped at once: the lower tester number's ask wins (M4). If that is
        // the incoming ask and we are only waiting on our own, yield to it.
        let mut bypass_gap = false;
        let yield_to_them = {
            let runtime = self.direct.runtime.lock().unwrap();
            runtime.active.as_ref().is_some_and(|active| {
                active.role == DirectRole::Ask
                    && active.phase == DirectPhase::Asking
                    && active.peer == from
            }) && incoming_tester
                .as_deref()
                .is_some_and(|tester| !snap.tester.is_empty() && tester < snap.tester.as_str())
        };
        if yield_to_them {
            self.direct_cancel_active(DirectResult::Stopped).await;
            bypass_gap = true;
        }
        // Over the limit: one paced reply per minute, then silence, and no
        // counter or synced write for the dropped asks (M13).
        let over_limit = !bypass_gap
            && (Self::direct_within_gap(prev_last, wall_now, PAIR_GAP_ANSWER_MS)
                || prev_asks >= PAIR_DAY_LIMIT
                || prev_phone >= PHONE_DAY_LIMIT);
        if over_limit {
            if Self::direct_within_gap(last_limit_reply, wall_now, PAIR_GAP_MS) {
                return;
            }
            if !self.direct_record_ask(from, &today, wall_now, true) {
                return;
            }
            self.direct_send_ready_reason(from, &run, DeclineReason::Limit, &snap.tester)
                .await;
            return;
        }
        // Within the limits: this valid ask starts the pair's counters here too.
        if !self.direct_record_ask(from, &today, wall_now, false) {
            return;
        }
        if self.direct.runtime.lock().unwrap().active.is_some() {
            self.direct_send_ready_reason(from, &run, DeclineReason::Busy, &snap.tester)
                .await;
            return;
        }
        let facts = self.direct.facts();
        if facts.is_none_or(|f| f.block().is_some()) {
            self.direct_send_ready_reason(from, &run, DeclineReason::Network, &snap.tester)
                .await;
            return;
        }
        let facts = facts.expect("checked above");
        // Accept: count the run on this phone, then start the runner.
        let own_secret = random_secret();
        {
            let mut inner = self.direct.inner.lock().unwrap();
            if !inner.damaged {
                inner.stored.roll_phone_day(&today);
                inner.stored.phone_runs_today = inner.stored.phone_runs_today.saturating_add(1);
                self.direct.save_locked(&self.identity, &mut inner);
            }
        }
        let now_mono = self.direct_mono_ms();
        let active = ActiveRun {
            peer: from,
            peer_tester,
            run: run.clone(),
            role: DirectRole::Answer,
            by,
            phase: DirectPhase::Answering,
            phase_wall_ms: wall_now,
            phase_mono_ms: now_mono,
            measure_wall_ms: None,
            measure_mono_ms: None,
            accept_mono_ms: now_mono,
            facts,
            own_secret,
            peer_key: Some(key),
            ready_sent: false,
            ask_message_id: None,
            ready_ms: None,
        };
        {
            let mut runtime = self.direct.runtime.lock().unwrap();
            if runtime.active.is_some() {
                return;
            }
            runtime.active = Some(active.clone());
        }
        self.direct_spawn_answer(active, key);
    }

    /// Act on one `direct_ready`: only the run this phone is waiting on, from the
    /// contact it asked. Anything else (wrong contact, wrong or repeated run, a late
    /// ready after `no_answer`) is dropped.
    async fn direct_handle_ready(
        &self,
        from: NodeId,
        run: String,
        key: Option<[u8; 32]>,
        reason: Option<DeclineReason>,
    ) {
        enum Next {
            Decline(ActiveRun),
            Dial(ActiveRun),
        }
        let next = {
            let mut runtime = self.direct.runtime.lock().unwrap();
            let Some(active) = runtime.active.as_mut() else {
                return;
            };
            if active.role != DirectRole::Ask
                || active.phase != DirectPhase::Asking
                || active.peer != from
                || active.run != run
            {
                return;
            }
            if reason.is_some() {
                Next::Decline(runtime.active.take().expect("active checked above"))
            } else {
                let Some(key) = key else { return };
                active.phase = DirectPhase::Dialing;
                active.ready_ms = Some(self.direct_mono_ms().saturating_sub(active.accept_mono_ms));
                active.peer_key = Some(key);
                // The dial budget and the `slept` baseline start at the dial (C2, M7).
                active.phase_wall_ms = self.direct_wall_ms();
                active.phase_mono_ms = self.direct_mono_ms();
                active.measure_wall_ms = Some(active.phase_wall_ms);
                active.measure_mono_ms = Some(active.phase_mono_ms);
                Next::Dial(active.clone())
            }
        };
        {
            // What the other phone said about limits, for the status.
            let mut runtime = self.direct.runtime.lock().unwrap();
            if reason == Some(DeclineReason::Limit) {
                let now = self.direct_wall_ms();
                runtime.refused.insert(from, now);
            } else {
                runtime.refused.remove(&from);
            }
        }
        match next {
            Next::Decline(active) => {
                self.direct_finish(active, DirectResult::Declined, None)
                    .await;
            }
            Next::Dial(active) => {
                if self.direct.runner().is_none() {
                    if let Some(active) = self.direct_take_active() {
                        self.direct_finish(active, DirectResult::Stopped, None)
                            .await;
                    }
                    return;
                }
                self.direct_spawn_dial(active);
            }
        }
    }

    fn direct_map_outcome(
        role: DirectRole,
        outcome: DirectRunnerOutcome,
    ) -> (DirectResult, Option<DirectMeasured>) {
        match outcome {
            DirectRunnerOutcome::Measured(measured) => {
                // `direct` only when both verdicts say direct. Verdicts exchanged
                // but not both direct is `relay`; our verdict alone (the exchange
                // may have been lost) is `unconfirmed`, counted as a failure.
                let result = match (measured.verdict, measured.peer_verdict) {
                    (DirectVerdict::Direct, Some(DirectVerdict::Direct)) => DirectResult::Direct,
                    (_, Some(_)) => DirectResult::Relay,
                    _ => DirectResult::Unconfirmed,
                };
                (result, Some(measured))
            }
            DirectRunnerOutcome::DialFailed => {
                // Asker: its dial failed. Answerer: nobody ever connected (C3).
                let result = match role {
                    DirectRole::Ask => DirectResult::NoConnection,
                    DirectRole::Answer => DirectResult::NobodyConnected,
                };
                (result, None)
            }
            DirectRunnerOutcome::NobodyConnected => {
                let result = match role {
                    DirectRole::Ask => DirectResult::NoConnection,
                    DirectRole::Answer => DirectResult::NobodyConnected,
                };
                (result, None)
            }
            DirectRunnerOutcome::PeerStopped => (DirectResult::Stopped, None),
            DirectRunnerOutcome::RelayDown => (DirectResult::RelayDown, None),
            DirectRunnerOutcome::Error => (DirectResult::Error, None),
        }
    }

    /// One direct pass: settle the active run, act on queued messages, resolve
    /// `direct_on` sends, then start at most one new run. Runs from the serve loop
    /// worker and directly in tests; the pass lock serialises it with switch changes.
    pub(crate) async fn direct_pass(&self) {
        #[cfg(test)]
        {
            *self.direct.pass_count.lock().unwrap() += 1;
        }
        let _guard = self.direct.pass_lock.lock().await;
        self.direct_pass_inner().await;
    }

    /// "Test now" means now: contacts that have waited five minutes for a usable
    /// network are not tested hours later when it returns.
    fn direct_drop_waiting_queue(&self, wall_now: u64) {
        let mut runtime = self.direct.runtime.lock().unwrap();
        if runtime.test_now_queue.is_empty() {
            runtime.queue_blocked_ms = None;
            runtime.queue_seen_ms = None;
            return;
        }
        // Passes run every few seconds while contacts wait. A longer gap means the
        // phone slept.
        if let Some(seen) = runtime.queue_seen_ms.replace(wall_now)
            && wall_now.saturating_sub(seen) > QUEUE_WAIT_MS
        {
            runtime.test_now_queue.clear();
            runtime.queue_blocked_ms = None;
            runtime.queue_seen_ms = None;
            return;
        }
        let usable = runtime.facts.is_some_and(|facts| facts.block().is_none());
        match runtime.queue_blocked_ms {
            Some(since) if wall_now.saturating_sub(since) >= QUEUE_WAIT_MS => {
                runtime.test_now_queue.clear();
                runtime.queue_blocked_ms = None;
            }
            _ if usable => runtime.queue_blocked_ms = None,
            None => runtime.queue_blocked_ms = Some(wall_now),
            Some(_) => {}
        }
    }

    async fn direct_pass_inner(&self) {
        // A damaged store ends any run first (H6): no timer may outlive it.
        let damaged = self.direct.inner.lock().unwrap().damaged;
        if damaged {
            self.direct_cancel_active(DirectResult::Stopped).await;
            let mut runtime = self.direct.runtime.lock().unwrap();
            runtime.events.clear();
            runtime.test_now_queue.clear();
            return;
        }
        // Idle while off: no snapshot, no locks beyond brief ones. Pending off
        // sends and pruneable old rows still count as work (M14, Low). Both
        // facts are read under `inner` and the lock is dropped before
        // `runtime` is taken (N1 lock order).
        {
            let (off_idle, old_rows) = {
                let inner = self.direct.inner.lock().unwrap();
                let wall_now = self.direct_wall_ms();
                let cutoff = wall_now.saturating_sub(7 * DAY_MS);
                (
                    !inner.stored.on && inner.stored.off_sends.is_empty(),
                    inner.stored.rows.iter().any(|row| row.at_ms < cutoff),
                )
            };
            if off_idle && !old_rows {
                let runtime = self.direct.runtime.lock().unwrap();
                if runtime.active.is_none()
                    && runtime.events.is_empty()
                    && runtime.test_now_queue.is_empty()
                {
                    return;
                }
            }
        }
        let snap = self.check_pairs_snapshot();
        if !snap.tester.is_empty() {
            self.direct.runtime.lock().unwrap().last_tester = snap.tester.clone();
        }
        let wall_now = self.direct_wall_ms();
        let today = super::check::day_string(wall_now, snap.utc_offset_secs);
        // The delivery check off (not damaged): stop, clear, tell the contacts.
        if !snap.on && !snap.damaged {
            self.direct_stop_delivery_off_inner(false).await;
            self.direct_send_pending_offs().await;
            return;
        }
        if !snap.on {
            // Damaged delivery-check store: still prune old rows and drop
            // saved offs here, or the pass would wake every 5 s for ever
            // doing nothing (R3).
            self.direct_cancel_active(DirectResult::Stopped).await;
            let mut inner = self.direct.inner.lock().unwrap();
            inner.stored.off_sends.clear();
            inner.stored.prune(wall_now);
            return;
        }

        // The runner came online: send `direct_ready` with our key, once. This runs
        // before settling the task so a fast finish cannot swallow the signal.
        let online = {
            let mut runtime = self.direct.runtime.lock().unwrap();
            match runtime.ready_rx.as_mut() {
                Some(rx) => match rx.try_recv() {
                    Ok(()) => true,
                    Err(oneshot::error::TryRecvError::Empty) => false,
                    Err(oneshot::error::TryRecvError::Closed) => {
                        runtime.ready_rx = None;
                        false
                    }
                },
                None => false,
            }
        };
        if online {
            self.direct_send_ready_key(&snap.tester).await;
        }

        self.direct_poll_active().await;
        self.direct_drop_waiting_queue(wall_now);

        // Queued asks and readys, oldest first.
        let events: Vec<DirectEvent> = {
            let mut runtime = self.direct.runtime.lock().unwrap();
            runtime.events.drain(..).collect()
        };
        for event in events {
            match event {
                DirectEvent::Ask {
                    from,
                    run,
                    at_ms,
                    key,
                    by,
                    tester,
                } => {
                    self.direct_handle_ask(from, run, at_ms, key, by, tester)
                        .await;
                }
                DirectEvent::Ready {
                    from,
                    run,
                    key,
                    reason,
                } => {
                    self.direct_handle_ready(from, run, key, reason).await;
                }
            }
        }

        let on_now = {
            let inner = self.direct.inner.lock().unwrap();
            inner.stored.on
        };
        if !on_now {
            // Off sends retry here, and old rows finally prune while off (Low).
            self.direct_send_pending_offs().await;
            let mut inner = self.direct.inner.lock().unwrap();
            let before = inner.stored.rows.len();
            inner.stored.prune(wall_now);
            if inner.stored.rows.len() != before {
                self.direct.save_locked(&self.identity, &mut inner);
            }
            return;
        }
        self.direct_resolve_pending_on(&snap, &today, wall_now);
        self.direct_ensure_pairs(&snap, &today);
        self.direct_send_ons(&snap, &today).await;

        let (runner_present, error_disabled, facts_now) = {
            let runtime = self.direct.runtime.lock().unwrap();
            (
                runtime.runner.is_some(),
                runtime.error_disabled,
                runtime.facts,
            )
        };
        if !runner_present || error_disabled {
            return;
        }
        let Some(facts) = facts_now else {
            return;
        };
        if facts.block().is_some() {
            return;
        }
        // "Test now" first, then the schedule. Each starts at most one run.
        if self.direct_start_test_now(&snap).await {
            return;
        }
        self.direct_start_scheduled(&snap, &today, wall_now).await;
    }

    /// Settle the active run: privacy first (blocked, removed, no longer paired,
    /// peer off), then the network, then a held failed result, then the task,
    /// then the hard timer of the current phase.
    async fn direct_poll_active(&self) {
        let active = {
            let runtime = self.direct.runtime.lock().unwrap();
            runtime.active.clone()
        };
        let Some(active) = active else {
            return;
        };
        let snap = self.check_pairs_snapshot();
        let taking = snap
            .pairs
            .get(&active.peer)
            .is_some_and(|pair| pair.taking_part);
        let peer_off = {
            let inner = self.direct.inner.lock().unwrap();
            inner
                .stored
                .pairs
                .get(&active.peer)
                .is_some_and(|pair| pair.peer_off)
        };
        if self.contact(&active.peer).is_none()
            || self.is_blocked(&active.peer)
            || !taking
            || peer_off
            || !snap.on
        {
            self.direct_cancel_active(DirectResult::Stopped).await;
            return;
        }
        if self.direct.runner().is_none() {
            self.direct_cancel_active(DirectResult::Stopped).await;
            return;
        }
        // Any network difference ends the run (H3): the host bumps `network` on
        // every change, and a kind change or a blocking fact counts too.
        let network_gone = match self.direct.facts() {
            None => true,
            Some(facts) => {
                facts.block().is_some()
                    || facts.network != active.facts.network
                    || facts.kind != active.facts.kind
            }
        };
        if network_gone {
            self.direct_cancel_active(DirectResult::NetworkChanged)
                .await;
            return;
        }
        // A held failed result settles after the hold, unless the network check
        // above fired first.
        let pending = self.direct.runtime.lock().unwrap().pending;
        if let Some((outcome, since, slept)) = pending {
            if self.direct_mono_ms().saturating_sub(since) >= FAIL_HOLD_MS {
                self.direct.runtime.lock().unwrap().pending = None;
                self.direct_take_active();
                let (result, measured) = Self::direct_map_outcome(active.role, outcome);
                self.direct_finish_decided(active, result, measured, slept)
                    .await;
            }
            return;
        }
        let task_done = {
            let runtime = self.direct.runtime.lock().unwrap();
            runtime.task.as_ref().is_some_and(|task| task.is_finished())
        };
        if task_done {
            let Some(handle) = self.direct_take_task() else {
                return;
            };
            let outcome = match handle.await {
                Ok(outcome) => outcome,
                // A panic inside the runner task is an `error` result (design section 8).
                Err(_) => DirectRunnerOutcome::Error,
            };
            let (result, measured) = Self::direct_map_outcome(active.role, outcome);
            if result == DirectResult::Direct {
                self.direct_take_active();
                self.direct_finish(active, result, measured).await;
            } else {
                // Hold every result but `direct` briefly (N2, extending H3): a
                // late network report wins over `unconfirmed`/`relay` too.
                self.direct.runtime.lock().unwrap().pending =
                    Some((outcome, self.direct_mono_ms(), self.direct_slept(&active)));
            }
            return;
        }
        let mono_now = self.direct_mono_ms();
        // Answerer total cap (250 s from accepting the ask, M3): after ready
        // this is the module's only cap; the runner owns the 180 s wait (N5).
        if active.role == DirectRole::Answer
            && mono_now.saturating_sub(active.accept_mono_ms) > ANSWER_TOTAL_MS
        {
            let result = if self.direct_slept(&active) {
                DirectResult::Slept
            } else {
                DirectResult::Error
            };
            self.direct_cancel_active(result).await;
            return;
        }
        let elapsed = mono_now.saturating_sub(active.phase_mono_ms);
        // After ready the module sets no phase cap (N5): the runner's own
        // 180 s wait ends the waiting, and the 250 s total above bounds all.
        let hard = match active.phase {
            DirectPhase::Asking => Some((ASK_WAIT_MS, DirectResult::NoAnswer)),
            DirectPhase::Answering if !active.ready_sent => {
                Some((PRE_READY_HARD_MS, DirectResult::Error))
            }
            DirectPhase::Answering => None,
            DirectPhase::Dialing => Some((DIAL_HARD_MS, DirectResult::Error)),
        };
        if let Some((hard_ms, result)) = hard
            && elapsed > hard_ms
        {
            // A timer that fires only because the phone slept is `slept` (M7).
            let result = if self.direct_slept(&active)
                && matches!(result, DirectResult::Error | DirectResult::NobodyConnected)
            {
                DirectResult::Slept
            } else {
                result
            };
            self.direct_cancel_active(result).await;
        }
    }

    fn direct_resolve_pending_on(&self, snap: &CheckSnap, today: &str, now: u64) {
        let infos = {
            let outbox = self.outbox.lock().unwrap();
            outbox.check_entry_infos()
        };
        let mut inner = self.direct.inner.lock().unwrap();
        if inner.damaged || !inner.stored.on {
            return;
        }
        let mut dirty = false;
        for pair in inner.stored.pairs.values_mut() {
            let Some(pending) = pair.pending_on.clone() else {
                continue;
            };
            match infos.get(&pending.message_id) {
                Some(info) if info.state == DeliveryState::Delivered => {
                    pair.pending_on = None;
                    pair.we_on = true;
                    // Keep an owed answer to a `direct_on` that arrived while ours
                    // was in flight (C1): it goes out on a later pass.
                    if !(pair.need_on && pair.on_answer) {
                        pair.need_on = false;
                        pair.on_answer = false;
                    }
                    pair.on_retry_count = 0;
                    dirty = true;
                }
                Some(info)
                    if info.state == DeliveryState::Expired
                        || info.state == DeliveryState::Cancelled
                        || now >= info.expires_at_ms =>
                {
                    let wait_days: u64 = match pair.on_retry_count {
                        0 => 1,
                        1 => 3,
                        _ => 7,
                    };
                    pair.on_retry_count = pair.on_retry_count.saturating_add(1);
                    pair.pending_on = None;
                    pair.we_on = false;
                    pair.need_on = true;
                    pair.on_retry_day = Some(super::check::day_string(
                        now.saturating_add(wait_days * DAY_MS),
                        snap.utc_offset_secs,
                    ));
                    dirty = true;
                }
                Some(_) => {}
                None => {
                    if pending.day != today {
                        pair.pending_on = None;
                        pair.we_on = false;
                        pair.need_on = true;
                        dirty = true;
                    }
                }
            }
        }
        if dirty {
            self.direct.save_locked(&self.identity, &mut inner);
        }
    }

    /// Keep pair records for the delivery-check pairs now, and queue the first
    /// `direct_on` to a pair that has not exchanged one yet.
    fn direct_ensure_pairs(&self, snap: &CheckSnap, today: &str) {
        let active_peer = {
            let runtime = self.direct.runtime.lock().unwrap();
            runtime.active.as_ref().map(|active| active.peer)
        };
        let mut inner = self.direct.inner.lock().unwrap();
        if inner.damaged || !inner.stored.on {
            return;
        }
        let mut dirty = false;
        let before = inner.stored.pairs.len();
        inner
            .stored
            .pairs
            .retain(|id, _| snap.pairs.contains_key(id) || Some(*id) == active_peer);
        if inner.stored.pairs.len() != before {
            dirty = true;
        }
        for (contact, pair_snap) in &snap.pairs {
            let is_new = !inner.stored.pairs.contains_key(contact);
            let pair = inner.stored.pairs.entry(*contact).or_default();
            if is_new {
                dirty = true;
            }
            pair.roll_day(today);
            if pair_snap
                .peer_tester
                .as_ref()
                .is_some_and(|tester| pair.peer_tester.as_deref() != Some(tester.as_str()))
            {
                pair.peer_tester = pair_snap.peer_tester.clone();
                dirty = true;
            }
            if pair_snap.taking_part
                && !pair.we_on
                && pair.pending_on.is_none()
                && !pair.need_on
                && pair.on_retry_day.as_deref().is_none_or(|day| day <= today)
            {
                pair.need_on = true;
                // Their `direct_on` already reached us: ours is the answer to it.
                pair.on_answer = pair.peer_on;
                dirty = true;
            }
        }
        if dirty {
            self.direct.save_locked(&self.identity, &mut inner);
        }
    }

    async fn direct_send_ons(&self, snap: &CheckSnap, today: &str) {
        let sending: Vec<(NodeId, bool)> = {
            let inner = self.direct.inner.lock().unwrap();
            let mut list = Vec::new();
            if !inner.damaged && inner.stored.on {
                for (contact, pair) in &inner.stored.pairs {
                    let taking = snap
                        .pairs
                        .get(contact)
                        .is_some_and(|pair_snap| pair_snap.taking_part);
                    if taking
                        && pair.need_on
                        && pair.pending_on.is_none()
                        && pair.on_retry_day.as_deref().is_none_or(|day| day <= today)
                    {
                        list.push((*contact, pair.on_answer));
                    }
                }
            }
            list
        };
        let mut waiting = self.direct.direct_waiting_count();
        let mut sent = 0usize;
        for (to, answer) in sending {
            if sent >= MAX_SENDS_PER_PASS || waiting >= MAX_WAITING_ON_OFF {
                break;
            }
            let text = direct_wire_text(DirectWireMsg::new(
                "direct_on",
                Some(snap.tester.clone()),
                Some(answer),
            ));
            if let Ok(message_id) = self
                .direct_queue(to, "direct_on", text, TTL_ON_OFF_MS)
                .await
            {
                sent += 1;
                waiting += 1;
                let mut inner = self.direct.inner.lock().unwrap();
                if let Some(pair) = inner.stored.pairs.get_mut(&to) {
                    pair.pending_on = Some(DirectPendingSend {
                        message_id,
                        day: today.to_owned(),
                    });
                    pair.we_on = true;
                    pair.need_on = false;
                    pair.on_answer = false;
                }
                self.direct.save_locked(&self.identity, &mut inner);
            }
        }
    }

    /// This pair's stored peer tester when both sides agreed and the delivery check
    /// pairs the contact now.
    fn direct_eligible(&self, peer: &NodeId, snap: &CheckSnap) -> Option<String> {
        if !snap.pairs.get(peer).is_some_and(|p| p.taking_part) {
            return None;
        }
        let inner = self.direct.inner.lock().unwrap();
        let pair = inner.stored.pairs.get(peer)?;
        if !pair.paired() {
            return None;
        }
        Some(
            snap.pairs
                .get(peer)
                .and_then(|p| p.peer_tester.clone())
                .or_else(|| pair.peer_tester.clone())
                .unwrap_or_default(),
        )
    }

    fn direct_limits_block(&self, peer: &NodeId, today: &str, wall_now: u64) -> bool {
        if self.direct.held(wall_now).contains_key(peer) {
            return true;
        }
        let inner = self.direct.inner.lock().unwrap();
        inner.stored.pair_limit(peer, today, wall_now).is_some()
    }

    async fn direct_start_test_now(&self, snap: &CheckSnap) -> bool {
        let wall_now = self.direct_wall_ms();
        let today = super::check::day_string(wall_now, snap.utc_offset_secs);
        loop {
            let peer = {
                let runtime = self.direct.runtime.lock().unwrap();
                if runtime.active.is_some() {
                    return false;
                }
                runtime.test_now_queue.front().copied()
            };
            let Some(peer) = peer else {
                return false;
            };
            let eligible = self
                .direct_eligible(&peer, snap)
                .filter(|_| !self.direct_limits_block(&peer, &today, wall_now));
            // This contact's turn is now: queued, skipped for a limit, or started.
            self.direct
                .runtime
                .lock()
                .unwrap()
                .test_now_queue
                .pop_front();
            if let Some(peer_tester) = eligible
                && self
                    .direct_start_ask(peer, peer_tester, DirectBy::Button, snap)
                    .await
            {
                return true;
            }
        }
    }

    async fn direct_start_scheduled(&self, snap: &CheckSnap, today: &str, wall_now: u64) {
        // A window that comes due during a run waits for a later pass (M2).
        if self.direct.runtime.lock().unwrap().active.is_some() {
            return;
        }
        // Local seconds of day.
        let offset_ms = i64::from(snap.utc_offset_secs) * 1000;
        let local_ms = wall_now as i64 + offset_ms;
        let secs = local_ms.rem_euclid(DAY_MS as i64) as u64 / 1000;
        for (contact, pair_snap) in &snap.pairs {
            if !pair_snap.taking_part {
                continue;
            }
            let Some(peer_tester) = pair_snap.peer_tester.clone() else {
                continue;
            };
            // The phone with the lower tester number asks.
            if snap.tester.is_empty() || snap.tester >= peer_tester {
                continue;
            }
            let Some(eligible_tester) = self.direct_eligible(contact, snap) else {
                continue;
            };
            let due_mask = {
                let inner = self.direct.inner.lock().unwrap();
                let Some(pair) = inner.stored.pairs.get(contact) else {
                    continue;
                };
                let mask = if pair.sched_day == today {
                    pair.sched_mask
                } else {
                    0
                };
                let mut due = 0u8;
                for (window, bounds) in WINDOWS.iter().enumerate() {
                    let planned = planned_secs(contact, today, window);
                    // Inside the window, at or after this pair's planned second.
                    // A missed window stays missed until the next one.
                    let in_window = secs >= planned && secs < bounds.1;
                    if mask & (1 << window) == 0 && in_window {
                        due |= 1 << window;
                    }
                }
                due
            };
            if due_mask == 0 {
                continue;
            }
            // Mark the window used before attempting the ask (M3): a blocked pair
            // or a full outbox spends the window instead of retrying every pass.
            {
                let mut inner = self.direct.inner.lock().unwrap();
                if let Some(pair) = inner.stored.pairs.get_mut(contact) {
                    pair.roll_day(today);
                    pair.sched_mask |= due_mask;
                    self.direct.save_locked(&self.identity, &mut inner);
                }
            }
            if self.direct_limits_block(contact, today, wall_now) {
                continue;
            }
            if self
                .direct_start_ask(*contact, eligible_tester, DirectBy::Schedule, snap)
                .await
            {
                return;
            }
        }
    }

    /// Turn the trial on or off (pass lock held by the caller). Turning off cancels
    /// any run first (a `stopped` row), saves the off sends, then tries to send them.
    /// `auto` is the once-only turn-on of `direct_default_on`: it writes the chosen
    /// mark only after the state is saved, so a failed save or a kill in between is
    /// retried at the next start instead of staying off for good.
    async fn direct_set_inner(&self, on: bool, auto: bool) -> Result<Value> {
        let snap = self.check_pairs_snapshot();
        if on {
            ensure!(!snap.damaged && snap.on, "direct check is unavailable");
            ensure!(
                self.direct.runner().is_some(),
                "direct check is unavailable"
            );
            {
                let runtime = self.direct.runtime.lock().unwrap();
                ensure!(!runtime.error_disabled, "direct check is unavailable");
            }
            {
                let mut inner = self.direct.inner.lock().unwrap();
                ensure!(!inner.damaged, "direct check is unavailable");
                // First, so that an off which later cannot be saved (and so
                // removes the state file) is still never undone by itself. The
                // automatic turn-on writes its mark after the save, below.
                if !auto {
                    self.remember_chosen()?;
                }
                if !inner.stored.on {
                    // A fresh agreement exchange: counters and schedule stay, the
                    // on/off flags between this pair of phones start again, and
                    // unsent offs from before are superseded by being on again.
                    for pair in inner.stored.pairs.values_mut() {
                        pair.we_on = false;
                        pair.peer_on = false;
                        pair.peer_off = false;
                        pair.need_on = false;
                        pair.on_answer = false;
                        pair.pending_on = None;
                        // A fresh turn-on owes its answer now, not after an old
                        // retry wait (N6).
                        pair.on_retry_day = None;
                        pair.on_retry_count = 0;
                    }
                    inner.stored.off_sends.clear();
                    inner.stored.on = true;
                }
                self.direct.save_locked(&self.identity, &mut inner);
                ensure!(!inner.damaged, "direct check is unavailable");
                if auto {
                    // The saved state alone proves the turn-on; the next start
                    // rewrites the mark if this write is lost.
                    let _ = self.remember_chosen();
                } else {
                    self.forget_again();
                }
            }
            self.direct.wake.notify_one();
            self.direct_pass_inner().await;
            return Ok(self.direct_status());
        }
        // Off: recipients are every pair either side had announced (M14), not only
        // fully paired ones. Their offs are saved first and retried by later passes.
        let tester = snap.tester.clone();
        let (was_on, recipients, waiting_ids) = {
            let inner = self.direct.inner.lock().unwrap();
            if inner.damaged || !inner.stored.on {
                (false, Vec::new(), Vec::new())
            } else {
                let recipients = inner.stored.off_recipients();
                let waiting_ids = inner
                    .stored
                    .pairs
                    .values()
                    .filter_map(|pair| pair.pending_on.as_ref().map(|p| p.message_id))
                    .collect();
                (true, recipients, waiting_ids)
            }
        };
        // An explicit switch-off stays off, also when it was not on yet (chosen
        // before the very first start): write its mark before anything changes
        // in memory (run, rows, stored state), so a failed write leaves
        // everything as it was and the error reaches the host. Any pending
        // turn-on-again from a delete-and-close goes too.
        self.remember_chosen()?;
        self.forget_again();
        let ask_id = {
            let runtime = self.direct.runtime.lock().unwrap();
            runtime.active.as_ref().and_then(|a| a.ask_message_id)
        };
        if let Some(active) = self.direct_take_active() {
            self.direct_cancel_task();
            self.direct_finish(active, DirectResult::Stopped, None)
                .await;
        } else {
            self.direct_cancel_task();
        }
        {
            let mut runtime = self.direct.runtime.lock().unwrap();
            runtime.events.clear();
            runtime.test_now_queue.clear();
        }
        // Waiting `direct_on`/`direct_ask` rows for the cancelled run go too.
        {
            let mut outbox = self.outbox.lock().unwrap();
            for id in waiting_ids.into_iter().chain(ask_id) {
                let _ = outbox.cancel(id);
            }
        }
        {
            let mut inner = self.direct.inner.lock().unwrap();
            inner.stored.on = false;
            for pair in inner.stored.pairs.values_mut() {
                pair.pending_on = None;
            }
            // Only a real on-to-off transition replaces the saved list; a
            // second off while already off keeps unsent sends (N4).
            if was_on {
                inner.stored.off_sends = recipients
                    .iter()
                    .map(|to| DirectOffSend {
                        to: *to,
                        tester: tester.clone(),
                    })
                    .collect();
            }
            // H5: an off that cannot be saved or deleted is an error, never a
            // false success that revives on the next start.
            self.direct.persist_off_locked(&self.identity, &mut inner)?;
        }
        self.direct_send_pending_offs().await;
        Ok(self.direct_status())
    }

    async fn direct_send_off(&self, to: NodeId, tester: &str) -> bool {
        // `direct_off` is never sent as an answer and never answered (module note).
        // An entry saved without our number (a crash between the two switches)
        // goes out without one; the receiver already accepts that (R2).
        let tester = (!tester.is_empty()).then(|| tester.to_owned());
        let msg = DirectWireMsg::new("direct_off", tester, Some(false));
        self.direct_send_wire(to, "direct_off", msg, TTL_ON_OFF_MS)
            .await
    }

    /// Try saved off sends, at most the same waiting limit as `direct_on`
    /// sends (N7), so a pile of offs cannot starve the delivery check's own
    /// probes. Successes leave the saved list. Sends to contacts that are
    /// gone or blocked can never queue, so they are dropped instead of
    /// retrying every pass for ever (Low).
    pub(crate) async fn direct_send_pending_offs(&self) {
        let pending: Vec<DirectOffSend> = {
            let mut inner = self.direct.inner.lock().unwrap();
            if inner.damaged {
                Vec::new()
            } else {
                let before = inner.stored.off_sends.len();
                inner.stored.off_sends.retain(|entry| {
                    self.contact(&entry.to).is_some() && !self.is_blocked(&entry.to)
                });
                if inner.stored.off_sends.len() != before {
                    self.direct.save_locked(&self.identity, &mut inner);
                }
                inner.stored.off_sends.clone()
            }
        };
        if pending.is_empty() {
            return;
        }
        let mut waiting = self.direct.direct_waiting_count();
        let mut sent: Vec<NodeId> = Vec::new();
        for entry in pending {
            if sent.len() >= MAX_SENDS_PER_PASS || waiting >= MAX_WAITING_ON_OFF {
                break;
            }
            if self.direct_send_off(entry.to, &entry.tester).await {
                sent.push(entry.to);
                waiting += 1;
            }
        }
        if sent.is_empty() {
            return;
        }
        let mut inner = self.direct.inner.lock().unwrap();
        inner
            .stored
            .off_sends
            .retain(|entry| !sent.contains(&entry.to));
        self.direct.save_locked(&self.identity, &mut inner);
    }

    /// Stop the trial because the delivery check went off (pass lock held): cancel
    /// any run, save the off sends, and clear rows and pairs so nothing from the
    /// old tester number can ever be reported under a new one (H7).
    async fn direct_stop_delivery_off_inner(&self, delete_results: bool) {
        let snap = self.check_pairs_snapshot();
        let own_tester = if !snap.tester.is_empty() {
            snap.tester.clone()
        } else {
            self.direct.runtime.lock().unwrap().last_tester.clone()
        };
        let (was_on, recipients): (bool, Vec<NodeId>) = {
            let inner = self.direct.inner.lock().unwrap();
            if inner.damaged || !inner.stored.on {
                (false, Vec::new())
            } else {
                (true, inner.stored.off_recipients())
            }
        };
        self.direct_cancel_active(DirectResult::Stopped).await;
        {
            let mut runtime = self.direct.runtime.lock().unwrap();
            runtime.events.clear();
            runtime.test_now_queue.clear();
        }
        let mut inner = self.direct.inner.lock().unwrap();
        if !inner.damaged {
            inner.stored.on = false;
            inner.stored.rows.clear();
            inner.stored.pairs.clear();
            // Only the transition replaces the list: a later pass while the
            // delivery check stays off must not wipe unsent offs (N4).
            if was_on {
                inner.stored.off_sends = recipients
                    .iter()
                    .map(|to| DirectOffSend {
                        to: *to,
                        tester: own_tester.clone(),
                    })
                    .collect();
            }
            inner.stored.phone_runs_today = 0;
            inner.stored.phone_day.clear();
            if delete_results && was_on {
                // "Delete my sent results & close" is not the person switching
                // direct tests off: after a new agreement they turn on again,
                // like the delivery check. Only from a real on, so an explicit
                // switch-off before it stays off.
                let _ = self.remember_again();
            }
            // Best effort here (the delivery switch is already going off): the
            // saved list above is what a later start retries or supersedes.
            let _ = self.direct.persist_off_locked(&self.identity, &mut inner);
        }
    }

    /// Stop for a delivery-check off, then send the saved offs. The `check_set`
    /// hook calls the stop before cancelling waiting check rows and this send
    /// after, so the offs are not cancelled with everything else (H7).
    pub(crate) async fn direct_stop_delivery_off(&self, delete_results: bool) {
        let _guard = self.direct.pass_lock.lock().await;
        self.direct_stop_delivery_off_inner(delete_results).await;
    }

    pub(crate) async fn direct_send_offs_now(&self) {
        // Under the pass lock, so a pass cannot interleave and wipe or
        // double-send the saved list (N4).
        let _guard = self.direct.pass_lock.lock().await;
        self.direct_send_pending_offs().await;
    }

    /// Switch the trial on or off for the host (step 3 connects it). On requires the
    /// delivery check on, a runner installed, and no three-error stop. Never enrolled
    /// by an update: a missing store starts off and turning the delivery check on does
    /// not turn this on.
    pub async fn direct_set(&self, on: bool) -> Result<Value> {
        let _guard = self.direct.pass_lock.lock().await;
        self.direct_set_inner(on, false).await
    }

    /// The empty file that says the switch was on once, or was switched off
    /// before it ever was. With it, or with the state file, the switch never
    /// turns on by itself again.
    fn chosen_path(&self) -> PathBuf {
        self.direct.path.with_file_name("direct-chosen")
    }

    fn remember_chosen(&self) -> Result<()> {
        storage::write_private_state(&self.chosen_path(), self.direct.owner, b"1", 1)
    }

    /// The empty file that says a "Delete my sent results & close" stopped the
    /// trial while it was on: the next `direct_default_on` (after a new
    /// agreement) turns it on again, once. An explicit switch by the person
    /// removes it (`forget_again`), so their choice still wins.
    fn again_path(&self) -> PathBuf {
        self.direct.path.with_file_name("direct-again")
    }

    fn remember_again(&self) -> Result<()> {
        storage::write_private_state(&self.again_path(), self.direct.owner, b"1", 1)
    }

    fn forget_again(&self) {
        let _ = storage::remove_private_state(&self.again_path(), self.direct.owner, 1);
    }

    /// Turn the switch on for a person who never chose (D-122). A saved state
    /// means it was on before, so an off stays off; so does a damaged one. Needs
    /// the delivery check on and a runner, like the switch itself: the host asks
    /// again at its next start when they are not there yet.
    pub async fn direct_default_on(&self) -> Result<Value> {
        let _guard = self.direct.pass_lock.lock().await;
        if self.again_path().try_exists()? {
            // Stopped by "Delete my sent results & close" while on: turn on
            // again, like the delivery check. The mark stays until the turn-on
            // is saved, so a failure or a kill in between retries next start.
            let turned = self.direct_set_inner(true, true).await?;
            self.forget_again();
            return Ok(turned);
        }
        if self.chosen_path().try_exists()? {
            return Ok(self.direct_status());
        }
        if self.direct.path.try_exists()? {
            // Turned on by an earlier version: its choice is the saved one.
            // A saved off from 0.3.23 or earlier cannot say why it is off, so
            // it stays off too (the safe side).
            self.remember_chosen()?;
            return Ok(self.direct_status());
        }
        self.direct_set_inner(true, true).await
    }

    /// Whether a direct pass has anything to do (for the 5 s check loop to wake it).
    /// `inner` is always dropped before `runtime` is taken (N1 lock order).
    pub(crate) fn direct_needs_pass(&self) -> bool {
        let (damaged, wanted) = {
            let inner = self.direct.inner.lock().unwrap();
            let cutoff = self.direct.wall_ms().saturating_sub(7 * DAY_MS);
            (
                inner.damaged,
                inner.stored.on
                    || !inner.stored.off_sends.is_empty()
                    || inner.stored.rows.iter().any(|row| row.at_ms < cutoff),
            )
        };
        if wanted && !damaged {
            return true;
        }
        let runtime = self.direct.runtime.lock().unwrap();
        if damaged {
            return runtime.active.is_some();
        }
        runtime.active.is_some() || !runtime.events.is_empty() || !runtime.test_now_queue.is_empty()
    }

    /// Wake the direct pass when the check loop decides it has work (H1).
    pub(crate) fn direct_wake_if_needed(&self) {
        if self.direct_needs_pass() {
            self.direct.wake.notify_one();
        }
    }

    /// Stop any runner call now (node shutdown, M10). Synchronous and lock-light.
    pub(crate) fn direct_stop_all(&self) {
        self.direct_cancel_task();
        let mut runtime = self.direct.runtime.lock().unwrap();
        runtime.active = None;
        runtime.pending = None;
        runtime.ready_rx = None;
    }

    /// "Test now": one run per taking-part contact, in turn. Returns only fixed-word
    /// outcomes and counts; the host shows progress from `direct_status`.
    pub async fn direct_test_now(&self) -> Value {
        let _guard = self.direct.pass_lock.lock().await;
        let unavailable = json!({"outcome": "unavailable", "queued": 0, "skipped_limit": 0});
        let snap = self.check_pairs_snapshot();
        if !snap.on || snap.damaged {
            return unavailable;
        }
        let wall_now = self.direct_wall_ms();
        let today = super::check::day_string(wall_now, snap.utc_offset_secs);
        let (runner_present, error_disabled, facts_now, active_any) = {
            let runtime = self.direct.runtime.lock().unwrap();
            (
                runtime.runner.is_some(),
                runtime.error_disabled,
                runtime.facts,
                runtime.active.is_some(),
            )
        };
        if !runner_present || error_disabled {
            return unavailable;
        }
        {
            let inner = self.direct.inner.lock().unwrap();
            if inner.damaged || !inner.stored.on {
                return unavailable;
            }
        }
        if facts_now.is_none_or(|f| f.block().is_some()) {
            return json!({"outcome": "waiting", "queued": 0, "skipped_limit": 0});
        }
        self.direct_drop_waiting_queue(wall_now);
        let mut queued = 0usize;
        let mut skipped_limit = 0usize;
        let mut fresh: Vec<NodeId> = Vec::new();
        for (contact, pair_snap) in &snap.pairs {
            if !pair_snap.taking_part {
                continue;
            }
            if self.direct_eligible(contact, &snap).is_none() {
                continue;
            }
            if self.direct_limits_block(contact, &today, wall_now) {
                skipped_limit += 1;
                continue;
            }
            fresh.push(*contact);
        }
        {
            let mut runtime = self.direct.runtime.lock().unwrap();
            for contact in fresh {
                if !runtime.test_now_queue.contains(&contact) {
                    runtime.test_now_queue.push_back(contact);
                    queued += 1;
                }
            }
        }
        let outcome = if queued == 0 && skipped_limit > 0 {
            "limit"
        } else if queued == 0 {
            "none"
        } else if active_any {
            "running"
        } else {
            "started"
        };
        self.direct_pass_inner().await;
        json!({"outcome": outcome, "queued": queued, "skipped_limit": skipped_limit})
    }

    /// The status for the settings row and the "What is sent" page. Fixed words and
    /// local contact ids only (never sent anywhere, as with the delivery-check
    /// status); no key, address or raw operator name can appear here.
    pub fn direct_status(&self) -> Value {
        let snap = self.check_pairs_snapshot();
        let (on_stored, damaged, runs_today, taking, mut last, summary, limit, refused) = {
            let inner = self.direct.inner.lock().unwrap();
            let wall_now = self.direct_wall_ms();
            let today = super::check::day_string(wall_now, snap.utc_offset_secs);
            let runs_today = if inner.stored.phone_day == today {
                inner.stored.phone_runs_today
            } else {
                0
            };
            let taking: Vec<NodeId> = inner
                .stored
                .pairs
                .iter()
                .filter(|(id, pair)| {
                    pair.paired()
                        && snap
                            .pairs
                            .get(*id)
                            .is_some_and(|pair_snap| pair_snap.taking_part)
                })
                .map(|(id, _)| *id)
                .collect();
            let last = inner.stored.rows.last().map(|row| {
                (
                    row.run.clone(),
                    json!({
                        "result": row.result,
                        "day": row.day,
                        "at": super::check::secs_on(&row.day, row.at_ms, snap.utc_offset_secs),
                        "at_ms": row.at_ms,
                        "peer": row.peer,
                        "role": row.role,
                        "connect_ms": row.connect_ms,
                        "direct_ms": row.direct_ms,
                        "rtt_relay_ms": row.rtt_relay_ms,
                        "rtt_direct_ms": row.rtt_direct_ms,
                        "dropped_back": row.dropped_back,
                    }),
                )
            });
            let summary = direct_summary(
                &inner.stored.rows,
                self.direct_wall_ms(),
                snap.utc_offset_secs,
            );
            let held = self.direct.held(wall_now);
            let limit = inner.stored.own_limit(&taking, &today, wall_now, &held);
            // Also named while others can still be tested.
            let refused = held
                .iter()
                .filter(|(peer, _)| taking.contains(peer))
                .map(|(peer, left)| (*left, *peer))
                .min();
            (
                inner.stored.on,
                inner.damaged,
                runs_today,
                taking,
                last,
                summary,
                limit,
                refused,
            )
        };
        let (runner_present, error_disabled, facts_now, running, active, next, runner) = {
            let runtime = self.direct.runtime.lock().unwrap();
            if let Some((run, value)) = last.as_mut()
                && let Some((ready_run, ms)) = &runtime.last_ready
                && ready_run == run
            {
                value["ready_ms"] = json!(ms);
            }
            (
                runtime.runner.is_some(),
                runtime.error_disabled,
                runtime.facts,
                runtime.active.is_some(),
                runtime.active.clone(),
                runtime.test_now_queue.iter().copied().collect::<Vec<_>>(),
                runtime.runner.clone(),
            )
        };
        let run = active
            .map(|active| self.direct_run_status(&active, runner.as_ref()))
            .unwrap_or(Value::Null);
        let available = runner_present && !damaged && !error_disabled;
        let (state, reason): (&'static str, Option<&'static str>) = if damaged {
            ("damaged", None)
        } else if error_disabled {
            ("error_disabled", None)
        } else if !runner_present {
            ("unavailable", Some("runner"))
        } else if !on_stored {
            ("off", None)
        } else if !snap.on {
            ("waiting", Some("delivery_off"))
        } else if running {
            ("running", None)
        } else {
            match facts_now {
                None => ("waiting", Some("no_facts")),
                Some(facts) => match facts.block() {
                    None => ("ready", None),
                    Some(NetworkBlock::Vpn) => ("waiting", Some("vpn")),
                    Some(NetworkBlock::Roaming) => ("waiting", Some("roaming")),
                    Some(NetworkBlock::Captive) => ("waiting", Some("captive")),
                    Some(NetworkBlock::NotValidated) => ("waiting", Some("not_validated")),
                    Some(NetworkBlock::InternetChat) => ("waiting", Some("internet_chat")),
                },
            }
        };
        json!({
            "available": available,
            "on": on_stored && !damaged,
            "damaged": damaged,
            "runner": runner_present,
            "error_disabled": error_disabled,
            "state": state,
            "reason": reason,
            "delivery_on": snap.on,
            "taking_part": taking,
            "runs_today": runs_today,
            "limit": limit,
            "refused_by": refused.map(|(_, peer)| peer),
            "refused_seconds": refused.map(|(left, _)| left.div_ceil(1000)),
            "last": last.map_or(Value::Null, |(_, value)| value),
            "run": run,
            "next": next,
            "summary": summary,
        })
    }

    /// The running test for the screen: who, which side, which step and since
    /// when. A panicking runner gives no progress, never a dead bridge.
    fn direct_run_status(
        &self,
        active: &ActiveRun,
        runner: Option<&Arc<dyn DirectRunner>>,
    ) -> Value {
        let wall_now = self.direct_wall_ms();
        let waiting_for_ready = active.phase == DirectPhase::Asking
            || (active.phase == DirectPhase::Answering && !active.ready_sent);
        let progress = runner.filter(|_| !waiting_for_ready).and_then(|runner| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runner.progress(&active.run)
            }))
            .ok()
            .flatten()
        });
        let (stage, since, connect_ms) = match progress {
            _ if waiting_for_ready => ("asking", active.phase_wall_ms, None),
            Some(progress) => (
                match progress.stage {
                    DirectStage::Connecting => "connecting",
                    DirectStage::Trying => "trying",
                    DirectStage::DirectNow => "direct_now",
                },
                match progress.stage {
                    // The other phone's runner starts its clock when it accepts, before
                    // the step "finding each other" begins.
                    DirectStage::Connecting => wall_now
                        .saturating_sub(progress.for_ms)
                        .max(active.phase_wall_ms),
                    _ => wall_now.saturating_sub(progress.for_ms),
                },
                progress.connect_ms,
            ),
            None => ("connecting", active.phase_wall_ms, None),
        };
        json!({
            "peer": active.peer,
            "role": active.role,
            "stage": stage,
            "stage_since_ms": since,
            "ready_ms": active.ready_ms,
            "connect_ms": connect_ms,
        })
    }
}

impl super::Node {
    /// Direct-check status for the host (iroh trial (D-97); step 3 connects it).
    pub fn direct_status(&self) -> Value {
        self.state.direct_status()
    }

    /// Turn the direct trial on for a person who never chose (D-122).
    pub async fn direct_default_on(&self) -> Result<Value> {
        self.state.direct_default_on().await
    }

    /// Switch the direct trial on or off (iroh trial (D-97)).
    pub async fn direct_set(&self, on: bool) -> Result<Value> {
        self.state.direct_set(on).await
    }

    /// Queue one direct run per taking-part contact (iroh trial (D-97)).
    pub async fn direct_test_now(&self) -> Value {
        self.state.direct_test_now().await
    }

    /// Install the direct runner, or remove it (iroh trial (D-97)). None hides the
    /// switch and stops any run at the next pass.
    pub fn direct_set_runner(&self, runner: Option<Arc<dyn DirectRunner>>) {
        self.state.direct_set_runner(runner);
    }

    /// Set the host's current network facts, or clear them with `None`
    /// (iroh trial (D-97), C3).
    pub fn direct_set_network_facts(&self, facts: impl Into<Option<DirectNetworkFacts>>) {
        self.state.direct_set_network_facts(facts);
    }
}

#[cfg(test)]
#[path = "direct_check_tests.rs"]
mod tests;
