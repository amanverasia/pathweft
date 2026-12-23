use super::*;
use crate::groups::{Operation, group_batches};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

/// The spacing between two answers (and between two announcements) for one peer and group.
pub(super) const EXCHANGE_INTERVAL_MS: u64 = 10_000;

// Same bounded duplicate window as the router. Each row carries three IDs as JSON strings.
const RECEIPT_BYTES: usize = pathweft_core::SEEN_CAPACITY * (64 + 2 * 36 + 16) + 256;

const RECEIPTS_VERSION: u8 = 1;
const SCOPED_RECEIPTS_VERSION: u8 = 2;

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum ReceiptWire {
    Personal(NodeId, Uuid, Uuid),
    Scoped(String),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "ReceiptWire", into = "ReceiptWire")]
struct Receipt {
    peer: NodeId,
    envelope: Uuid,
    id: Uuid,
    scope: Option<NodeId>,
}

impl TryFrom<ReceiptWire> for Receipt {
    type Error = anyhow::Error;
    fn try_from(wire: ReceiptWire) -> Result<Self> {
        let (peer, envelope, id, scope) = match wire {
            ReceiptWire::Personal(peer, envelope, id) => (peer, envelope, id, None),
            ReceiptWire::Scoped(encoded) => {
                // Peer ID, envelope ID, message ID, and group ID, in that order. This takes
                // less space than the old JSON tuple even with the additional group ID.
                let mut bytes = [0; 96];
                ensure!(
                    encoded.len() == 128
                        && URL_SAFE_NO_PAD.decode_slice(encoded, &mut bytes)? == bytes.len(),
                    "invalid scoped receipt size"
                );
                (
                    hex::encode(&bytes[..32]).parse()?,
                    Uuid::from_slice(&bytes[32..48])?,
                    Uuid::from_slice(&bytes[48..64])?,
                    Some(hex::encode(&bytes[64..]).parse()?),
                )
            }
        };
        Ok(Self {
            peer,
            envelope,
            id,
            scope,
        })
    }
}

impl From<Receipt> for ReceiptWire {
    fn from(receipt: Receipt) -> Self {
        let Receipt {
            peer,
            envelope,
            id,
            scope,
        } = receipt;
        let Some(group) = scope else {
            return Self::Personal(peer, envelope, id);
        };
        let mut bytes = [0; 96];
        bytes[..32].copy_from_slice(peer.as_bytes());
        bytes[32..48].copy_from_slice(envelope.as_bytes());
        bytes[48..64].copy_from_slice(id.as_bytes());
        bytes[64..].copy_from_slice(group.as_bytes());
        Self::Scoped(URL_SAFE_NO_PAD.encode(bytes))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipts {
    version: u8,
    owner: NodeId,
    entries: VecDeque<Receipt>,
}

impl Receipts {
    /// Add a receipt. At the total bound the oldest entry of the peer holding the most entries
    /// goes, so one peer's flood replaces its own entries before another peer's.
    fn push(&mut self, receipt: Receipt) {
        if self.entries.len() >= pathweft_core::SEEN_CAPACITY {
            let mut counts: HashMap<NodeId, usize> = HashMap::new();
            for entry in &self.entries {
                *counts.entry(entry.peer).or_default() += 1;
            }
            *counts.entry(receipt.peer).or_default() += 1;
            // Ties go to the peer whose entry is oldest, so the order stays first in, first out.
            let largest = counts.values().copied().max().unwrap_or_default();
            let index = self
                .entries
                .iter()
                .position(|entry| counts[&entry.peer] == largest)
                .unwrap_or(0);
            self.entries.remove(index);
        }
        self.entries.push_back(receipt);
        self.version = self.current_version();
    }

    fn current_version(&self) -> u8 {
        if self.entries.iter().any(|entry| entry.scope.is_some()) {
            SCOPED_RECEIPTS_VERSION
        } else {
            RECEIPTS_VERSION
        }
    }
}

pub(super) struct Network {
    exchanges: Mutex<HashMap<(NodeId, NodeId), Exchange>>,
    peers: Mutex<HashSet<NodeId>>,
    wake: Notify,
    /// Wake the owed-copy worker before its next tick: an intake has just owed a removed contact
    /// their removal (E-70, D-65).
    owed_wake: Notify,
    /// Wake anonymous adapter links when their neighbour might now share a group.
    pub(super) membership_updates: Notify,
    pub(super) sent: AtomicU64,
    pub(super) received: AtomicU64,
    pub(super) have_sent: AtomicU64,
    /// 5B: summaries placed in the one-shot internet queue, and batch receipts sent back
    /// through the internet endpoint (counts only, no identifiers).
    pub(super) internet_have_sent: AtomicU64,
    pub(super) internet_receipts_sent: AtomicU64,
    /// 5B-2: internet summary starts that announced, and those skipped by the saved pacing.
    pub(super) internet_starts: AtomicU64,
    pub(super) internet_starts_paced: AtomicU64,
    /// 5B-2: summaries not queued because the pair's hourly cap was full.
    pub(super) internet_capped: AtomicU64,
    /// Proof-only dials the exchange job has run.
    #[cfg(test)]
    pub(super) proof_dials: AtomicU64,
    /// Every capability proof that went out on a link, as (group, peer, the link's binding), so
    /// a test can count the successful offers for one pair on one fresh link.
    #[cfg(test)]
    pub(super) proof_offers: Mutex<Vec<(NodeId, NodeId, pathweft_core::link::LinkBinding)>>,
    have_received: AtomicU64,
    /// `have_received` is counted before the async lookup can queue an answer.
    #[cfg(test)]
    have_processed: AtomicU64,
    /// Readiness requests answered with an ack (a test reads it).
    #[cfg(test)]
    pub(super) acks_requested: AtomicU64,
    dropped: Mutex<std::collections::BTreeMap<String, u64>>,
    /// Fingerprints of the answers already completed for a peer and group. They outlive the
    /// exchange row, which the worker drops when it is idle, so an unchanged summary that comes
    /// back after the spacing is still recognised.
    completed: Mutex<HashMap<(NodeId, NodeId), Completed>>,
    /// Equal/announced membership evidence since the last readiness. Kept outside the transient
    /// Exchange row so an idle worker row dropping does not forget that the exchange happened.
    ready_evidence: Mutex<HashMap<(NodeId, NodeId), ReadyEvidence>>,
    /// When a scoped receipt request from a peer for a group may be answered again.
    receipt_answers: Mutex<HashMap<(NodeId, NodeId), Instant>>,
    hello_answers: Mutex<HashMap<(NodeId, NodeId), Instant>>,
    /// Milliseconds between answers. Tests shorten it.
    interval_ms: AtomicU64,
    /// Tests only: hold membership quiescence closed so a test can observe catch-up waiting.
    #[cfg(test)]
    hold_quiescence: AtomicBool,
    /// Tests only: the same for one member, while the others stay ready.
    #[cfg(test)]
    hold_quiescence_for: Mutex<Option<NodeId>>,
    /// Tests only: keep automatic catch-up readiness announcements out of a live-path test.
    #[cfg(test)]
    suppress_catchup_announce: AtomicBool,
    /// Tests only: hold every automatic summary of this node, so a test can keep a peer silent
    /// while it takes in events.
    #[cfg(test)]
    hold_announces: AtomicBool,
    /// The worker can have taken a summary out of the queue but not sent it yet.
    #[cfg(test)]
    driving_exchanges: AtomicBool,
    receipt_path: PathBuf,
    receipts: Arc<Mutex<Receipts>>,
    // Orders the receipt file writes, which run off the executor.
    receipt_writer: Arc<tokio::sync::Mutex<()>>,
}

/// Unknown page cursors used only by catch-up readiness announcements and their equal-log
/// acknowledgement. `answer` already treats an unknown cursor as "from the start", so an older
/// peer handles the request normally; receivers that know the marker answer an equal summary
/// once with the acknowledgement marker so the requester gets the supplier's own evidence.
const MEMBERSHIP_REQUEST: [u8; 32] = [0x52; 32];
const MEMBERSHIP_ACK: [u8; 32] = [0x41; 32];

/// Whether a summary's page cursor is a session readiness request or acknowledgement.
pub(super) fn readiness_cursor(cursor: &[u8; 32]) -> bool {
    *cursor == MEMBERSHIP_REQUEST || *cursor == MEMBERSHIP_ACK
}

#[derive(Clone, Copy, Default)]
struct ReadyEvidence {
    /// The peer's last summary matched this node's exactly.
    equal: bool,
    requests: ReadinessPace,
    acks: ReadinessPace,
}

/// A peer accepts only 64 membership summaries per group per hour. While
/// waiting for the same exchange, allow eight fast attempts, then earn one
/// back every three minutes. Even with a full burst, each kind can
/// queue at most 27 in a rolling hour. Keep acknowledgements independent
/// so unanswered requests cannot prevent us answering the other member.
#[derive(Clone, Copy, Default)]
struct ReadinessPace {
    last: Option<Instant>,
    /// When all spent attempts will have been replenished.
    full_at: Option<Instant>,
}

impl ReadinessPace {
    fn take(&mut self, now: Instant, spacing: Duration) -> bool {
        const REFILL: Duration = Duration::from_secs(3 * 60);
        const BURST: u32 = 8;
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < spacing)
        {
            return false;
        }
        let full_at = self.full_at.unwrap_or(now).max(now) + REFILL;
        if full_at > now + REFILL * BURST {
            return false;
        }
        self.last = Some(now);
        self.full_at = Some(full_at);
        true
    }
}

#[derive(Default)]
struct Exchange {
    next_answer: Option<Instant>,
    next_announce: Option<Instant>,
    summary: Option<Payload>,
    announce: bool,
    /// A catch-up readiness announcement: send our summary without moving the event-answer
    /// pacing or being held behind it.
    membership_announce: bool,
    /// Answer an equal readiness announcement with our own summary carrying the ack cursor.
    membership_ack: bool,
    /// Dial this peer's route and put this node's capability proof on the link, and send nothing
    /// else (no summary, no ratchet traffic). Paced by whoever sets it.
    proof_dial: bool,
    /// The last event of the last batch this peer sent. The next summary carries it as the page
    /// cursor, so the peer's next answer continues behind it even when the page held only events
    /// this node already had.
    cursor: [u8; 32],
    /// Events of an answer that were queued when the rest failed, with the envelope of the copy
    /// that carries them. The next attempt does not queue them a second time, unless that copy
    /// is gone from the outbox (cancelled, expired or finished) by then.
    queued: HashMap<String, Uuid>,
}

/// What this node answered for one peer and group: the fingerprints (a SHA-256 of the peer's
/// summary, page cursor included, and this node's own summary) of the answers that were fully
/// queued, while this node's log stayed as `local`. A summary that matches one is not answered
/// again, so a peer that repeats itself cannot make the node queue the same events over and over.
/// A new session with the peer, or a change of the log, clears it. It holds at most `BATCH_LIMIT`
/// fingerprints, the number of summaries one peer may send per group and hour.
struct Completed {
    local: (u16, [u8; 32]),
    seen: VecDeque<[u8; 32]>,
}

fn local_id(summary: &Payload) -> Option<(u16, [u8; 32])> {
    match summary {
        Payload::GroupHave { count, digest, .. } => Some((*count, *digest)),
        _ => None,
    }
}

pub(super) fn group_id(payload: &Payload) -> Option<NodeId> {
    match payload {
        Payload::GroupEvents { group_id, .. } | Payload::GroupHave { group_id, .. } => {
            Some(*group_id)
        }
        _ => None,
    }
}

/// How many receipts the node has saved, without keeping them. Read only: a missing file is none
/// and creates nothing. A file that cannot be read is an error, so a public relay does not start
/// over state it cannot see.
pub(super) fn saved_receipts(control: &Path) -> Result<usize> {
    #[derive(Deserialize)]
    struct Count {
        #[serde(default)]
        entries: Vec<serde::de::IgnoredAny>,
    }
    let path = storage::state_path(control, ".group-receipts")?;
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    }
    Ok(storage::read_private_json::<Count>(&path, RECEIPT_BYTES)?
        .map_or(0, |count| count.entries.len()))
}

fn fingerprint(summary: &Payload, local: &Payload) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(summary).unwrap_or_default());
    hash.update(serde_json::to_vec(local).unwrap_or_default());
    hash.finalize().into()
}

#[derive(Deserialize)]
struct Publication {
    recipients: Vec<NodeId>,
    /// Members this change removes (they are also in `recipients`).
    #[serde(default)]
    removed: Vec<NodeId>,
    payload: Payload,
    /// The published event IDs (hex), for clearing the owed marks.
    events: Vec<String>,
}

/// The group and the members that a group operation's result is about to remove, if it
/// publishes anything.
pub(super) fn removed_by(value: &Value) -> Option<(NodeId, Vec<NodeId>, Payload)> {
    let publication: Publication = serde_json::from_value(value.get("publish")?.clone()).ok()?;
    Some((
        group_id(&publication.payload)?,
        publication.removed,
        publication.payload,
    ))
}

/// The removal event ID when this payload is exactly one event, and that event removes `peer`.
/// Only then may the copy be a removal notice: `removal_holds` reads one event.
fn removal_of(payload: &Payload, peer: NodeId) -> Option<[u8; 32]> {
    let Payload::GroupEvents { events, .. } = payload else {
        return None;
    };
    let [wire] = events.as_slice() else {
        return None;
    };
    let event = pathweft_core::group::Event::decode(&URL_SAFE_NO_PAD.decode(wire).ok()?).ok()?;
    matches!(event.body(), pathweft_core::group::EventBody::Remove(target) if *target == peer)
        .then(|| event.id())
}

#[derive(Default, Deserialize)]
struct Intake {
    drop: Option<String>,
    #[serde(default)]
    drops: Vec<String>,
    #[serde(default)]
    receipt: bool,
    #[serde(default)]
    announce: bool,
    /// The ID (hex) of the last event of the batch, for the page cursor.
    last: Option<String>,
    /// Removed members this batch's removals are now owed to (E-70, D-65).
    #[serde(default)]
    pass_on: Vec<NodeId>,
    #[serde(default)]
    returned: Vec<NodeId>,
}

/// What became of a group payload from a contact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Taken {
    /// Taken in, or dropped for good; `true` when a receipt is due for it.
    Done(bool),
    /// A batch of events refused by an hourly limit for its sender or for the group's senders (a
    /// long catch-up): nothing of it was kept, and the same batch is taken in once the limit allows
    /// it. A forward-secret copy must then not use up its key, because the sender resends that same
    /// sealed copy until it is receipted (E-43), and no resend could be read again (E-65).
    Later,
}

impl Taken {
    pub(super) fn receipt(self) -> bool {
        self == Taken::Done(true)
    }
}

#[derive(Deserialize)]
struct OwedRow {
    removal: bool,
    id: String,
    wire: String,
}

#[derive(Deserialize)]
struct Owed {
    peers: std::collections::BTreeMap<NodeId, Vec<OwedRow>>,
}

#[derive(Deserialize)]
struct Answer {
    drop: Option<String>,
    #[serde(default)]
    equal: bool,
    #[serde(default)]
    events: Vec<String>,
    /// The answer events that remove this peer, in the same order as `events`.
    #[serde(default)]
    removal: Vec<String>,
    have: Option<Payload>,
    local: Option<Payload>,
}

impl Network {
    /// A public relay keeps no group state, so it does no file work here: no temporary file is
    /// discarded and the receipts file is neither read nor created. A relay never starts over a
    /// non-empty receipts file (`saved_receipts` counts it), so what it would read is empty.
    pub(super) fn open(control: &Path, owner: NodeId, public_relay: bool) -> Result<Self> {
        let receipt_path = storage::state_path(control, ".group-receipts")?;
        // A missing file is a fresh node: look nowhere else (like the block list), so a control
        // path whose folder does not exist yet still opens.
        let missing = public_relay
            || matches!(
                std::fs::symlink_metadata(&receipt_path),
                Err(ref error) if error.kind() == std::io::ErrorKind::NotFound
            );
        if !public_relay {
            storage::discard_private_temporary(&receipt_path, owner, RECEIPT_BYTES)?;
        }
        let receipts = if missing {
            None
        } else {
            storage::read_private_json::<Receipts>(&receipt_path, RECEIPT_BYTES)?
        }
        .unwrap_or_else(|| Receipts {
            version: RECEIPTS_VERSION,
            owner,
            entries: VecDeque::new(),
        });
        ensure!(
            receipts.version == receipts.current_version()
                && receipts.owner == owner
                && receipts.entries.len() <= pathweft_core::SEEN_CAPACITY,
            "invalid group receipts"
        );
        Ok(Self {
            exchanges: Mutex::default(),
            peers: Mutex::default(),
            wake: Notify::new(),
            owed_wake: Notify::new(),
            membership_updates: Notify::new(),
            sent: AtomicU64::default(),
            received: AtomicU64::default(),
            have_sent: AtomicU64::default(),
            internet_have_sent: AtomicU64::default(),
            internet_receipts_sent: AtomicU64::default(),
            internet_starts: AtomicU64::default(),
            internet_starts_paced: AtomicU64::default(),
            internet_capped: AtomicU64::default(),
            #[cfg(test)]
            proof_dials: AtomicU64::default(),
            #[cfg(test)]
            proof_offers: Mutex::default(),
            have_received: AtomicU64::default(),
            #[cfg(test)]
            have_processed: AtomicU64::default(),
            #[cfg(test)]
            acks_requested: AtomicU64::default(),
            dropped: Mutex::default(),
            completed: Mutex::default(),
            ready_evidence: Mutex::default(),
            receipt_answers: Mutex::default(),
            hello_answers: Mutex::default(),
            interval_ms: AtomicU64::new(EXCHANGE_INTERVAL_MS),
            #[cfg(test)]
            hold_quiescence: AtomicBool::new(false),
            #[cfg(test)]
            hold_quiescence_for: Mutex::default(),
            #[cfg(test)]
            suppress_catchup_announce: AtomicBool::new(false),
            #[cfg(test)]
            hold_announces: AtomicBool::new(false),
            #[cfg(test)]
            driving_exchanges: AtomicBool::new(false),
            receipt_path,
            receipts: Arc::new(Mutex::new(receipts)),
            receipt_writer: Arc::default(),
        })
    }

    pub(super) fn status(&self) -> Value {
        json!({
            "sent":self.sent.load(Ordering::Relaxed),
            "received":self.received.load(Ordering::Relaxed),
            "summaries_sent":self.have_sent.load(Ordering::Relaxed),
            "summaries_received":self.have_received.load(Ordering::Relaxed),
            "internet_summaries_sent":self.internet_have_sent.load(Ordering::Relaxed),
            "internet_receipts_sent":self.internet_receipts_sent.load(Ordering::Relaxed),
            "internet_starts":self.internet_starts.load(Ordering::Relaxed),
            "internet_starts_paced":self.internet_starts_paced.load(Ordering::Relaxed),
            "internet_capped":self.internet_capped.load(Ordering::Relaxed),
            "dropped":*self.dropped.lock().unwrap()
        })
    }

    pub(super) fn drop(&self, reason: &str) {
        *self
            .dropped
            .lock()
            .unwrap()
            .entry(reason.into())
            .or_default() += 1;
    }

    #[cfg(test)]
    pub(super) async fn remember_receipt(
        &self,
        peer: NodeId,
        envelope: Uuid,
        id: Uuid,
    ) -> Result<()> {
        self.remember_receipt_in_scope(peer, envelope, id, None)
            .await
    }

    /// Keep a receipt, saved before it returns. The file write runs on a blocking thread and holds
    /// no lock the executor needs; writers go one at a time.
    pub(super) async fn remember_receipt_in_scope(
        &self,
        peer: NodeId,
        envelope: Uuid,
        id: Uuid,
        scope: Option<NodeId>,
    ) -> Result<()> {
        let writer = self.receipt_writer.clone().lock_owned().await;
        let next = {
            let receipts = self.receipts.lock().unwrap();
            if receipts
                .entries
                .iter()
                .any(|row| (row.peer, row.envelope, row.scope) == (peer, envelope, scope))
            {
                return Ok(());
            }
            let mut next = receipts.clone();
            next.push(Receipt {
                peer,
                envelope,
                id,
                scope,
            });
            next
        };
        let path = self.receipt_path.clone();
        let bytes = serde_json::to_vec(&next)?;
        let receipts = self.receipts.clone();
        tokio::task::spawn_blocking(move || {
            // The blocking write can outlive an aborted receive. Keep the writer lock until
            // both the file and in-memory cache have been updated.
            let _writer = writer;
            storage::write_private_state(&path, next.owner, &bytes, RECEIPT_BYTES)?;
            *receipts.lock().unwrap() = next;
            Ok(())
        })
        .await?
    }

    /// The owner forgot a group: its answer and page state goes with it, so a later group with the
    /// same ID starts fresh.
    /// A scope ended for one peer: its exchange row and answer fingerprints go.
    pub(super) fn forget_peer_group(&self, peer: NodeId, group: NodeId) {
        self.exchanges.lock().unwrap().remove(&(peer, group));
        self.completed.lock().unwrap().remove(&(peer, group));
        self.ready_evidence.lock().unwrap().remove(&(peer, group));
        self.receipt_answers.lock().unwrap().remove(&(peer, group));
        self.hello_answers.lock().unwrap().remove(&(peer, group));
    }

    /// May a scoped receipt request from `peer` for `group` be answered now? One answer per peer
    /// and group in each spacing between answers (the existing 10 seconds), however many fresh
    /// envelope IDs the requests carry. The map holds at most one row per member of each group.
    pub(super) fn receipt_answer_due(&self, peer: NodeId, group: NodeId) -> bool {
        self.answer_due(&self.receipt_answers, peer, group)
    }

    pub(super) fn hello_answer_due(&self, peer: NodeId, group: NodeId) -> bool {
        self.answer_due(&self.hello_answers, peer, group)
    }

    pub(super) fn hello_answer_at(&self, peer: NodeId, group: NodeId) -> Instant {
        self.hello_answers
            .lock()
            .unwrap()
            .get(&(peer, group))
            .copied()
            .unwrap_or_else(Instant::now)
    }

    fn answer_due(
        &self,
        answers: &Mutex<HashMap<(NodeId, NodeId), Instant>>,
        peer: NodeId,
        group: NodeId,
    ) -> bool {
        let now = Instant::now();
        let mut answers = answers.lock().unwrap();
        if answers.get(&(peer, group)).is_some_and(|next| now < *next) {
            return false;
        }
        answers.insert((peer, group), now + self.interval());
        true
    }

    /// May group-message catch-up start for this pair and group? Only after a completed or equal
    /// membership exchange with that supplier since the last readiness, with no pending summary
    /// or queued answer work (§4.2: membership first, messages second).
    pub(super) fn exchange_quiescent(
        &self,
        peer: NodeId,
        group: NodeId,
        membership_complete: bool,
    ) -> bool {
        #[cfg(test)]
        if self.hold_quiescence.load(Ordering::Relaxed)
            || *self.hold_quiescence_for.lock().unwrap() == Some(peer)
        {
            return false;
        }
        self.membership_ready(peer, group, membership_complete)
    }

    fn membership_ready(&self, peer: NodeId, group: NodeId, _membership_complete: bool) -> bool {
        {
            let exchanges = self.exchanges.lock().unwrap();
            if let Some(exchange) = exchanges.get(&(peer, group))
                && (exchange.summary.is_some()
                    || !exchange.queued.is_empty()
                    || exchange.announce
                    || exchange.membership_announce)
            {
                return false;
            }
        }
        let evidence = self
            .ready_evidence
            .lock()
            .unwrap()
            .get(&(peer, group))
            .copied()
            .unwrap_or_default();
        if evidence.equal {
            return true;
        }
        if self
            .completed
            .lock()
            .unwrap()
            .get(&(peer, group))
            .is_some_and(|completed| !completed.seen.is_empty())
        {
            return true;
        }
        false
    }

    /// A supplier became ready again: membership evidence from before this readiness no longer
    /// counts; the catch-up driver must announce and wait for a fresh exchange.
    pub(super) fn readiness_reset(&self, peer: NodeId, group: NodeId) {
        self.completed.lock().unwrap().remove(&(peer, group));
        self.ready_evidence.lock().unwrap().remove(&(peer, group));
    }

    /// Ask for a readiness summary. Coalesce pending work and pace retries
    /// while we wait for the peer's membership evidence.
    pub(super) fn announce_membership(&self, peer: NodeId, group: NodeId) {
        #[cfg(test)]
        if self.suppress_catchup_announce.load(Ordering::Relaxed)
            || self.hold_announces.load(Ordering::Relaxed)
        {
            return;
        }
        let mut exchanges = self.exchanges.lock().unwrap();
        if exchanges
            .get(&(peer, group))
            .is_some_and(|job| job.membership_announce || job.membership_ack)
        {
            return;
        }
        {
            let mut evidence = self.ready_evidence.lock().unwrap();
            let row = evidence.entry((peer, group)).or_default();
            if row.equal
                || !row
                    .requests
                    .take(Instant::now(), self.membership_retry_interval())
            {
                return;
            }
        }
        exchanges
            .entry((peer, group))
            .or_default()
            .membership_announce = true;
        drop(exchanges);
        self.wake.notify_one();
    }

    /// Record the match and, only for a readiness request, queue our own
    /// summary with the ack cursor. Coalesced jobs cost no further attempts.
    fn membership_equal(&self, peer: NodeId, group: NodeId, request: bool, keep_announce: bool) {
        let mut exchanges = self.exchanges.lock().unwrap();
        let mut evidence = self.ready_evidence.lock().unwrap();
        let row = evidence.entry((peer, group)).or_default();
        row.equal = true;
        if let Some(exchange) = exchanges.get_mut(&(peer, group)) {
            exchange.summary = None;
            if !keep_announce {
                exchange.announce = false;
            }
            exchange.membership_announce = false;
            exchange.cursor = [0; 32];
            if exchange.membership_ack {
                return;
            }
        }
        if request
            && row
                .acks
                .take(Instant::now(), self.membership_retry_interval())
        {
            exchanges.entry((peer, group)).or_default().membership_ack = true;
            #[cfg(test)]
            self.acks_requested.fetch_add(1, Ordering::Relaxed);
            self.wake.notify_one();
        }
    }

    /// Membership evidence changed for `group`: previous equal/completed answers no longer speak
    /// for the new log, so catch-up waits for a fresh exchange.
    pub(super) fn membership_changed(&self, group: NodeId) {
        self.completed
            .lock()
            .unwrap()
            .retain(|&(_, completed_group), _| completed_group != group);
        self.ready_evidence
            .lock()
            .unwrap()
            .retain(|&(_, evidence_group), _| evidence_group != group);
        self.membership_updates.notify_waiters();
    }

    pub(super) fn forget_group(&self, group: NodeId) {
        self.exchanges
            .lock()
            .unwrap()
            .retain(|&(_, exchange_group), _| exchange_group != group);
        self.completed
            .lock()
            .unwrap()
            .retain(|&(_, completed_group), _| completed_group != group);
        self.ready_evidence
            .lock()
            .unwrap()
            .retain(|&(_, evidence_group), _| evidence_group != group);
        self.receipt_answers
            .lock()
            .unwrap()
            .retain(|&(_, answered_group), _| answered_group != group);
        self.hello_answers
            .lock()
            .unwrap()
            .retain(|&(_, answered_group), _| answered_group != group);
    }

    /// Delete the saved receipts. Receipts are not kept per group, so this is for a node that
    /// holds no group any more: they would answer nothing and only keep a former group node from
    /// becoming a public relay. The file write order matches `remember_receipt`.
    pub(super) async fn clear_receipts(&self) -> Result<()> {
        let writer = self.receipt_writer.clone().lock_owned().await;
        let path = self.receipt_path.clone();
        let receipts = self.receipts.clone();
        let owner = receipts.lock().unwrap().owner;
        tokio::task::spawn_blocking(move || {
            let _writer = writer;
            storage::remove_private_state(&path, owner, RECEIPT_BYTES)?;
            let mut receipts = receipts.lock().unwrap();
            receipts.entries.clear();
            receipts.version = RECEIPTS_VERSION;
            Ok(())
        })
        .await?
    }

    pub(super) async fn drain_receipt_writes(&self) {
        let _drained = self.receipt_writer.lock().await;
    }

    /// Stand in for a receipt write that is still running, so a test can check that shutdown
    /// waits for it.
    #[cfg(test)]
    pub(super) async fn hold_receipt_writes(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.receipt_writer.clone().lock_owned().await
    }

    pub(super) fn receipt_for_envelope(&self, peer: NodeId, envelope: Uuid) -> Option<Uuid> {
        self.receipt_for_scope(peer, envelope, None)
    }

    pub(super) fn receipt_for_scope(
        &self,
        peer: NodeId,
        envelope: Uuid,
        scope: Option<NodeId>,
    ) -> Option<Uuid> {
        self.receipts
            .lock()
            .unwrap()
            .entries
            .iter()
            .find_map(|row| {
                ((row.peer, row.envelope, row.scope) == (peer, envelope, scope)).then_some(row.id)
            })
    }

    #[cfg(test)]
    pub(super) fn pending_summary(&self, peer: NodeId, group: NodeId) -> bool {
        self.exchanges
            .lock()
            .unwrap()
            .get(&(peer, group))
            .is_some_and(|exchange| exchange.summary.is_some())
    }

    #[cfg(test)]
    pub(super) fn queued_count(&self, peer: NodeId, group: NodeId) -> usize {
        self.exchanges
            .lock()
            .unwrap()
            .get(&(peer, group))
            .map_or(0, |exchange| exchange.queued.len())
    }

    #[cfg(test)]
    pub(super) fn answered(&self, peer: NodeId, group: NodeId) -> bool {
        self.completed
            .lock()
            .unwrap()
            .get(&(peer, group))
            .is_some_and(|completed| !completed.seen.is_empty())
    }

    #[cfg(test)]
    pub(super) fn has_exchange(&self, peer: NodeId, group: NodeId) -> bool {
        self.exchanges.lock().unwrap().contains_key(&(peer, group))
    }

    #[cfg(test)]
    pub(super) fn completed_len(&self, peer: NodeId, group: NodeId) -> usize {
        self.completed
            .lock()
            .unwrap()
            .get(&(peer, group))
            .map_or(0, |completed| completed.seen.len())
    }

    #[cfg(test)]
    pub(super) fn exchange_cursor(&self, peer: NodeId, group: NodeId) -> [u8; 32] {
        self.exchanges
            .lock()
            .unwrap()
            .get(&(peer, group))
            .map_or([0; 32], |exchange| exchange.cursor)
    }

    #[cfg(test)]
    pub(super) fn set_interval_ms(&self, ms: u64) {
        self.interval_ms.store(ms, Ordering::Relaxed);
        for exchange in self.exchanges.lock().unwrap().values_mut() {
            if exchange.next_answer.is_some() {
                exchange.next_answer = Some(Instant::now());
            }
            if exchange.next_announce.is_some() {
                exchange.next_announce = Some(Instant::now());
            }
        }
        self.wake.notify_one();
    }

    #[cfg(test)]
    pub(super) fn hold_quiescence_test(&self, hold: bool) {
        self.hold_quiescence.store(hold, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn hold_quiescence_for_test(&self, peer: Option<NodeId>) {
        *self.hold_quiescence_for.lock().unwrap() = peer;
    }

    #[cfg(test)]
    pub(super) fn membership_ready_test(
        &self,
        peer: NodeId,
        group: NodeId,
        membership_complete: bool,
    ) -> bool {
        self.membership_ready(peer, group, membership_complete)
    }

    #[cfg(test)]
    pub(super) fn suppress_catchup_announce_test(&self, suppress: bool) {
        self.suppress_catchup_announce
            .store(suppress, Ordering::Relaxed);
        if suppress {
            for exchange in self.exchanges.lock().unwrap().values_mut() {
                exchange.membership_announce = false;
            }
        }
    }

    /// Tests only: hold every automatic summary, dropping ones already queued. The exchange
    /// flags stay cleared while the hold is set, so no summary goes out until it is released.
    #[cfg(test)]
    pub(super) fn hold_announces_test(&self, hold: bool) {
        self.hold_announces.store(hold, Ordering::Relaxed);
        if hold {
            for exchange in self.exchanges.lock().unwrap().values_mut() {
                exchange.summary = None;
                exchange.announce = false;
                exchange.membership_announce = false;
                exchange.membership_ack = false;
            }
        }
    }

    /// Tests only: no exchange has an answer or an announcement waiting to be sent.
    #[cfg(test)]
    pub(super) fn exchanges_idle(&self) -> bool {
        self.exchanges.lock().unwrap().values().all(|exchange| {
            exchange.summary.is_none()
                && !exchange.announce
                && !exchange.membership_announce
                && !exchange.membership_ack
        })
    }

    /// Tests only: nothing is queued and no worker pass is still sending.
    #[cfg(test)]
    pub(super) fn worker_idle_test(&self) -> bool {
        self.exchanges_idle() && !self.driving_exchanges.load(Ordering::Acquire)
    }

    /// Whether automatic summaries are held (a test hook; always false in a real build).
    fn announces_held(&self) -> bool {
        #[cfg(test)]
        {
            self.hold_announces.load(Ordering::Relaxed)
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    /// Tests with several peers: the summaries sent and processed among `nets` so far. The
    /// counters are per node, so `nets` must be the whole exchange: a summary sent outside it,
    /// or one dropped on the way, keeps the two totals apart.
    #[cfg(test)]
    pub(super) fn summary_counts(nets: &[&Network]) -> (u64, u64) {
        let sent = nets
            .iter()
            .map(|net| net.have_sent.load(Ordering::Relaxed))
            .sum();
        let processed = nets
            .iter()
            .map(|net| net.have_processed.load(Ordering::Acquire))
            .sum();
        (sent, processed)
    }

    /// Tests with several peers: every summary sent among `nets` was processed, and no
    /// exchange worker of `nets` is in the middle of sending one. Queued summaries are not
    /// checked here: a held node may keep one that it will never send.
    #[cfg(test)]
    pub(super) fn summaries_settled(nets: &[&Network]) -> bool {
        let (sent, processed) = Self::summary_counts(nets);
        sent == processed
            && nets.iter().all(|net| {
                !net.driving_exchanges.load(Ordering::Acquire)
                    && net.peers.lock().unwrap().is_empty()
            })
    }

    /// Tests with just two peers: wait for both receivers to queue any
    /// answers, then check both send queues and jobs taken by the workers.
    /// The receiver's session lock still guards the final receive commit.
    #[cfg(test)]
    pub(super) fn summaries_drained_with(&self, other: &Network) -> bool {
        let caught_up = |from: &Network, to: &Network| {
            from.have_sent.load(Ordering::Relaxed) == to.have_processed.load(Ordering::Acquire)
        };
        let idle = |net: &Network| {
            let no_peers_pending = net.peers.lock().unwrap().is_empty();
            no_peers_pending
                && net.exchanges_idle()
                && !net.driving_exchanges.load(Ordering::Acquire)
        };
        caught_up(self, other) && caught_up(other, self) && idle(self) && idle(other)
    }

    fn interval(&self) -> Duration {
        Duration::from_millis(self.interval_ms.load(Ordering::Relaxed))
    }

    /// Readiness retries and duplicate acknowledgements are bounded by the exchange interval,
    /// with a short floor so test-speed intervals cannot flood the peer with summaries.
    fn membership_retry_interval(&self) -> Duration {
        self.interval().max(Duration::from_millis(100))
    }

    fn repeated(&self, peer: NodeId, group: NodeId, local: &Payload, print: [u8; 32]) -> bool {
        self.completed
            .lock()
            .unwrap()
            .get(&(peer, group))
            .is_some_and(|completed| {
                Some(completed.local) == local_id(local) && completed.seen.contains(&print)
            })
    }

    fn complete(&self, peer: NodeId, group: NodeId, local: &Payload, print: [u8; 32]) {
        let Some(id) = local_id(local) else { return };
        let mut completed = self.completed.lock().unwrap();
        let row = completed.entry((peer, group)).or_insert_with(|| Completed {
            local: id,
            seen: VecDeque::new(),
        });
        if row.local != id {
            // The log changed: what was answered before says nothing about the new log.
            row.local = id;
            row.seen.clear();
        }
        if !row.seen.contains(&print) {
            row.seen.push_back(print);
            if row.seen.len() > crate::groups::BATCH_LIMIT {
                row.seen.pop_front();
            }
        }
    }

    #[cfg(test)]
    pub(super) fn receipt_count(&self) -> usize {
        self.receipts.lock().unwrap().entries.len()
    }

    pub(super) fn knows_scoped_receipt(&self, peer: NodeId, id: Uuid, group: NodeId) -> bool {
        self.receipts
            .lock()
            .unwrap()
            .entries
            .iter()
            .any(|row| (row.peer, row.id, row.scope) == (peer, id, Some(group)))
    }

    pub(super) fn knows_receipt(&self, peer: NodeId, id: Uuid) -> bool {
        self.receipts
            .lock()
            .unwrap()
            .entries
            .iter()
            .any(|row| (row.peer, row.id, row.scope) == (peer, id, None))
    }

    pub(super) fn session_established(&self, peer: NodeId) {
        self.session_reset(peer);
        self.peers.lock().unwrap().insert(peer);
        self.wake.notify_one();
    }

    /// Test only: whether the established lane (not the paced reset) ran for `peer`.
    #[cfg(test)]
    pub(super) fn peer_established(&self, peer: NodeId) -> bool {
        self.peers.lock().unwrap().contains(&peer)
    }

    /// A new session: a copy lost on the old one deserves another answer, and the page walk
    /// starts again from the front. Over the internet the starts that follow are paced (A5).
    pub(super) fn session_reset(&self, peer: NodeId) {
        self.completed
            .lock()
            .unwrap()
            .retain(|(other, _), _| *other != peer);
        self.ready_evidence
            .lock()
            .unwrap()
            .retain(|(other, _), _| *other != peer);
        for ((other, _), exchange) in self.exchanges.lock().unwrap().iter_mut() {
            if *other == peer {
                exchange.queued.clear();
                exchange.cursor = [0; 32];
            }
        }
    }

    /// Ask the exchange job for one proof-only dial of this pair (see `Exchange::proof_dial`).
    pub(super) fn dial_for_proof(&self, peer: NodeId, group: NodeId) {
        self.exchanges
            .lock()
            .unwrap()
            .entry((peer, group))
            .or_default()
            .proof_dial = true;
        self.wake.notify_one();
    }

    pub(super) fn announce(&self, peer: NodeId, group: NodeId) {
        let mut exchanges = self.exchanges.lock().unwrap();
        // Checked under the same lock the hold takes, so a hold can never leave
        // this flag set behind it.
        #[cfg(test)]
        if self.hold_announces.load(Ordering::Relaxed) {
            return;
        }
        exchanges.entry((peer, group)).or_default().announce = true;
        drop(exchanges);
        self.wake.notify_one();
    }

    pub(super) fn adapter_ready(&self, peer: NodeId) {
        self.peers.lock().unwrap().insert(peer);
        self.wake.notify_one();
    }
}

#[cfg(test)]
tokio::task_local! {
    pub(super) static REMOVAL_QUEUED: (Arc<Notify>, Arc<Notify>);
}

impl State {
    pub(super) fn group_exchange_contact(&self, group: NodeId, peer: NodeId) -> Result<PublicKey> {
        let key = self.group_contact(peer)?;
        ensure!(
            self.groups
                .allows_replacement(group, peer, &self.contacts.read().unwrap()),
            "replacement key is not approved for this group"
        );
        Ok(key)
    }

    async fn group_operation<T: DeserializeOwned>(
        &self,
        group: Option<NodeId>,
        operation: Operation,
    ) -> Result<T> {
        Ok(serde_json::from_value(
            self.group_operation_raw(group, operation).await?,
        )?)
    }

    /// Queue the new event for every recipient. A recipient whose copy is refused (the live limit
    /// or the reserve) stays owed the event: the mark was saved with the log, and `retry_owed`
    /// sends it when there is room.
    pub(super) async fn publish_group(&self, value: Value) {
        let Ok(publication) = serde_json::from_value::<Publication>(value) else {
            return;
        };
        let Payload::GroupEvents { group_id, .. } = &publication.payload else {
            return;
        };
        let group = *group_id;
        let mut queued = Vec::new();
        for peer in publication.recipients {
            if self.contact(&peer).is_none() {
                if publication.removed.contains(&peer) {
                    // The one direct notice was attempted before the scope was purged.
                    continue;
                }
                // A group-only member gets a direct copy when the owner has given a route and the
                // peer is authorised. Without one the summary exchange catches it up later.
                if self.scoped_authorized(group, peer).is_ok()
                    && self.has_scoped_route(group, peer)
                    && self
                        .queue_scoped_group(peer, publication.payload.clone())
                        .await
                        .is_ok()
                {
                    queued.push(peer);
                }
                continue;
            }
            if self.group_contact(peer).is_err() {
                continue;
            }
            let removal = removal_of(&publication.payload, peer);
            let copy = if let Some(id) = removal {
                let Payload::GroupEvents { events, .. } = &publication.payload else {
                    continue;
                };
                self.queue_group_batch(group, peer, events, Some(id), false)
                    .await
            } else {
                self.queue_group(peer, publication.payload.clone()).await
            };
            if copy.is_err() {
                self.group_network.drop("publish_skipped");
            } else {
                queued.push(peer);
            }
        }
        self.settle_owed(group, queued, publication.events).await;
    }

    async fn settle_owed(&self, group: NodeId, peers: Vec<NodeId>, events: Vec<String>) {
        if peers.is_empty() {
            return;
        }
        // A mark that cannot be cleared only costs a repeated copy later.
        let _ = self
            .group_operation::<Value>(Some(group), Operation::Settle { peers, events })
            .await;
    }

    /// Send the events peers are still owed, parents first. Runs when the node starts and on the
    /// one-minute tick. A peer with no room in the outbox keeps its marks.
    pub(super) async fn retry_owed(&self) {
        let Ok(groups) = self
            .group_operation::<Vec<NodeId>>(None, Operation::OwedGroups)
            .await
        else {
            return;
        };
        for group in groups {
            let Ok(owed) = self
                .group_operation::<Owed>(Some(group), Operation::Owed)
                .await
            else {
                continue;
            };
            for (peer, rows) in owed.peers {
                if self.group_contact(peer).is_err() {
                    continue;
                }
                let mut sent = Vec::new();
                // A stale removal must be cancellable without losing other owed events.
                for chunk in group_batches(rows, |row| row.removal) {
                    let first = &chunk[0];
                    let removal = first.removal.then(|| {
                        let mut id = [0; 32];
                        // An unreadable id cannot match a held removal, so it is cancelled.
                        hex::decode_to_slice(&first.id, &mut id)
                            .map(|()| id)
                            .unwrap_or(id)
                    });
                    let events: Vec<String> = chunk.iter().map(|row| row.wire.clone()).collect();
                    let Ok(_) = self
                        .queue_group_batch(group, peer, &events, removal, false)
                        .await
                    else {
                        break;
                    };
                    sent.extend(chunk.iter().map(|row| row.id.clone()));
                }
                self.settle_owed(group, vec![peer], sent).await;
            }
        }
    }

    pub(super) async fn group_owed_worker(self: Arc<Self>) {
        if self.public_relay {
            return std::future::pending().await;
        }
        let mut ticks = interval(APP_EXPIRY_TICK);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            // The first tick is immediate: what was owed when the node stopped goes out now. A
            // removal owed to a removed contact (E-70) wakes the worker for the owed copies only.
            tokio::select! {
                _ = ticks.tick() => {
                    self.retry_removal_notices().await;
                    self.sweep_scopes().await;
                }
                () = self.group_network.owed_wake.notified() => {}
            }
            self.retry_owed().await;
        }
    }

    /// Check the event in the sealed copy against the latest saved membership.
    pub(super) fn removal_holds(&self, entry: &outbox::Entry) -> Result<bool> {
        let peer = entry.packet.destination;
        let key = self.contact(&peer).context("missing removal contact")?;
        let (group, events) = entry.group_events(&self.identity, key)?;
        let [wire] = events.as_slice() else {
            bail!("expected one removal")
        };
        let event = pathweft_core::group::Event::decode(&URL_SAFE_NO_PAD.decode(wire)?)?;
        Ok(self.groups.removal_holds(group, peer, event.id()))
    }

    pub(super) fn sweep_removal_notices(&self) {
        let notices = self.outbox.lock().unwrap().removal_notices();
        for entry in notices {
            if matches!(self.removal_holds(&entry), Ok(false)) {
                self.cancel_removal_notice(entry.packet.id);
            }
        }
    }

    fn cancel_removal_notice(&self, envelope: Uuid) {
        if self
            .outbox
            .lock()
            .unwrap()
            .cancel_removal(envelope)
            .is_err()
        {
            self.emit("group_outbox_error", json!({}));
        }
    }

    /// Queue one sealed group copy for `peer` and return its envelope ID.
    pub(super) async fn queue_group(&self, peer: NodeId, payload: Payload) -> Result<Uuid> {
        self.queue_group_copy(peer, payload, false, false).await
    }

    async fn queue_group_copy(
        &self,
        peer: NodeId,
        payload: Payload,
        removal_notice: bool,
        removal_answer: bool,
    ) -> Result<Uuid> {
        if self.contact(&peer).is_none() {
            ensure!(!removal_notice, "removal contact no longer pinned");
            // Not a pinned contact: only the group-only path can carry it.
            return self.queue_scoped_group(peer, payload).await;
        }
        let group = group_id(&payload).context("group payload required")?;
        let key = self.group_exchange_contact(group, peer)?;
        {
            // Finished copies give their slots back first (see `Outbox::sweep_group_entries`).
            // Group copies never use the last `GROUP_RESERVE_SLOTS` slots: half of them are the
            // forward-secrecy hellos' reserve and half stay free for the owner's own messages.
            let now = outbox::now_ms()?;
            let mut outbox = self.outbox.lock().unwrap();
            outbox.sweep_group_entries(now)?;
            ensure!(
                outbox.group_room(peer, now, GROUP_RESERVE_SLOTS) > 0,
                "group outbox full"
            );
        }
        let destination = Destination::Outbox {
            ttl_ms: outbox::MAX_TTL_MS,
            target: None,
        };
        let prepared = self.prepare_text(peer, key, payload, &destination).await?;
        let id = prepared.packet.id;
        let summary = {
            // Use the same lock order as contact blocking and receipt confirmation.
            let blocks = self.blocks.lock().unwrap();
            let contacts = self.contacts.read().unwrap();
            ensure!(!blocks.contains(&peer), "contact is blocked");
            ensure!(contacts.get(&peer) == Some(&key), "contact changed");
            let mut outbox = self.outbox.lock().unwrap();
            ensure!(
                self.groups.allows_replacement(group, peer, &contacts),
                "replacement key is not approved for this group"
            );
            outbox.enqueue_group_copy(
                &self.identity,
                prepared.packet,
                prepared.inner.as_ref(),
                outbox::now_ms()?,
                GROUP_RESERVE_SLOTS,
                removal_notice,
                removal_answer,
            )?
        };
        drop(prepared.guard);
        self.emit("queued", summary);
        self.outbox_wake.notify_one();
        Ok(id)
    }

    /// Queue one batch for `peer`. A removal event goes alone and as a removal notice, and is
    /// cancelled again if its removal no longer holds once the copy is in the outbox.
    async fn queue_group_batch(
        &self,
        group: NodeId,
        peer: NodeId,
        events: &[String],
        removal: Option<[u8; 32]>,
        removal_answer: bool,
    ) -> Result<Uuid> {
        let payload = Payload::GroupEvents {
            group_id: group,
            events: events.to_vec(),
        };
        let envelope = self
            .queue_group_copy(
                peer,
                payload,
                removal.is_some(),
                removal_answer && removal.is_some(),
            )
            .await?;
        #[cfg(test)]
        if removal.is_some()
            && let Ok((arrived, release)) = REMOVAL_QUEUED.try_with(Clone::clone)
        {
            arrived.notify_one();
            release.notified().await;
        }
        // The log may have changed while the packet was being prepared.
        if let Some(id) = removal
            && !self.groups.removal_holds(group, peer, id)
        {
            self.cancel_removal_notice(envelope);
        }
        Ok(envelope)
    }

    pub(super) fn group_hop(&self, packet: &mut Envelope) -> Result<Option<RouteHop>> {
        packet.remaining_hops = 1;
        let action = self.router.lock().unwrap().resume_local(packet)?;
        Ok(match action {
            Action::Drop(DropReason::NoRoute) => {
                packet.remaining_hops = 0;
                self.group_adapter_hop(packet.destination)
            }
            Action::Forward(hop)
                if hop
                    .expected_peer
                    .is_none_or(|key| key.node_id() == packet.destination) =>
            {
                Some(hop)
            }
            _ => None,
        })
    }

    /// Is there a direct contact route to `peer`? Asked before a message is prepared, so a send
    /// that cannot go anywhere spends no message number.
    pub(super) fn group_route_exists(&self, peer: NodeId) -> bool {
        self.group_direct_hop(peer).is_some()
    }

    /// The checked direct hop for `peer`, read before a catch-up frame spends a credit or a
    /// ratchet step (§4.1). A configured route to a different expected peer is not direct, and
    /// it is not replaced by an adapter. With no configured route, the direct hop is a live
    /// adapter on which this exact pinned contact was confirmed.
    pub(super) fn group_direct_hop(&self, peer: NodeId) -> Option<RouteHop> {
        let configured = self.router.lock().unwrap().next_hop(&peer);
        match configured {
            Some(hop) => hop
                .expected_peer
                .is_none_or(|key| key.node_id() == peer)
                .then_some(hop),
            None => self.group_adapter_hop(peer),
        }
    }

    /// A live adapter link on which `peer` was confirmed as a pinned contact. The hop names
    /// that exact link by its ID, so it is looked up and never dialled.
    fn group_adapter_hop(&self, peer: NodeId) -> Option<RouteHop> {
        self.links
            .group_adapter(peer)
            .map(|(via, handle)| RouteHop {
                via,
                expected_peer: handle.context().direct_contact(),
                adapter_id: Some(handle.id()),
            })
    }

    /// Send a group packet over the direct route. `written` is set just before the first byte can
    /// be written; a failure seen while it is still false proves nothing left this node.
    pub(super) async fn transmit_group(
        &self,
        packet: &Envelope,
        hop: RouteHop,
        written: Option<&AtomicBool>,
        group: Option<NodeId>,
    ) -> Result<()> {
        timeout(IO_TIMEOUT, async {
            if self.protected_links {
                let handle = self.open_pinned_hop(hop).await?;
                self.group_reply_contact(group, packet.destination)?;
                if let Some(written) = written {
                    written.store(true, Ordering::SeqCst);
                }
                self.transmit_protected_handle(packet, hop.via, false, handle)
                    .await
            } else {
                let stream = TcpStream::connect(hop.via).await?;
                self.group_reply_contact(group, packet.destination)?;
                if let Some(written) = written {
                    written.store(true, Ordering::SeqCst);
                }
                self.transmit_connected(packet, hop.via, false, stream)
                    .await
            }
        })
        .await?
    }

    /// Send one contact catch-up frame over a Protected Link. A fresh link-bound capability
    /// proves this node's key for the group ahead of the frame on the same link (D-52); on a
    /// legacy plain link no catch-up frame is sent.
    pub(super) async fn transmit_catchup_group(
        &self,
        packet: &Envelope,
        hop: RouteHop,
        written: &AtomicBool,
        group: NodeId,
        key: PublicKey,
        admit: impl std::future::Future<Output = Result<bool>>,
    ) -> Result<()> {
        timeout(IO_TIMEOUT, async {
            ensure!(
                self.protected_links,
                "catch-up requires Protected Links (D-52)"
            );
            // An adapter hop is looked up by its link ID; only a configured route is dialled.
            let handle = self.open_pinned_hop(hop).await?;
            ensure!(
                self.group_copy_allowed(group, packet.destination)? == key,
                "group contact changed"
            );
            // On a confirmed adapter both ends already checked each other's contact key
            // against this exact link, so the group proof would add nothing.
            if handle.context().direct_contact() != Some(key) {
                self.offer_capability(&handle, group, key).await?;
            }
            // Link establishment can outlast a block, removal, or retraction. The
            // message lane alone can admit a typed empty reply to a blocked member.
            let empty_reply = admit.await?;
            ensure!(
                self.group_copy_allowed(group, packet.destination)? == key,
                "group contact changed"
            );
            written.store(true, Ordering::SeqCst);
            self.transmit_protected_handle_as(packet, hop.via, false, handle, empty_reply)
                .await
        })
        .await?
    }

    /// A pinned contact proves its key for a group over a Protected Link with the existing
    /// scoped-group capability packet (D-52). Invalid proofs change no state.
    pub(super) async fn receive_contact_group_proof(
        &self,
        key: PublicKey,
        packet: &Envelope,
        scoped: &pathweft_core::ScopedGroup,
        link: Option<&LinkContext>,
    ) -> Result<()> {
        let Some(link) = link else {
            bail!("scoped group exchange requires a checked direct link");
        };
        if scoped.kind() != pathweft_core::ScopedGroupKind::Capability {
            bail!("scoped group exchange requires a checked direct link");
        }
        let owner = self.identity.id();
        let group = scoped.group();
        ensure!(self.groups.knows_group(group), "unknown group");
        ensure!(
            self.groups.is_current_member(group, owner, packet.source),
            "sender is not a current member"
        );
        // A proof binds this exact link. It grants no membership exchange or
        // history access; those operations apply their own block checks.
        let contact_key = self.group_copy_allowed(group, packet.source)?;
        ensure!(contact_key == key, "contact key changed");
        scoped.verify_payload_on_link(key, owner, link.binding())?;
        match link.prove(group, packet.source, key) {
            crate::protected::Proof::Conflict => {
                self.group_network.drop("link_proof_conflict");
            }
            crate::protected::Proof::Repeat => {}
            crate::protected::Proof::New => {
                self.groupmsg.catchup_wake.notify_one();
            }
        }
        Ok(())
    }

    pub(super) async fn send_group_control(&self, peer: NodeId, payload: Payload) -> Result<()> {
        let group = group_id(&payload).context("group payload required")?;
        if self.contact(&peer).is_none() {
            let kind = match payload {
                Payload::GroupHave { .. } => pathweft_core::ScopedGroupKind::Have,
                _ => bail!("group payload required"),
            };
            self.scoped_control(group, peer, kind, payload).await?;
            self.group_network.sent.fetch_add(1, Ordering::Relaxed);
            self.group_network.have_sent.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let key = self.group_exchange_contact(group, peer)?;
        // No route: refuse before a message number is spent.
        self.seek_group_adapter(peer).await;
        if !self.group_route_exists(peer) {
            return self
                .send_group_control_internet(peer, group, key, payload)
                .await;
        }
        let PreparedText { packet, unsent, .. } = self
            .prepare_text(peer, key, payload, &Destination::Direct)
            .await?;
        let written = AtomicBool::new(false);
        let result = async {
            let mut packet = packet;
            let hop = self
                .group_hop(&mut packet)?
                .context("no direct contact route")?;
            self.group_exchange_contact(group, peer)?;
            self.transmit_group(&packet, hop, Some(&written), Some(group))
                .await
        }
        .await;
        if result.is_err() && !written.load(Ordering::SeqCst) {
            // Nothing was written: give the message number back, as a direct send does.
            self.rollback_unsent(peer, unsent).await;
        }
        result?;
        self.group_network.sent.fetch_add(1, Ordering::Relaxed);
        self.group_network.have_sent.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// 5B (A2): a summary to a pinned contact with no direct route goes through the one-shot
    /// internet queue when the contact is reachable over the internet (4.1 rules 1–5). The
    /// readiness cursors never go over the internet before 5D (A5). Room is checked before
    /// anything is sealed; a packet that still cannot be queued gives its number back.
    async fn send_group_control_internet(
        &self,
        peer: NodeId,
        group: NodeId,
        key: PublicKey,
        payload: Payload,
    ) -> Result<()> {
        let cursor = match &payload {
            Payload::GroupHave { after, .. } => *after,
            _ => bail!("no direct contact route"),
        };
        ensure!(!readiness_cursor(&cursor), "no direct contact route");
        ensure!(
            self.internet_summary_allowed(peer, group) && self.internet_send_room(peer),
            "no direct contact route"
        );
        // A5 cap: over it, the summary is not queued; it counts as sent, so it is not retried.
        let item = Uuid::new_v4();
        if !self.internet_cap_room(peer, group, item) {
            self.group_network
                .internet_capped
                .fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let PreparedText { packet, unsent, .. } = self
            .prepare_text(peer, key, payload, &Destination::Direct)
            .await?;
        if !self.queue_internet_send(packet, group) {
            self.rollback_unsent(peer, unsent).await;
            bail!("no direct contact route");
        }
        self.count_internet_item(peer, group, item);
        self.note_internet_summary(peer, group);
        self.group_network.sent.fetch_add(1, Ordering::Relaxed);
        self.group_network.have_sent.fetch_add(1, Ordering::Relaxed);
        self.group_network
            .internet_have_sent
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    pub(super) async fn group_receipt(
        &self,
        key: PublicKey,
        id: Uuid,
        via: Option<u32>,
        group: Option<NodeId>,
    ) -> Result<()> {
        let peer = key.node_id();
        if self.group_reply_contact(group, peer).is_err() {
            return Ok(());
        }
        // 5B (A4): a batch taken over the internet is receipted through the endpoint, only to
        // its sender. Otherwise: no route, nothing to send, and no message number to spend.
        let internet = super::internet::internet_origin();
        if internet {
            // Every internet caller must have taken the membership answer first
            // (under the session lock for a secure duplicate or request, or by
            // its own gate): only a definite refusal stops these receipts, so a
            // since-staled cache cannot swallow one already decided. An ungated
            // caller with a stale cache would pass here; there is none.
            if self.internet_membership_answer(peer) == RouteAnswer::Refused {
                return Ok(());
            }
        } else if !self.group_route_exists(peer) {
            return Ok(());
        }
        let mut unsent = None;
        let secure = if let (Some(sessions), Some(record)) = (&self.sessions, via) {
            let guard = sessions.lock(peer).await?;
            if self.group_reply_contact(group, peer).is_err() {
                return Ok(());
            }
            let plaintext = Inner::Receipt { message_id: id }.to_bytes()?;
            self.mint_on_locked(sessions, &guard, peer, record, &plaintext)?
        } else {
            None
        };
        let payload = match secure {
            Some(sealed) => {
                unsent = Some(sealed.unsent);
                Payload::secure(&sealed.header, &sealed.ciphertext)
            }
            None => Payload::Receipt { message_id: id },
        };
        let mut packet = self.identity.seal(key, payload)?;
        let written = AtomicBool::new(false);
        let result = if internet {
            self.endpoint_reply(packet, Some(id)).await.map(|_| {
                self.group_network
                    .internet_receipts_sent
                    .fetch_add(1, Ordering::Relaxed);
            })
        } else {
            async {
                let hop = self
                    .group_hop(&mut packet)?
                    .context("no direct contact route")?;
                self.transmit_group(&packet, hop, Some(&written), group)
                    .await
            }
            .await
        };
        if result.is_err() && !written.load(Ordering::SeqCst) {
            // A receipt is not counted in `secure_sent`.
            self.rollback_unsent_counted(peer, unsent, false).await;
        }
        // A receipt that did not go out is asked for again by the sender.
        Ok(())
    }

    fn group_reply_contact(&self, group: Option<NodeId>, peer: NodeId) -> Result<PublicKey> {
        if let Some(group) = group {
            return self.group_exchange_contact(group, peer);
        }
        let key = self.group_contact(peer)?;
        ensure!(
            self.groups
                .allows_unscoped_group_receipt(peer, &self.contacts.read().unwrap()),
            "cached receipt has no approved group"
        );
        Ok(key)
    }

    pub(super) async fn receive_group(
        &self,
        peer: NodeId,
        packet: &Envelope,
        id: Uuid,
        mut payload: Payload,
        direct: bool,
    ) -> Result<Taken> {
        self.group_network.received.fetch_add(1, Ordering::Relaxed);
        // Readiness cursors belong to a live session: over the internet a summary is only a
        // summary (5B-1 review A L1), so a request or acknowledgement starts no readiness work.
        // Here, so plain, Secure and redelivered summaries are all covered (5B-2 review 1).
        if super::internet::internet_origin()
            && let Payload::GroupHave { after, .. } = &mut payload
            && readiness_cursor(after)
        {
            *after = [0; 32];
        }
        if self.group_contact(peer).is_err() {
            self.group_network.drop(if self.is_blocked(&peer) {
                "blocked"
            } else {
                "not_pinned"
            });
            return Ok(Taken::Done(false));
        }
        if !direct || self.public_relay {
            self.group_network.drop("non_direct");
            return Ok(Taken::Done(false));
        }
        let group = group_id(&payload).context("group payload required")?;
        if self.group_exchange_contact(group, peer).is_err() {
            self.group_network.drop("replacement_key");
            return Ok(Taken::Done(false));
        }
        self.receive_group_payload(peer, packet, id, payload, None)
            .await
    }

    /// Who may exchange `group` with `peer`: a pinned contact under part 2b, or, for a scoped
    /// exchange, a group-only member (see `scoped_authorized`).
    fn group_access(
        &self,
        scope: Option<NodeId>,
        group: NodeId,
        peer: NodeId,
    ) -> Result<PublicKey> {
        if scope.is_some() {
            self.scoped_authorized(group, peer)
        } else {
            self.group_exchange_contact(group, peer)
        }
    }

    /// The part of the receive path the pinned-contact exchange and the group-only exchange share.
    /// The caller has already checked who the peer is and that the packet came directly.
    /// `scope` is `Some(group)` for a group-only peer on a proven link.
    pub(super) async fn receive_group_payload(
        &self,
        peer: NodeId,
        packet: &Envelope,
        id: Uuid,
        payload: Payload,
        scope: Option<NodeId>,
    ) -> Result<Taken> {
        match payload {
            Payload::GroupEvents { group_id, events } => {
                if self.group_network.receipt_for_scope(peer, packet.id, scope) == Some(id) {
                    return Ok(Taken::Done(true));
                }
                let result: Intake = self
                    .group_operation(
                        Some(group_id),
                        Operation::NetworkEvents {
                            sender: peer,
                            events,
                        },
                    )
                    .await?;
                for reason in result.drop.iter().chain(&result.drops) {
                    self.group_network.drop(reason);
                }
                if let Some(last) = result
                    .last
                    .as_deref()
                    .and_then(|last| last.parse::<NodeId>().ok())
                {
                    self.group_network
                        .exchanges
                        .lock()
                        .unwrap()
                        .entry((peer, group_id))
                        .or_default()
                        .cursor = *last.as_bytes();
                }
                if result.announce {
                    self.group_network.announce(peer, group_id);
                }
                for contact in result.returned {
                    self.group_network.announce(contact, group_id);
                }
                if !result.pass_on.is_empty() {
                    // The marks are saved: pass the removals on now, not at the next tick.
                    self.group_network.owed_wake.notify_one();
                }
                self.groupmsg.catchup_wake.notify_one();
                if result.receipt {
                    // A block that landed while the batch was handled stops the receipt too.
                    if self.group_access(scope, group_id, peer).is_err() {
                        self.group_network.drop("authorization_changed");
                        return Ok(Taken::Done(false));
                    }
                    self.group_network
                        .remember_receipt_in_scope(peer, packet.id, id, scope)
                        .await?;
                }
                // E-65: refused by an hourly limit, nothing of the batch was kept.
                if result.drop.as_deref() == Some("rate_limit") {
                    return Ok(Taken::Later);
                }
                Ok(Taken::Done(result.receipt))
            }
            summary @ Payload::GroupHave { group_id, .. } => {
                self.group_network
                    .have_received
                    .fetch_add(1, Ordering::Relaxed);
                // Authorise before retaining any request, including malformed summaries.
                let result: Answer = self
                    .group_operation(
                        Some(group_id),
                        Operation::NetworkHave {
                            sender: peer,
                            summary: summary.clone(),
                            answer: false,
                        },
                    )
                    .await?;
                if let Some(reason) = result.drop {
                    self.group_network.drop(&reason);
                } else if result.equal {
                    let request = matches!(
                        &summary,
                        Payload::GroupHave { after, .. } if *after == MEMBERSHIP_REQUEST
                    );
                    // A scoped announcement can carry the first flight even
                    // when both membership logs already match.
                    let keep_announce = scope.is_some() && self.sessions.is_some();
                    self.group_network
                        .membership_equal(peer, group_id, request, keep_announce);
                    self.groupmsg.catchup_wake.notify_one();
                } else {
                    let mut exchanges = self.group_network.exchanges.lock().unwrap();
                    let exchange = exchanges.entry((peer, group_id)).or_default();
                    exchange.summary = Some(summary);
                    // A differing log invalidates equality, not the retry or ack
                    // timers. Resetting them here lets two peers echo summaries
                    // until the hourly limit is spent while events are in flight.
                    self.group_network
                        .ready_evidence
                        .lock()
                        .unwrap()
                        .entry((peer, group_id))
                        .or_default()
                        .equal = false;
                    self.group_network.wake.notify_one();
                    self.groupmsg.catchup_wake.notify_one();
                }
                #[cfg(test)]
                self.group_network
                    .have_processed
                    .fetch_add(1, Ordering::Release);
                Ok(Taken::Done(false))
            }
            _ => bail!("group payload required"),
        }
    }

    /// Our summary with the page cursor of the exchange with `peer`.
    pub(super) fn with_cursor(&self, peer: NodeId, group: NodeId, have: Payload) -> Payload {
        let cursor = self
            .group_network
            .exchanges
            .lock()
            .unwrap()
            .get(&(peer, group))
            .map_or([0; 32], |exchange| exchange.cursor);
        match have {
            Payload::GroupHave {
                group_id,
                tips,
                count,
                digest,
                version_hint,
                ..
            } => Payload::GroupHave {
                group_id,
                tips,
                count,
                digest,
                version_hint,
                after: cursor,
            },
            other => other,
        }
    }

    async fn announce_group_with_cursor(
        &self,
        peer: NodeId,
        group: NodeId,
        cursor: Option<[u8; 32]>,
    ) -> Result<()> {
        let value = self
            .group_operation_raw(Some(group), Operation::Summary { peer })
            .await?;
        if let Some(have) = value.get("have") {
            let mut have = self.with_cursor(peer, group, serde_json::from_value(have.clone())?);
            if let (Some(cursor), Payload::GroupHave { after, .. }) = (cursor, &mut have) {
                *after = cursor;
            }
            self.send_group_control(peer, have).await?;
        }
        Ok(())
    }

    pub(super) async fn answer_group(
        &self,
        peer: NodeId,
        group: NodeId,
        summary: Payload,
    ) -> Result<()> {
        let answer: Answer = self
            .group_operation(
                Some(group),
                Operation::NetworkHave {
                    sender: peer,
                    summary: summary.clone(),
                    answer: true,
                },
            )
            .await?;
        if answer.equal || answer.drop.is_some() {
            if answer.equal {
                self.groupmsg.catchup_wake.notify_one();
            }
            return Ok(());
        }
        let Some(local) = answer.local else {
            bail!("group answer without the local summary");
        };
        let print = fingerprint(&summary, &local);
        if self.group_network.repeated(peer, group, &local, print) {
            // Same summary from the peer and the same log here: the events are on their way (or
            // were delivered and the peer repeats itself). Nothing new to say.
            self.group_network.drop("repeat_summary");
            return Ok(());
        }
        let mut events = answer.events;
        {
            // What an earlier, partly queued attempt queued is not queued again while its copy is
            // still in the outbox. A copy that was cancelled, expired or finished meanwhile
            // leaves the set, and its events go out again.
            let mut exchanges = self.group_network.exchanges.lock().unwrap();
            if let Some(exchange) = exchanges.get_mut(&(peer, group)) {
                let now = outbox::now_ms().unwrap_or_default();
                let outbox = self.outbox.lock().unwrap();
                exchange
                    .queued
                    .retain(|_, copy| outbox.group_copy_live(*copy, now));
                events.retain(|event| !exchange.queued.contains_key(event));
            }
        }
        let mut rows = Vec::with_capacity(events.len());
        for event in events {
            let removal = if answer.removal.contains(&event) {
                Some(pathweft_core::group::Event::decode(&URL_SAFE_NO_PAD.decode(&event)?)?.id())
            } else {
                None
            };
            rows.push((event, removal));
        }
        for chunk in group_batches(rows, |row| row.1.is_some()) {
            let first = &chunk[0];
            let events: Vec<String> = chunk.iter().map(|row| row.0.clone()).collect();
            let queued = self
                .queue_group_batch(group, peer, &events, first.1, true)
                .await;
            let mut exchanges = self.group_network.exchanges.lock().unwrap();
            let exchange = exchanges.entry((peer, group)).or_default();
            if let Ok(copy) = queued {
                exchange
                    .queued
                    .extend(chunk.iter().map(|row| (row.0.clone(), copy)));
            } else {
                // A full outbox can clear later. Retry with the summary, unless a newer one
                // arrived meanwhile; what is already queued is not queued again.
                exchange.summary.get_or_insert(summary);
                return Ok(());
            }
        }
        let have = answer.have.map(|have| self.with_cursor(peer, group, have));
        {
            let mut exchanges = self.group_network.exchanges.lock().unwrap();
            let exchange = exchanges.entry((peer, group)).or_default();
            exchange.queued.clear();
            if have.is_some() {
                exchange.next_announce = Some(Instant::now() + self.group_network.interval());
            }
        }
        self.group_network.complete(peer, group, &local, print);
        self.groupmsg.catchup_wake.notify_one();
        if let Some(have) = have {
            let _ = self.send_group_control(peer, have).await;
        }
        Ok(())
    }

    pub(super) async fn group_worker(self: Arc<Self>) {
        if self.public_relay {
            // A public relay keeps no groups. The node treats a finished background worker as a
            // failure, so wait here until the node stops this worker.
            return std::future::pending().await;
        }
        let owner = self.identity.id();
        // Rows of a scope that ended while the node was stopped are cancelled before traffic.
        self.sweep_scopes().await;
        let idle: Vec<NodeId> = self
            .group_operation(None, Operation::NetworkGroups { idle_only: true })
            .await
            .unwrap_or_default();
        if !idle.is_empty() {
            for peer in self.contact_ids() {
                for &group in &idle {
                    // Only a peer that is a current member is told about a group.
                    if self.groups.may_announce(group, owner, peer) {
                        self.group_network.announce(peer, group);
                    }
                }
            }
        }
        loop {
            let wake = self.group_network.wake.notified();
            #[cfg(test)]
            self.group_network
                .driving_exchanges
                .store(true, Ordering::Release);
            let peers = std::mem::take(&mut *self.group_network.peers.lock().unwrap());
            if !peers.is_empty() {
                let groups: Vec<NodeId> = self
                    .group_operation(None, Operation::NetworkGroups { idle_only: false })
                    .await
                    .unwrap_or_default();
                for peer in peers {
                    for &group in &groups {
                        if self.groups.may_announce(group, owner, peer) {
                            self.group_network.announce(peer, group);
                        }
                    }
                }
            }
            let now = Instant::now();
            let interval = self.group_network.interval();
            let (jobs, next) = {
                let mut exchanges = self.group_network.exchanges.lock().unwrap();
                let mut jobs = Vec::new();
                let mut next = None;
                exchanges.retain(|&(peer, group), exchange| {
                    if self.contact(&peer).is_none() {
                        if self.scoped_authorized(group, peer).is_err() {
                            return false;
                        }
                    } else if self.group_contact(peer).is_err() {
                        return false;
                    }
                    let held = self.group_network.announces_held();
                    let summary = if held {
                        None
                    } else if exchange.next_answer.is_none_or(|at| at <= now) {
                        let summary = exchange.summary.take();
                        if summary.is_some() {
                            exchange.next_answer = Some(now + interval);
                        }
                        summary
                    } else {
                        None
                    };
                    let announce = exchange.announce
                        && exchange.next_announce.is_none_or(|at| at <= now)
                        && summary.is_none()
                        && !held;
                    if announce {
                        exchange.announce = false;
                        exchange.next_announce = Some(now + interval);
                    }
                    let membership_ack = std::mem::take(&mut exchange.membership_ack) && !held;
                    let membership_announce = std::mem::take(&mut exchange.membership_announce)
                        && !membership_ack
                        && !held;
                    let proof_dial = std::mem::take(&mut exchange.proof_dial);
                    let keep_until = [exchange.next_answer, exchange.next_announce]
                        .into_iter()
                        .flatten()
                        .filter(|at| *at > now)
                        .min();
                    if let Some(at) = keep_until {
                        next = Some(next.map_or(at, |old: Instant| old.min(at)));
                    }
                    if summary.is_some()
                        || announce
                        || membership_announce
                        || membership_ack
                        || proof_dial
                    {
                        jobs.push((
                            peer,
                            group,
                            summary,
                            announce,
                            membership_announce,
                            membership_ack,
                            proof_dial,
                        ));
                    }
                    keep_until.is_some() || exchange.announce || exchange.summary.is_some()
                });
                (jobs, next)
            };
            // The answer fingerprints of a contact that is gone go with it.
            self.group_network
                .completed
                .lock()
                .unwrap()
                .retain(|(peer, group), _| {
                    if self.contact(peer).is_none() {
                        self.scoped_authorized(*group, *peer).is_ok()
                    } else {
                        self.group_contact(*peer).is_ok()
                    }
                });
            if !jobs.is_empty() {
                for (
                    peer,
                    group,
                    summary,
                    announce,
                    membership_announce,
                    membership_ack,
                    proof_dial,
                ) in jobs
                {
                    if proof_dial {
                        // Only the capability proof goes on the link: a dial that succeeds
                        // spends no ratchet step, whether or not the peer proves back.
                        let _ = self.scoped_link(group, peer).await;
                        #[cfg(test)]
                        self.group_network
                            .proof_dials
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    if let Some(summary) = summary {
                        let _ = self.answer_group(peer, group, summary).await;
                    }
                    if announce || membership_announce || membership_ack {
                        let cursor = if membership_ack
                            || (membership_announce && {
                                self.group_network
                                    .ready_evidence
                                    .lock()
                                    .unwrap()
                                    .get(&(peer, group))
                                    .is_some_and(|evidence| evidence.equal)
                            }) {
                            Some(MEMBERSHIP_ACK)
                        } else if membership_announce {
                            Some(MEMBERSHIP_REQUEST)
                        } else {
                            None
                        };
                        let sent = self.announce_group_with_cursor(peer, group, cursor).await;
                        if sent.is_ok() && membership_announce {
                            self.groupmsg.catchup_wake.notify_one();
                        }
                    }
                }
                continue;
            }
            #[cfg(test)]
            self.group_network
                .driving_exchanges
                .store(false, Ordering::Release);
            if let Some(next) = next {
                tokio::select! { _ = wake => {}, _ = tokio::time::sleep_until(next) => {} }
            } else {
                wake.await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn prolonged_membership_wait_leaves_room_for_answers_and_events() {
        let [owner, peer, other, group] =
            [1, 2, 3, 4].map(|n| Identity::from_seed([n; 32]).unwrap().id());
        let control = std::env::temp_dir().join(format!("pw-group-{}", Uuid::new_v4()));
        let network = Network::open(&control, owner, false).unwrap();
        // Drain the worker's queued request each turn, without ever returning
        // matching evidence or completing an event answer for this supplier.
        let drain = |member| {
            network
                .exchanges
                .lock()
                .unwrap()
                .remove(&(member, group))
                .unwrap_or_default()
        };
        let mut queued = Vec::new();
        for second in 0..7200 {
            network.announce_membership(peer, group);
            let request = drain(peer).membership_announce;
            // Another member repeatedly asks for an acknowledgement. This
            // exercises the other budget under the same sustained pressure.
            network.membership_equal(other, group, true, false);
            assert_eq!(drain(other).membership_ack, request);
            if request {
                queued.push(second);
            }
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        assert!(queued.starts_with(&[0, 10, 20, 30, 40, 50, 60, 70]));
        // Even combining both streams on one pair must leave room for
        // ordinary summaries in every rolling hour.
        let peak = queued
            .iter()
            .enumerate()
            .map(|(i, start)| queued[i..].partition_point(|t| t - start < 3600))
            .max()
            .unwrap();
        assert_eq!(peak, 27);
        assert!(2 * peak < crate::groups::BATCH_LIMIT);
        assert!(
            queued
                .windows(2)
                .all(|w| (10..=180).contains(&(w[1] - w[0])))
        );
        assert!(*queued.last().unwrap() >= 7200 - 180, "retries stopped");
        network.announce_membership(peer, group);
        assert!(drain(peer).membership_announce);
        network.membership_equal(peer, group, true, false);
        assert!(drain(peer).membership_ack, "a request cannot starve an ack");
        network.announce_membership(peer, group);
        assert!(!drain(peer).membership_announce);
        network.membership_changed(group);
        network.announce_membership(peer, group);
        assert!(
            drain(peer).membership_announce,
            "new signed evidence must prompt a fresh exchange"
        );
    }

    #[test]
    fn scoped_receipt_rows_share_the_existing_file_and_duplicate_window() {
        let owner = Identity::generate().unwrap().id();
        let peer = Identity::generate().unwrap().id();
        let group = Identity::generate().unwrap().id();
        let mut receipts = Receipts {
            owner,
            version: RECEIPTS_VERSION,
            entries: VecDeque::new(),
        };
        let envelope = Uuid::new_v4();
        let id = Uuid::new_v4();
        receipts.push(Receipt {
            peer,
            envelope,
            id,
            scope: None,
        });
        let bytes = serde_json::to_vec(&receipts).unwrap();
        let legacy: Receipts = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(legacy.version, RECEIPTS_VERSION);
        assert_eq!(legacy.entries[0].scope, None);
        for _ in 0..pathweft_core::SEEN_CAPACITY {
            receipts.push(Receipt {
                peer,
                envelope: Uuid::new_v4(),
                id,
                scope: Some(group),
            });
        }
        let bytes = serde_json::to_vec(&receipts).unwrap();
        eprintln!("scoped receipts: {} bytes of {RECEIPT_BYTES}", bytes.len());
        assert!(bytes.len() <= RECEIPT_BYTES);
        let reopened: Receipts = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reopened.version, SCOPED_RECEIPTS_VERSION);
        assert_eq!(reopened.entries.len(), pathweft_core::SEEN_CAPACITY);
        assert!(
            reopened
                .entries
                .iter()
                .all(|row| row.scope == Some(group) && row.envelope != envelope)
        );
    }

    #[test]
    fn group_receipt_write_finishes_after_receive_is_aborted() {
        struct Directory(PathBuf);
        impl Drop for Directory {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let directory =
            Directory(std::env::temp_dir().join(format!("pw-group-{}", Uuid::new_v4())));
        let control = directory.0.join("control");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let owner = Identity::generate().unwrap().id();
            let peer = Identity::generate().unwrap().id();
            let packet = Uuid::new_v4();
            let id = Uuid::new_v4();
            let network = Arc::new(Network::open(&control, owner, false).unwrap());

            // Hold the only blocking thread until the receipt write is queued and the receive
            // task is aborted. The write must keep its lock while it waits for the thread.
            let (release, wait) = std::sync::mpsc::channel();
            let (started, ready) = oneshot::channel();
            let busy = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = wait.recv();
            });
            ready.await.unwrap();
            let receiver = {
                let network = network.clone();
                tokio::spawn(async move { network.remember_receipt(peer, packet, id).await })
            };
            timeout(IO_TIMEOUT, async {
                while network.receipt_writer.try_lock().is_ok() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            receiver.abort();
            assert!(receiver.await.unwrap_err().is_cancelled());
            assert!(network.receipt_writer.try_lock().is_err());
            release.send(()).unwrap();
            busy.await.unwrap();

            network.drain_receipt_writes().await;
            assert_eq!(network.receipt_for_envelope(peer, packet), Some(id));
            let reopened = Network::open(&control, owner, false).unwrap();
            assert_eq!(reopened.receipt_for_envelope(peer, packet), Some(id));
        });
    }
}
