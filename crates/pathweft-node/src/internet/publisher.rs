//! Per-packet durable publication state. Only encrypted envelopes and timers
//! go to disk. Control owners resubmit the same id and body after restart.
use super::{
    connector::{DirectConnector, HandshakeRefused, RelayConnector},
    core_adapter::CoreAuthSigner,
    relay_session::{NostrSigner, Reply, Session},
    retry::{Outcome, Schedule, Status},
    service::{QueuedControl, Worker},
};
use crate::outbox::DeliveryState;
use anyhow::{Result, ensure};
use pathweft_core::{
    Envelope, NodeId,
    internet::{carrier, nip59, records::Body},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub struct Target {
    pub relays: Vec<String>,
    pub recipient: [u8; 32],
    pub signer: Zeroizing<[u8; 32]>,
}
pub struct Control {
    pub id: Uuid,
    pub target: Target,
    pub body: Body,
    pub expires: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageStatus {
    Pending,
    WaitingForRecipient,
    Delivered,
    SizeFailure,
    NoRelayAvailable,
}

/// 5E: how many group copies the bridge may show, newest messages first.
pub(crate) const GROUP_DELIVERIES: usize = 256;

/// What one publication pass reports to the bridge. `group_deliveries` is `None` with the D-87
/// setting off, so the bridge adds no new field then.
#[derive(Clone, Default)]
pub(super) struct Published {
    pub messages: BTreeMap<Uuid, MessageStatus>,
    pub group_deliveries: Option<BTreeMap<String, BTreeMap<NodeId, MessageStatus>>>,
}

/// A group copy's identity, from the group outbox: its message, its member and when it was made.
pub(crate) struct GroupCopy {
    pub message: [u8; 32],
    pub recipient: NodeId,
    pub created_at_ms: u64,
    pub seq: u64,
    pub finished: bool,
}

/// Join the journal's per-copy status to the group outbox rows. Only copies still undelivered
/// appear, newest messages first, at most [`GROUP_DELIVERIES`]. A copy whose row is gone is left
/// out. With internet groups off (D-87) nothing is read and `None` comes back.
///
/// The journal maps a Delivered or Expired group copy to Pending, so the `Delivered` check below
/// is only a guard.
fn group_deliveries(
    internet_groups: bool,
    book: &Book,
    copies: impl FnOnce() -> BTreeMap<Uuid, GroupCopy>,
) -> Option<BTreeMap<String, BTreeMap<NodeId, MessageStatus>>> {
    if !internet_groups {
        return None;
    }
    let copies = copies();
    let mut rows: Vec<_> = book
        .groups
        .iter()
        .filter_map(|(id, (_, status))| {
            let copy = copies.get(id)?;
            if copy.finished || *status == MessageStatus::Delivered {
                return None;
            }
            Some((copy, *id, *status))
        })
        .collect();
    rows.sort_by(|(a, ai, _), (b, bi, _)| {
        b.created_at_ms
            .cmp(&a.created_at_ms)
            .then(b.seq.cmp(&a.seq))
            .then(b.message.cmp(&a.message))
            .then(a.recipient.cmp(&b.recipient))
            .then(ai.cmp(bi))
    });
    rows.truncate(GROUP_DELIVERIES);
    let mut out: BTreeMap<String, BTreeMap<NodeId, MessageStatus>> = BTreeMap::new();
    for (copy, _, status) in rows {
        out.entry(hex::encode(copy.message))
            .or_default()
            .insert(copy.recipient, status);
    }
    Some(out)
}

// Virtual finish time of a six-token bucket. One token refills every four seconds.
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Budget {
    finish: u64,
    pause: u64,
    // Consecutive handshake refusals of this relay; it walks `refusal_pause` and a
    // successful connect clears it.
    #[serde(default)]
    refusals: u32,
}
/// A budget entry stays while its pause or finish is running, whatever the relay
/// list says: the Android side can take a relay out for a while and bring it back
/// after a re-check, and a rate-limit pause must survive that. A bare refusal
/// ladder stays only for a relay still in use.
fn keep_budget(url: &str, b: &Budget, now: u64, configured: &BTreeSet<String>) -> bool {
    b.finish > now || b.pause > now || (b.refusals > 0 && configured.contains(url))
}
impl Budget {
    fn available(self, now: u64) -> bool {
        now >= self.pause && self.finish <= now.saturating_add(20)
    }
    fn take(&mut self, now: u64) -> bool {
        if !self.available(now) {
            return false;
        }
        self.finish = self.finish.max(now).saturating_add(4);
        true
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Book {
    generation: u64,
    #[serde(skip)]
    group_pass: bool,
    #[serde(skip)]
    group_attempted: bool,
    #[serde(skip)]
    failed_connections: std::collections::BTreeSet<String>,
    #[serde(default)]
    packets: BTreeMap<Uuid, Uuid>,
    #[serde(default)]
    budgets: BTreeMap<String, Budget>,
    // Stable per-member delivery IDs survive local reseals.
    #[serde(default)]
    groups: BTreeMap<Uuid, (u64, MessageStatus)>,
    schedules: BTreeMap<Uuid, (Schedule, u64)>,
    probes: BTreeMap<Uuid, (Uuid, Envelope, u64)>,
    // 5B (A3): when each group control row may first go over the internet (fan-out spread).
    #[serde(default)]
    logs: BTreeMap<Uuid, u64>,
    /// Consecutive local failures (history or disk) to start each group copy's write. They back
    /// off without blaming a relay (5B-1 re-check L1); kept per copy, so one failing copy does not
    /// slow the others, and another copy's success does not reset it.
    #[serde(default)]
    local_failures: BTreeMap<Uuid, u32>,
    /// Test only: what each schedule is (group copy, reply, control, personal row, summary).
    #[cfg(any(test, feature = "test-support"))]
    #[serde(default)]
    kinds: BTreeMap<Uuid, String>,
    /// Test only: the member a group copy is addressed to.
    #[cfg(any(test, feature = "test-support"))]
    #[serde(default)]
    members: BTreeMap<Uuid, pathweft_core::NodeId>,
    /// Test only: publication outcomes, in order: (at, kind, member, relay host, outcome, detail).
    #[cfg(any(test, feature = "test-support"))]
    #[serde(default)]
    transitions: Vec<(
        u64,
        String,
        Option<pathweft_core::NodeId>,
        String,
        String,
        String,
    )>,
}
impl Book {
    fn can_dial(&self, op: &str) -> bool {
        !self.failed_connections.contains(op) && !(self.group_pass && self.group_attempted)
    }
    fn clamp_budgets(&mut self, now: u64) {
        for b in self.budgets.values_mut() {
            b.finish = b.finish.min(now.saturating_add(24));
            b.pause = b.pause.min(now.saturating_add(3600));
        }
    }
    fn group_packet(&mut self, id: Uuid, packet: Uuid) {
        if self.packets.insert(id, packet) != Some(packet) {
            self.schedules.remove(&id);
            self.probes.retain(|_, (parent, _, _)| *parent != id);
            self.groups.remove(&id);
            self.local_failures.remove(&id);
        }
    }
    fn finish_control(
        &self,
        id: Uuid,
        result: &Result<MessageStatus>,
        receipt: Option<&tokio::sync::watch::Sender<bool>>,
    ) -> bool {
        // A failed save can leave a complete schedule in memory only.
        // WaitingForRecipient alone can mean just one of two replicas.
        if result.is_err() || !self.schedules.get(&id).is_some_and(|s| s.0.complete()) {
            return false;
        }
        if let Some(tx) = receipt {
            tx.send_replace(true);
        }
        true
    }

    // The socket window rotates. Only changes to the approved destinations
    // should replace a schedule. publish skips operators outside this window.
    fn schedule(
        &mut self,
        id: Uuid,
        policy: &super::retry::RelaySelectionPolicy,
        urls: &[String],
        generation: u64,
        expires: u64,
    ) -> &mut Schedule {
        let ops = policy.select(urls);
        let fresh = Schedule::new(ops, generation, expires);
        if self
            .schedules
            .get(&id)
            .is_some_and(|(s, _)| s.operators() != fresh.operators())
        {
            self.schedules.remove(&id);
        }
        let (schedule, _) = self.schedules.entry(id).or_insert_with(|| (fresh, expires));
        schedule
    }

    fn expire_schedules(&mut self, now: u64) {
        self.schedules.retain(|_, (_, expiry)| *expiry > now);
        let schedules = &self.schedules;
        self.local_failures
            .retain(|id, _| schedules.contains_key(id));
    }

    pub async fn load(w: &Worker) -> Result<Self> {
        // Keyed on the worker generation only: an authorization change (new
        // invite, contact, expiry) must not reset other messages' replica
        // timers. A schedule whose operators changed is replaced in publish.
        let generation = w.endpoint.policy.number();
        let now = w.now();
        // `w.relays` holds the relays in use for this worker: the approved set
        // for this generation after the owner's selection filter, not the
        // per-item socket window that rotates through at most three of a
        // recipient's relays. A relay can still be missing here for a while.
        let configured: BTreeSet<String> = w.relays.keys().cloned().collect();
        w.endpoint
            .store
            .guarded(
                "publisher".into(),
                Some(w.endpoint.policy.clone()),
                move |b: &mut Self| {
                    if b.generation != generation {
                        *b = Self {
                            generation,
                            budgets: std::mem::take(&mut b.budgets),
                            ..Default::default()
                        };
                    }
                    b.clamp_budgets(now);
                    // A running pause or finish survives a relay leaving the list for a
                    // while; a bare refusal ladder does not.
                    b.budgets
                        .retain(|url, v| keep_budget(url, v, now, &configured));
                    b.expire_schedules(now);
                    b.probes.retain(|_, (_, _, expiry)| *expiry > now);
                    Ok(b.clone())
                },
            )
            .await
    }
    async fn save(&self, w: &Worker) -> Result<()> {
        let next = self.clone();
        w.endpoint
            .store
            .guarded(
                "publisher".into(),
                Some(w.endpoint.policy.clone()),
                move |b: &mut Self| {
                    *b = next;
                    Ok(())
                },
            )
            .await
    }
}

impl Worker {
    fn note(&self, failed: bool) {
        if failed {
            self.failures
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}
fn jitter() -> i8 {
    (Uuid::new_v4().as_bytes()[0] % 41) as i8 - 20
}
/// How long a relay that refused the handshake waits before the next dial.
/// The ladder grows with each consecutive refusal of that relay: 5, 10, 20,
/// 40, 60, 60, 60, 120, 300, 600 s and then 600 s again. A successful connect
/// resets it. A whole-second Retry-After can only make a step longer, never
/// past 60 s, so a relay cannot ask for more than the ladder gives; the jitter
/// spreads bursts over 1 to 5 s.
pub(super) fn refusal_pause(consecutive: u32, retry_after: Option<u64>, jitter: u8) -> u64 {
    const LADDER: [u64; 10] = [5, 10, 20, 40, 60, 60, 60, 120, 300, 600];
    let ladder = LADDER[(consecutive as usize).min(LADDER.len() - 1)];
    let asked = retry_after.unwrap_or(0).min(60);
    ladder.max(asked) + 1 + u64::from(jitter % 5)
}
/// The ladder step a refusal uses. If the previous pause ended more than 600 s
/// ago, the ladder starts again: a relay that was down hours ago is not still
/// refusing. A relay that refuses continuously dials within the pause's own
/// 600 s step, so it never resets by itself; a reset after a long sleep is fine.
pub(super) fn refusal_step(consecutive: u32, pause: u64, now: u64) -> u32 {
    if now > pause.saturating_add(600) {
        0
    } else {
        consecutive
    }
}
/// When the run loop should look again after one attempt. A refused handshake
/// waits for its whole pause; an ordinary Deferred retries in a second.
fn wake_after(now: u64, result: &Outcome, paused: Option<u64>) -> Option<u64> {
    match result {
        Outcome::Deferred => Some(paused.unwrap_or_else(|| now.saturating_add(1))),
        _ => None,
    }
}

const KEEP_IDLE: u64 = 10;
const KEEP_TOTAL: u64 = 60;
/// How often a kept connection's mock clock is checked while it waits to close.
/// A real clock only changes with time, so the real build sleeps until the due
/// time instead.
#[cfg(test)]
const KEEP_POLL: std::time::Duration = std::time::Duration::from_millis(20);

struct Kept {
    id: u64,
    relay: String,
    key: [u8; 32],
    session: Session,
    idle: u64,
    total: u64,
    /// Monotonic deadline for the earlier of the idle and total times, so a
    /// backward wall-clock jump cannot keep the socket open longer.
    expires: tokio::time::Instant,
    /// Wakes the entry's timer when the entry is taken or evicted.
    done: Arc<tokio::sync::Notify>,
}
/// Publish connections kept for a short while, keyed by relay and login key.
/// Only one contact's items ever use one entry. At most two wait at once; a
/// third closes the oldest. A timer closes each when its idle or total time ends,
/// when the generation is cancelled, whichever comes first.
#[derive(Default, Clone)]
pub(super) struct KeptSessions {
    entries: Arc<std::sync::Mutex<Vec<Kept>>>,
    next: Arc<std::sync::atomic::AtomicU64>,
}
impl KeptSessions {
    fn take(&self, now: u64, relay: &str, key: [u8; 32]) -> Option<(Session, u64)> {
        let mut entries = self.entries.lock().unwrap();
        let mono = tokio::time::Instant::now();
        entries.retain(|k| now < k.idle.min(k.total) && mono < k.expires);
        let i = entries
            .iter()
            .position(|k| k.relay == relay && k.key == key)?;
        let kept = entries.remove(i);
        kept.done.notify_one();
        Some((kept.session, kept.total))
    }
    fn keep(
        &self,
        now: u64,
        Kept {
            id,
            relay,
            key,
            session,
            idle,
            total,
            expires,
            done,
        }: Kept,
        clock: fn() -> u64,
        mut policy: super::relay_pool::Generation,
    ) {
        {
            let mut entries = self.entries.lock().unwrap();
            let mono = tokio::time::Instant::now();
            entries.retain(|k| now < k.idle.min(k.total) && mono < k.expires);
            while entries.len() >= 2 {
                let oldest = entries
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, k)| (k.total, k.id))
                    .map(|(i, _)| i)
                    .unwrap();
                entries.remove(oldest).done.notify_one();
            }
            entries.push(Kept {
                id,
                relay,
                key,
                session,
                idle,
                total,
                expires,
                done: done.clone(),
            });
        }
        let entries = self.entries.clone();
        tokio::spawn(async move {
            loop {
                // A taken or replaced entry ends its timer early instead of
                // leaving one behind for every reuse.
                if !entries.lock().unwrap().iter().any(|k| k.id == id) {
                    return;
                }
                let mono = tokio::time::Instant::now();
                if mono >= expires {
                    break;
                }
                let now = clock();
                let deadline = idle.min(total);
                if now >= deadline {
                    break;
                }
                let wait = std::time::Duration::from_secs(deadline - now)
                    .min(expires.checked_duration_since(mono).unwrap_or_default());
                #[cfg(test)]
                let wait = wait.min(KEEP_POLL);
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = done.notified() => return,
                    _ = policy.cancelled() => break,
                }
            }
            entries.lock().unwrap().retain(|k| k.id != id);
        });
    }
}
struct Publication<'a> {
    // Only the first possible write of a group copy changes cancelability.
    group: Option<Arc<crate::node::internet::GroupRow>>,
    id: Uuid,
    target: &'a Target,
    body: Body,
    expires: u64,
    guard: Arc<dyn Fn() -> bool + Send + Sync>,
    move_out: Option<(Uuid, NodeId, Uuid, bool)>,
}

impl Worker {
    fn take_kept(&self, relay: &str, key: [u8; 32]) -> Option<(Session, u64)> {
        self.kept.take(self.now(), relay, key)
    }
    fn keep_session(&self, relay: &str, key: [u8; 32], session: Session, total: Option<u64>) {
        let now = self.now();
        // Reuse may extend the idle time but never the 60 s total.
        let total = total
            .unwrap_or_else(|| now.saturating_add(KEEP_TOTAL))
            .min(now.saturating_add(KEEP_TOTAL));
        if now >= total {
            return;
        }
        let entry = Kept {
            id: self
                .kept
                .next
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            relay: relay.to_owned(),
            key,
            session,
            idle: now.saturating_add(KEEP_IDLE),
            total,
            expires: tokio::time::Instant::now()
                + std::time::Duration::from_secs(total.saturating_sub(now).min(KEEP_IDLE)),
            done: Arc::new(tokio::sync::Notify::new()),
        };
        self.kept.keep(
            now,
            entry,
            self.endpoint.clock,
            self.endpoint.policy.clone(),
        );
    }
    async fn publish(&self, book: &mut Book, item: Publication<'_>) -> Result<MessageStatus> {
        let Publication {
            group,
            id,
            target,
            body,
            expires,
            guard,
            move_out,
        } = item;
        let generation = self.endpoint.policy.number();
        let schedule = book.schedule(id, &self.selection, &target.relays, generation, expires);
        schedule.timeouts(self.now(), jitter());
        let due = schedule.due(self.now());
        let body = Arc::new(body);
        for op in due {
            if !(guard)() || !self.endpoint.current() || self.now() >= expires {
                break;
            }
            if !target.relays.contains(&op) {
                continue;
            }
            let Some(relay) = self.relays.get(&op) else {
                continue;
            };
            let budget = book.budgets.get(&op).copied().unwrap_or_default();
            if !budget.available(self.now()) {
                self.publication_due.fetch_min(
                    budget.pause.max(budget.finish.saturating_sub(20)),
                    std::sync::atomic::Ordering::Relaxed,
                );
                continue;
            }
            // Bound head-of-line blocking to one dial per group pass,
            // including recovery. Yield to controls, receipts and personal rows.
            if !book.can_dial(&op) {
                if !book.failed_connections.contains(&op) {
                    self.wake.notify_one();
                }
                continue;
            }
            let mut remaining = budget;
            let schedule = &mut book.schedules.get_mut(&id).unwrap().0;
            if schedule.complete() {
                break;
            }
            let now = self.now();
            let permit = super::service::CRYPTO.acquire().await?;
            let signer = target.signer.clone();
            let recipient = target.recipient;
            let body = body.clone();
            let gift = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                nip59::wrap(&signer, &recipient, &body, now)
            })
            .await?;
            let Ok(gift) = gift else {
                // Invalid key material is not evidence of a relay size limit.
                return Ok(MessageStatus::NoRelayAvailable);
            };
            let event = serde_json::from_str(gift.event_json()?)?;
            if relay.limits.command(&event).is_err() {
                schedule.oversized(&op);
                book.save(self).await?;
                continue;
            }
            let event_id = hex::encode(gift.id);
            let signer = CoreAuthSigner::new(target.signer.clone())?;
            // Start the replica timer when the write starts, not before the
            // crypto queue wait.
            schedule.begin(&op, event_id.clone(), generation, self.now(), true)?;
            book.save(self).await?;
            book.group_attempted |= book.group_pass;
            let mut connected = false;
            let mut local_error = false;
            let mut started = false;
            #[cfg(any(test, feature = "test-support"))]
            let mut detail = String::new();
            // Test only: the short word for how this attempt got its connection.
            #[cfg(any(test, feature = "test-support"))]
            let mut via = "";
            let mut refusal = None;
            let mut kept: Option<(Session, Option<u64>)> = None;
            let attempt = tokio::time::timeout(std::time::Duration::from_secs(15), async {
                // A kept entry is for this relay and this login key only, so no
                // two contacts ever share one connection.
                let (mut session, mut total) = match self.take_kept(&op, signer.pubkey()) {
                    Some((session, total)) => {
                        // A kept connection is already established.
                        connected = true;
                        #[cfg(any(test, feature = "test-support"))]
                        {
                            via = "reused";
                        }
                        (session, Some(total))
                    }
                    None => {
                        let connection = match DirectConnector
                            .connect(
                                &relay.address,
                                signer.pubkey(),
                                self.endpoint.policy.clone(),
                            )
                            .await
                        {
                            Ok(connection) => connection,
                            Err(error) => {
                                #[cfg(any(test, feature = "test-support"))]
                                {
                                    detail = format!("connect {}", fixed_detail(&error));
                                }
                                return Err(error);
                            }
                        };
                        connected = true;
                        self.endpoint.node.telemetry_handle().record_relay_connect();
                        remaining.refusals = 0;
                        (Session::new(connection), None)
                    }
                };
                session.publish_limits = relay.limits;
                let valid = guard.clone();
                let endpoint = self.endpoint.clone();
                session.write_guard = Some(Box::new(move || {
                    endpoint.current() && (endpoint.clock)() < expires && valid()
                }));
                // Charge one publication, including any auth replay, before
                // making a queued copy non-cancellable.
                if !self.endpoint.current()
                    || !guard()
                    || self.now() >= expires
                    || !remaining.take(self.now())
                {
                    return Ok(Outcome::Deferred);
                }
                if let Some(copy) = group.clone() {
                    let node = self.endpoint.node.clone();
                    // A local error (history or disk) is not the relay's fault: refund the token
                    // and back off locally instead of counting a relay failure (5A re-check B
                    // L1), and without dialling again every second (5B-1 review B M1).
                    let start = tokio::task::spawn_blocking(move || node.start_group_write(&copy))
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|r| r);
                    match start {
                        Ok(true) => started = true,
                        Ok(false) => {
                            remaining = budget;
                            return Ok(Outcome::Deferred);
                        }
                        Err(_) => {
                            remaining = budget;
                            local_error = true;
                            return Ok(Outcome::Deferred);
                        }
                    }
                }
                // A kept socket may be half-open (for example after a network
                // change). Give it at most 5 s, then redial like any other
                // reused-session failure.
                let first = if total.is_some() {
                    match tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        session.publish(event.clone(), &signer, &self.input()),
                    )
                    .await
                    {
                        Ok(reply) => reply,
                        Err(_) => Err(anyhow::anyhow!("reused deadline")),
                    }
                } else {
                    session.publish(event.clone(), &signer, &self.input()).await
                };
                let reply = match first {
                    Ok(reply) => reply,
                    // A kept connection that failed before the relay answered
                    // the event gets one fresh connection and the same event
                    // again, inside this attempt. The token was charged and the
                    // group write started already, so neither is repeated.
                    Err(e) if total.is_some() => {
                        #[cfg(any(test, feature = "test-support"))]
                        {
                            detail = format!("publish {}", fixed_detail(&e));
                            if !session.failure_detail().is_empty() {
                                detail = format!("publish {}", session.failure_detail());
                            }
                        }
                        if !self.endpoint.current() || !guard() || self.now() >= expires {
                            return Err(e);
                        }
                        // If this dial is refused, the token stays charged on
                        // purpose: the event may already have been written to
                        // the old socket, so it is not a free retry.
                        connected = false;
                        let connection = match DirectConnector
                            .connect(
                                &relay.address,
                                signer.pubkey(),
                                self.endpoint.policy.clone(),
                            )
                            .await
                        {
                            Ok(connection) => connection,
                            Err(error) => {
                                #[cfg(any(test, feature = "test-support"))]
                                {
                                    detail = format!("connect {}", fixed_detail(&error));
                                }
                                return Err(error);
                            }
                        };
                        connected = true;
                        self.endpoint.node.telemetry_handle().record_relay_connect();
                        remaining.refusals = 0;
                        #[cfg(any(test, feature = "test-support"))]
                        {
                            via = "redialled";
                        }
                        let mut fresh = Session::new(connection);
                        fresh.publish_limits = relay.limits;
                        let valid = guard.clone();
                        let endpoint = self.endpoint.clone();
                        fresh.write_guard = Some(Box::new(move || {
                            endpoint.current() && (endpoint.clock)() < expires && valid()
                        }));
                        let reply = match fresh.publish(event, &signer, &self.input()).await {
                            Ok(reply) => reply,
                            Err(error) => {
                                #[cfg(any(test, feature = "test-support"))]
                                {
                                    detail = format!("publish {}", fixed_detail(&error));
                                    if !fresh.failure_detail().is_empty() {
                                        detail = format!("publish {}", fresh.failure_detail());
                                    }
                                }
                                return Err(error);
                            }
                        };
                        // The fresh connection carries the answer and starts its own total.
                        session = fresh;
                        total = None;
                        reply
                    }
                    Err(e) => {
                        #[cfg(any(test, feature = "test-support"))]
                        {
                            detail = format!("publish {}", fixed_detail(&e));
                            if !session.failure_detail().is_empty() {
                                detail = format!("publish {}", session.failure_detail());
                            }
                        }
                        return Err(e);
                    }
                };
                let accepted = reply == Reply::Accepted;
                #[cfg(any(test, feature = "test-support"))]
                if !accepted {
                    let why = session.failure_detail();
                    detail = format!("publish {}", if why.is_empty() { "no-ok" } else { &why });
                }
                let outcome = match reply {
                    Reply::Accepted => Outcome::Accepted,
                    Reply::Permanent => Outcome::Permanent,
                    _ => Outcome::Transient {
                        retry_after: session.retry_after,
                    },
                };
                if accepted {
                    kept = Some((session, total));
                }
                Ok(outcome)
            })
            .await;
            #[cfg(any(test, feature = "test-support"))]
            if attempt.is_err() {
                detail = "deadline".into();
            }
            let result = match attempt {
                Ok(Ok(result)) => result,
                Ok(Err(e)) => {
                    // Only a relay asking us to wait is not a failure. DNS, TCP,
                    // TLS, a closed socket or any other handshake status keep
                    // the ordinary counted back-off.
                    refusal = e.downcast_ref::<HandshakeRefused>().copied();
                    if refusal.is_some() {
                        Outcome::Deferred
                    } else {
                        Outcome::Transient { retry_after: 0 }
                    }
                }
                Err(_) => Outcome::Transient { retry_after: 0 },
            };
            let telemetry = self.endpoint.node.telemetry_handle();
            if refusal.is_some_and(|r| r.status == 429) {
                telemetry.record_relay_429();
            }
            if matches!(result, Outcome::Transient { .. } | Outcome::Permanent) {
                telemetry.record_relay_pub_fail();
            }
            let kept_session = kept.is_some();
            if let Some((session, total)) = kept {
                self.keep_session(&op, signer.pubkey(), session, total);
            }
            if connected && !kept_session {
                telemetry.record_relay_disconnect();
            }
            if !connected && refusal.is_none() {
                book.failed_connections.insert(op.clone());
            }
            if started {
                book.local_failures.remove(&id);
            }
            let result = if local_error {
                let failures = book.local_failures.entry(id).or_default();
                let delay = [30, 120, 600, 1800, 7200, 21600][(*failures as usize).min(5)];
                *failures = failures.saturating_add(1);
                let until = self.now().saturating_add(delay);
                self.publication_due
                    .fetch_min(until, std::sync::atomic::Ordering::Relaxed);
                // Every replica of this copy waits; none is blamed, whatever the clock says.
                book.budgets.insert(op.clone(), remaining);
                book.schedules
                    .get_mut(&id)
                    .unwrap()
                    .0
                    .local_failure(&op, &event_id, generation, until);
                book.save(self).await?;
                break;
            } else {
                result
            };
            let mut paused = None;
            if let Some(r) = refusal {
                let jitter = Uuid::new_v4().as_bytes()[1];
                let step = refusal_step(remaining.refusals, remaining.pause, self.now());
                let until = self
                    .now()
                    .saturating_add(refusal_pause(step, r.retry_after, jitter));
                remaining.pause = remaining.pause.max(until);
                remaining.refusals = step.saturating_add(1);
                paused = Some(until);
            }
            if let Outcome::Transient { retry_after } = &result
                && *retry_after > 0
            {
                remaining.pause = self.now().saturating_add((*retry_after).min(3600));
            }
            if let Some(wake) = wake_after(self.now(), &result, paused) {
                self.publication_due
                    .fetch_min(wake, std::sync::atomic::Ordering::Relaxed);
            }
            book.budgets.insert(op.clone(), remaining);
            // Test only: the detail of this attempt, prefixed with how it got its
            // connection ("reused" or "redialled"), also when the reply was accepted.
            #[cfg(any(test, feature = "test-support"))]
            let detail = if via.is_empty() {
                detail
            } else if detail.is_empty() {
                via.to_string()
            } else {
                format!("{via} {detail}")
            };
            // Record what the relay said before honouring a guard flip, so an
            // accepted write is not repeated by the next generation's retry.
            #[cfg(any(test, feature = "test-support"))]
            let recorded = (
                self.now(),
                book.kinds
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| "other".into()),
                book.members.get(&id).copied(),
                host_of(&op),
                match &result {
                    Outcome::Accepted => "accepted",
                    Outcome::Deferred => "deferred",
                    Outcome::Transient { .. } => "transient",
                    Outcome::Permanent => "permanent",
                }
                .to_string(),
                detail,
            );
            let now = self.now();
            let schedule = &mut book.schedules.get_mut(&id).unwrap().0;
            let was_accepted = schedule.any_accepted();
            schedule.result(&op, &event_id, generation, now, result, jitter());
            let first_accepted = !was_accepted && schedule.any_accepted();
            if first_accepted && let Some((msg_id, contact, envelope_id, test)) = move_out {
                if test {
                    // delivery check (D-101): noted here, before the save below, because a
                    // receipt can come at once and the row would end with its way unknown.
                    self.endpoint.node.check_internet_published(msg_id, now);
                }
                self.endpoint
                    .node
                    .note_internet_move_out(msg_id, contact, envelope_id, test);
            }
            #[cfg(any(test, feature = "test-support"))]
            book.transitions.push(recorded);
            book.save(self).await?;
            if !self.endpoint.current() || !guard() {
                break;
            }
        }
        let schedule = &book.schedules[&id].0;
        Ok(match schedule.status(self.now()) {
            Status::WaitingForRecipient => MessageStatus::WaitingForRecipient,
            _ if schedule.size_failure() => MessageStatus::SizeFailure,
            Status::NeedsExchange => MessageStatus::NoRelayAvailable,
            _ => MessageStatus::Pending,
        })
    }

    pub(super) async fn outbound(&self, controls: &mut Vec<QueuedControl>) -> Result<Published> {
        let mut book = Book::load(self).await?;
        let mut status = BTreeMap::new();
        let mut finished = vec![];
        for queued in controls.iter() {
            let control = &queued.control;
            #[cfg(any(test, feature = "test-support"))]
            book.kinds.insert(control.id, "control".into());
            let receipt = queued.published.clone();
            let live = move || receipt.as_ref().is_none_or(|tx| !tx.is_closed());
            if !live() {
                finished.push(control.id);
                continue;
            }
            if control.expires <= self.now() {
                continue;
            }
            // One failing item must not starve the rest of this pass.
            let Ok(body) = Body::parse(&control.body.encode()) else {
                finished.push(control.id);
                continue;
            };
            let published = self
                .publish(
                    &mut book,
                    Publication {
                        group: None,
                        id: control.id,
                        target: &control.target,
                        body,
                        expires: control.expires,
                        guard: Arc::new(live),
                        move_out: None,
                    },
                )
                .await;
            self.note(published.is_err());
            if book.finish_control(control.id, &published, queued.published.as_ref()) {
                finished.push(control.id)
            }
        }
        controls.retain(|q| q.control.expires > self.now() && !finished.contains(&q.control.id));
        finished.clear();
        for (packet, expires, group) in self.endpoint.replies(vec![]).await? {
            #[cfg(any(test, feature = "test-support"))]
            book.kinds.insert(
                packet.id,
                if group.is_some() {
                    "group receipt"
                } else {
                    "personal reply"
                }
                .into(),
            );
            let peer = packet.destination;
            let Some(target) = self.target(peer) else {
                finished.push(packet.id);
                continue;
            };
            let node = self.endpoint.node.clone();
            let Ok(carrier) = carrier::encode_carrier(&packet) else {
                finished.push(packet.id);
                continue;
            };
            let published = self
                .publish(
                    &mut book,
                    Publication {
                        group: None,
                        id: packet.id,
                        target: &target,
                        body: Body::Data(carrier),
                        expires,
                        guard: Arc::new(move || {
                            node.internet_peer(peer).is_some()
                                && group.is_none_or(|g| node.internet_group(g, peer))
                        }),
                        move_out: None,
                    },
                )
                .await;
            self.note(published.is_err());
            if book
                .schedules
                .get(&packet.id)
                .is_some_and(|s| s.0.complete())
            {
                finished.push(packet.id)
            }
        }
        if !finished.is_empty() {
            self.endpoint.replies(finished).await?;
        }
        let mut rows = self.endpoint.node.internet_rows();
        // E-95: publishing takes seconds, so test messages go last among the personal rows.
        // Group copies still go out after them.
        crate::outbox::Outbox::own_first(&mut rows);
        let seen: std::collections::HashSet<Uuid> = rows.iter().map(|r| r.packet.id).collect();
        let mut groups = self.endpoint.node.internet_group_rows();
        groups.retain(|r| r.expires > self.now());
        let live = self.endpoint.node.live_group_deliveries(self.now());
        book.packets.retain(|id, _| live.contains(id));
        book.groups.retain(|id, _| live.contains(id));
        let logs = self.endpoint.node.internet_log_rows();
        let now_ms = self.now().saturating_mul(1000);
        book.logs.retain(|id, _| {
            logs.iter()
                .any(|r| r.packet.id == *id && r.internet_log_live(now_ms))
        });
        book.probes.retain(|_, (parent, _, _)| {
            live.contains(parent)
                || rows
                    .iter()
                    .any(|r| r.packet.id == *parent && r.internet_live(now_ms))
                || logs
                    .iter()
                    .any(|r| r.packet.id == *parent && r.internet_log_live(now_ms))
        });
        for row in rows {
            let id = row.message_id();
            #[cfg(any(test, feature = "test-support"))]
            book.kinds.insert(row.packet.id, "personal row".into());
            // A message written while this pass runs does not wait behind the tests left.
            if crate::outbox::Outbox::test_waits(&row, &self.endpoint.node.internet_rows(), &seen) {
                self.publication_due
                    .fetch_min(self.now(), std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            if row.state == DeliveryState::Delivered {
                status.insert(id, MessageStatus::Delivered);
                continue;
            }
            if !row.internet_live(self.now().saturating_mul(1000)) {
                continue;
            }
            let Some(target) = self.target(row.packet.destination) else {
                status.insert(id, MessageStatus::NoRelayAvailable);
                continue;
            };
            let endpoint = self.endpoint.clone();
            let packet = row.packet.clone();
            let guard = Arc::new(move || {
                endpoint.node.internet_peer(packet.destination).is_some()
                    && endpoint
                        .node
                        .internet_eligible(&packet, (endpoint.clock)().saturating_mul(1000))
            });
            let expires = row.lifetime().0 / 1000;
            status.insert(id, MessageStatus::Pending);
            match self.row(&mut book, &row, &target, guard, expires).await {
                Ok(state) => {
                    // delivery check (D-94): note the first internet publication for the
                    // check log (the node otherwise never learns this time).
                    if state == MessageStatus::WaitingForRecipient {
                        self.endpoint.node.check_internet_published(id, self.now());
                    }
                    status.insert(id, state);
                }
                Err(_) => self.note(true),
            }
        }
        // A pass serves controls and receipts, then personal rows, then group rows.
        book.group_pass = true;
        groups.sort_by_cached_key(|_| Uuid::new_v4());
        for row in groups {
            let peer = row.packet.destination;
            let id = row.delivery;
            #[cfg(any(test, feature = "test-support"))]
            {
                book.kinds.insert(id, "group copy".into());
                book.members.insert(id, peer);
            }
            let node = self.endpoint.node.clone();
            if !node.group_due(&row) {
                continue;
            }
            book.group_packet(id, row.packet.id);
            let due = book
                .groups
                .entry(id)
                .or_insert_with(|| {
                    (
                        self.now()
                            .saturating_add(self.endpoint.routes.group_delay()),
                        MessageStatus::Pending,
                    )
                })
                .0;
            if self.now() < due {
                self.publication_due
                    .fetch_min(due, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            let Some(target) = self.target(peer) else {
                book.groups.get_mut(&id).unwrap().1 = MessageStatus::NoRelayAvailable;
                continue;
            };
            let check = row.clone();
            let guard: Arc<dyn Fn() -> bool + Send + Sync> =
                Arc::new(move || node.group_due(&check));
            let expires = row.expires;
            let body = Body::Data(carrier::encode_carrier(&row.packet)?);
            let node = &self.endpoint.node;
            let published = self
                .publish(
                    &mut book,
                    Publication {
                        group: Some(Arc::new(row.clone())),
                        id,
                        target: &target,
                        body,
                        expires,
                        guard: guard.clone(),
                        move_out: None,
                    },
                )
                .await;
            if let Ok(state) = published {
                book.groups.get_mut(&id).unwrap().1 = state;
            } else {
                self.note(true);
                continue;
            }
            if !guard() {
                continue;
            }
            if let Some(probe) = book.schedules.get_mut(&id).unwrap().0.probe(self.now()) {
                book.probes.retain(|_, (parent, _, _)| *parent != id);
                for packet in node.group_probes(&row, probe)? {
                    book.probes.insert(packet.id, (id, packet, expires));
                }
                book.save(self).await?;
            }
            self.publish_probes(&mut book, id, &target, guard, expires)
                .await?;
        }
        // 5B (A3): pinned-contact group control rows (membership), after copies. They keep their
        // local schedule; this is their internet one. Not part of the bridge's message status.
        for row in logs {
            let id = row.packet.id;
            #[cfg(any(test, feature = "test-support"))]
            book.kinds.insert(id, "control".into());
            // A row already published once keeps its place under the cap (5B-2 review 5).
            let counted = book.logs.contains_key(&id);
            if !self.endpoint.node.internet_log_due_as(id, now_ms, counted) {
                continue;
            }
            let due = *book.logs.entry(id).or_insert_with(|| {
                // First internet publication: count it against the pair's hourly cap (A5).
                self.endpoint.node.count_internet_log(id);
                self.now()
                    .saturating_add(self.endpoint.routes.group_delay())
            });
            if self.now() < due {
                self.publication_due
                    .fetch_min(due, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            let Some(target) = self.target(row.packet.destination) else {
                continue;
            };
            let endpoint = self.endpoint.clone();
            let guard: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
                endpoint
                    .node
                    .internet_log_due_as(id, (endpoint.clock)().saturating_mul(1000), true)
            });
            let expires = row.lifetime().0 / 1000;
            if self
                .row(&mut book, &row, &target, guard, expires)
                .await
                .is_err()
            {
                self.note(true);
            }
        }
        // 5B (A2): one-shot sends (group summaries), lowest priority. No receipt query and no
        // redelivery: an item leaves once its replicas are written, its guard fails or it expires.
        for send in self.endpoint.node.internet_sends(self.now()) {
            let peer = send.packet.destination;
            let id = send.packet.id;
            #[cfg(any(test, feature = "test-support"))]
            book.kinds.insert(
                id,
                if send.group.is_some() {
                    "summary"
                } else {
                    "direct"
                }
                .into(),
            );
            let node = self.endpoint.node.clone();
            let (Some(target), Ok(carrier)) =
                (self.target(peer), carrier::encode_carrier(&send.packet))
            else {
                node.finish_internet_send(id);
                continue;
            };
            let check = node.clone();
            let item = send.clone();
            let guard: Arc<dyn Fn() -> bool + Send + Sync> =
                Arc::new(move || check.internet_send_due(&item));
            let published = self
                .publish(
                    &mut book,
                    Publication {
                        group: None,
                        id,
                        target: &target,
                        body: Body::Data(carrier),
                        expires: send.expires,
                        guard: guard.clone(),
                        move_out: None,
                    },
                )
                .await;
            self.note(published.is_err());
            if !guard() || book.schedules.get(&id).is_some_and(|s| s.0.complete()) {
                node.finish_internet_send(id);
            }
        }
        ensure!(self.endpoint.current(), "stale");
        book.save(self).await?;
        super::service::save_internet_pacing(&self.endpoint.store, &self.endpoint.node).await;
        // 5E: join the journal's per-copy status to the group outbox. With D-87 off the bridge
        // gets no new field at all. Read only: a status poll never writes the disk.
        let node = self.endpoint.node.clone();
        let now = self.now();
        let group_deliveries = group_deliveries(self.internet_groups, &book, || {
            let wanted: BTreeSet<Uuid> = book.groups.keys().copied().collect();
            node.group_delivery_copies(&wanted, now)
        });
        Ok(Published {
            messages: status,
            group_deliveries,
        })
    }

    /// Publish one outbox row and its receipt probes.
    async fn row(
        &self,
        book: &mut Book,
        row: &crate::outbox::Entry,
        target: &Target,
        guard: Arc<dyn Fn() -> bool + Send + Sync>,
        expires: u64,
    ) -> Result<MessageStatus> {
        let parent = row.packet.id;
        let move_out = row.move_class().map(|class| {
            (
                row.message_id(),
                row.packet.destination,
                row.packet.id,
                class == crate::outbox::MoveClass::Check,
            )
        });
        let state = self
            .publish(
                book,
                Publication {
                    group: None,
                    id: parent,
                    target,
                    body: Body::Data(carrier::encode_carrier(&row.packet)?),
                    expires,
                    guard: guard.clone(),
                    move_out,
                },
            )
            .await?;
        if !guard() {
            return Ok(state);
        }
        {
            if let Some(probe) = book.schedules.get_mut(&parent).unwrap().0.probe(self.now()) {
                // Supersede unacknowledged probes after a long offline
                // interval. Only this interval's recovery should run.
                book.probes.retain(|_, (owner, _, _)| *owner != parent);
                for packet in self
                    .endpoint
                    .node
                    .internet_probe(row, probe, self.now().saturating_mul(1000))
                    .await?
                {
                    book.probes.insert(packet.id, (parent, packet, expires));
                }
                book.save(self).await?;
            }
            self.publish_probes(book, parent, target, guard, expires)
                .await?;
        }
        Ok(state)
    }
    async fn publish_probes(
        &self,
        book: &mut Book,
        parent: Uuid,
        target: &Target,
        guard: Arc<dyn Fn() -> bool + Send + Sync>,
        expires: u64,
    ) -> Result<()> {
        for (_, packet, _) in book
            .probes
            .values()
            .filter(|(owner, _, _)| *owner == parent)
            .cloned()
            .collect::<Vec<_>>()
        {
            let published = self
                .publish(
                    book,
                    Publication {
                        group: None,
                        id: packet.id,
                        target,
                        body: Body::Data(carrier::encode_carrier(&packet)?),
                        expires,
                        guard: guard.clone(),
                        move_out: None,
                    },
                )
                .await;
            self.note(published.is_err());
            if book
                .schedules
                .get(&packet.id)
                .is_some_and(|s| s.0.complete())
            {
                book.probes.remove(&packet.id);
            }
        }
        Ok(())
    }
}

#[test]
fn rotating_socket_windows_preserve_acceptance_and_retry_deadlines() {
    let urls = vec!["a".to_owned(), "b".to_owned()];
    let policy = super::retry::RelaySelectionPolicy {
        custom_only: true,
        custom: urls.iter().cloned().collect(),
        defaults: Default::default(),
    };
    let mut book = Book::default();
    let id = Uuid::new_v4();
    let s = book.schedule(id, &policy, &urls, 1, 5000);
    s.begin("a", "one".into(), 1, 1, true).unwrap();
    s.result("a", "one", 1, 2, Outcome::Accepted, 0);
    s.begin("b", "two".into(), 1, 3, true).unwrap();
    s.result("b", "two", 1, 4, Outcome::Transient { retry_after: 600 }, 0);
    let mut restored: Book = serde_json::from_slice(&serde_json::to_vec(&book).unwrap()).unwrap();
    let next = restored.schedule(id, &policy, &urls, 1, 5000);
    assert_eq!(next.status(181), Status::WaitingForRecipient);
    assert!(next.due(603).is_empty());
    assert_eq!(next.due(604), ["b"]);
}

#[test]
fn confirmation_requires_complete_replication() {
    let id = Uuid::new_v4();
    let mut book = Book::default();
    let (tx, rx) = tokio::sync::watch::channel(false);
    let result = Ok(MessageStatus::WaitingForRecipient);
    assert!(!book.finish_control(id, &result, Some(&tx)));
    let mut schedule = Schedule::new(["a".into(), "b".into()], 1, 100);
    schedule.begin("a", "one".into(), 1, 1, true).unwrap();
    schedule.result("a", "one", 1, 2, Outcome::Accepted, 0);
    book.schedules.insert(id, (schedule, 100));
    assert!(!book.finish_control(id, &result, Some(&tx)));
    let second = &mut book.schedules.get_mut(&id).unwrap().0;
    second.begin("b", "two".into(), 1, 3, true).unwrap();
    second.result("b", "wrong", 1, 4, Outcome::Accepted, 0);
    assert!(!book.finish_control(id, &result, Some(&tx)));
    book.schedules
        .get_mut(&id)
        .unwrap()
        .0
        .result("b", "two", 1, 5, Outcome::Accepted, 0);
    let failed = Err(anyhow::anyhow!("save failed"));
    assert!(!book.finish_control(id, &failed, Some(&tx)));
    assert!(!*rx.borrow());
    assert!(book.finish_control(id, &result, Some(&tx)));
    drop(tx);
    assert!(*rx.borrow());
}

#[test]
fn accepted_control_is_due_again_only_after_its_hour_expires() {
    let urls = vec!["a".to_owned()];
    let policy = super::retry::RelaySelectionPolicy {
        custom_only: true,
        custom: urls.iter().cloned().collect(),
        defaults: Default::default(),
    };
    let mut book = Book::default();
    let id = Uuid::new_v4();
    let mut sent = vec![];
    for now in (1..=7201).step_by(60) {
        book.expire_schedules(now);
        let s = book.schedule(id, &policy, &urls, 1, now + 3600);
        if !s.due(now).is_empty() {
            sent.push(now);
            s.begin("a", "event".into(), 1, now, true).unwrap();
            s.result("a", "event", 1, now, Outcome::Accepted, 0);
        }
    }
    assert_eq!(sent, [1, 3601, 7201]);
}

#[test]
fn handshake_refusal_pauses_grow_cap_and_keep_retry_after() {
    assert_eq!(refusal_pause(0, None, 0), 6);
    assert_eq!(refusal_pause(1, None, 0), 11);
    assert_eq!(refusal_pause(2, None, 0), 21);
    assert_eq!(refusal_pause(3, None, 0), 41);
    for step in [4, 5, 6] {
        assert_eq!(refusal_pause(step, None, 0), 61);
    }
    assert_eq!(refusal_pause(7, None, 0), 121);
    assert_eq!(refusal_pause(8, None, 0), 301);
    assert_eq!(refusal_pause(9, None, 0), 601);
    assert_eq!(refusal_pause(99, None, 0), 601);
    // A whole-second Retry-After can only lengthen the pause, never past 60 s,
    // and never shortens a later ladder step.
    assert_eq!(refusal_pause(0, Some(30), 0), 31);
    assert_eq!(refusal_pause(0, Some(90), 0), 61);
    assert_eq!(refusal_pause(9, Some(90), 0), 601);
    // Jitter adds 1 to 5 s.
    assert_eq!(refusal_pause(0, None, 4), 10);
}

#[test]
fn an_unconfigured_relay_keeps_a_running_budget_but_not_a_bare_ladder() {
    let configured = BTreeSet::from(["in".to_owned()]);
    let paused = Budget {
        finish: 0,
        pause: 200,
        refusals: 3,
    };
    let finishing = Budget {
        finish: 200,
        pause: 0,
        refusals: 0,
    };
    let bare = Budget {
        finish: 0,
        pause: 0,
        refusals: 3,
    };
    assert!(keep_budget("out", &paused, 100, &configured));
    assert!(keep_budget("out", &finishing, 100, &configured));
    assert!(!keep_budget("out", &bare, 100, &configured));
    assert!(keep_budget("in", &bare, 100, &configured));
}

#[test]
fn an_old_refusal_ladder_starts_again() {
    // The pause ended 601 s ago: the first step, not the tenth.
    assert_eq!(refusal_step(9, 1000, 1601), 0);
    assert_eq!(refusal_pause(refusal_step(9, 1000, 1601), None, 0), 6);
    // The pause ended 599 s ago: the ladder continues.
    assert_eq!(refusal_step(9, 1000, 1599), 9);
    assert_eq!(refusal_pause(refusal_step(9, 1000, 1599), None, 0), 601);
}

#[test]
fn a_refused_handshake_wakes_at_the_pause_end_not_every_second() {
    let deferred = Outcome::Deferred;
    assert_eq!(wake_after(100, &deferred, Some(160)), Some(160));
    assert_eq!(wake_after(100, &deferred, None), Some(101));
    assert_eq!(
        wake_after(100, &Outcome::Transient { retry_after: 0 }, None),
        None
    );
    // The shortest pause is already longer than a one-second retry.
    let shortest = refusal_pause(0, None, 0);
    assert!(shortest > 1);
}

#[test]
fn group_internet_budget_refills_per_operator_and_pauses() {
    let mut a = Budget::default();
    for _ in 0..6 {
        assert!(a.take(10));
    }
    assert!(!a.take(13));
    assert!(Budget::default().take(13));
    assert!(a.take(14));
    assert!(!a.take(14));
    a.pause = 74;
    assert!(!a.take(73));
    assert!(a.take(74));
}

#[test]
fn group_internet_pass_bounds_clocks_and_reseal() {
    let mut book = Book::default();
    book.failed_connections.insert("a".into());
    assert!(!book.can_dial("a"));
    assert!(book.can_dial("b"));
    book.group_pass = true;
    book.group_attempted = true;
    assert!(!book.can_dial("b"));
    book.budgets.insert(
        "a".into(),
        Budget {
            finish: u64::MAX,
            pause: u64::MAX,
            refusals: 0,
        },
    );
    book.clamp_budgets(100);
    assert_eq!(book.budgets["a"].finish, 124);
    assert_eq!(book.budgets["a"].pause, 3700);
    let id = Uuid::new_v4();
    let packet = Uuid::new_v4();
    book.group_packet(id, packet);
    book.schedules.insert(id, (Schedule::default(), 1234));
    book.groups
        .insert(id, (7, MessageStatus::WaitingForRecipient));
    let mut next: Book = serde_json::from_slice(&serde_json::to_vec(&book).unwrap()).unwrap();
    assert!(next.can_dial("a"));
    next.group_packet(id, packet);
    assert_eq!(next.groups[&id], (7, MessageStatus::WaitingForRecipient));
    assert!(next.schedules.contains_key(&id));
    next.group_packet(id, Uuid::new_v4());
    assert!(!next.schedules.contains_key(&id));
    assert!(!next.groups.contains_key(&id));
}

#[cfg(test)]
fn person() -> NodeId {
    pathweft_core::Identity::generate()
        .unwrap()
        .public_key()
        .node_id()
}

#[cfg(test)]
fn group_copy(message: [u8; 32], recipient: NodeId, created_at_ms: u64) -> GroupCopy {
    GroupCopy {
        message,
        recipient,
        created_at_ms,
        seq: created_at_ms,
        finished: false,
    }
}

#[test]
fn group_deliveries_reports_each_status_and_never_delivered() {
    let member = person();
    let mut book = Book::default();
    let mut copies = BTreeMap::new();
    let statuses = [
        MessageStatus::Pending,
        MessageStatus::WaitingForRecipient,
        MessageStatus::NoRelayAvailable,
        MessageStatus::SizeFailure,
        MessageStatus::Delivered,
    ];
    for (i, status) in statuses.into_iter().enumerate() {
        let id = Uuid::new_v4();
        let message = [i as u8 + 1; 32];
        book.groups.insert(id, (0, status));
        copies.insert(id, group_copy(message, member, i as u64));
    }
    let out = group_deliveries(true, &book, || copies).unwrap();
    let row = |i: usize| out[&hex::encode([i as u8 + 1; 32])][&member];
    assert_eq!(row(0), MessageStatus::Pending);
    assert_eq!(row(1), MessageStatus::WaitingForRecipient);
    assert_eq!(row(2), MessageStatus::NoRelayAvailable);
    assert_eq!(row(3), MessageStatus::SizeFailure);
    // A delivery is known only from the group outbox, so the journal's Delivered never shows.
    assert_eq!(out.len(), 4);
    assert!(!out.contains_key(&hex::encode([5u8; 32])));
}

#[test]
fn group_deliveries_drops_a_finished_or_missing_copy() {
    let member = person();
    let mut book = Book::default();
    let mut copies = BTreeMap::new();
    let live = Uuid::new_v4();
    book.groups.insert(live, (0, MessageStatus::Pending));
    copies.insert(live, group_copy([1; 32], member, 1));
    let finished = Uuid::new_v4();
    book.groups.insert(finished, (0, MessageStatus::Pending));
    copies.insert(
        finished,
        GroupCopy {
            finished: true,
            ..group_copy([2; 32], member, 2)
        },
    );
    // A copy whose group outbox row is gone is not in `copies` at all.
    book.groups
        .insert(Uuid::new_v4(), (0, MessageStatus::Pending));
    let out = group_deliveries(true, &book, || copies).unwrap();
    assert_eq!(out.len(), 1);
    assert!(out.contains_key(&hex::encode([1u8; 32])));
}

#[test]
fn group_deliveries_keeps_the_newest_256_copies() {
    let mut book = Book::default();
    let mut copies = BTreeMap::new();
    for i in 0..300u64 {
        let id = Uuid::new_v4();
        let mut message = [0u8; 32];
        message[..8].copy_from_slice(&i.to_be_bytes());
        book.groups.insert(id, (0, MessageStatus::Pending));
        copies.insert(id, group_copy(message, person(), i));
    }
    let out = group_deliveries(true, &book, || copies).unwrap();
    let total: usize = out.values().map(BTreeMap::len).sum();
    assert_eq!(total, GROUP_DELIVERIES);
    let key = |i: u64| {
        let mut message = [0u8; 32];
        message[..8].copy_from_slice(&i.to_be_bytes());
        hex::encode(message)
    };
    // Newest messages first: the oldest 44 are gone, the newest is kept.
    assert!(!out.contains_key(&key(43)));
    assert!(out.contains_key(&key(44)));
    assert!(out.contains_key(&key(299)));
}

#[test]
fn group_deliveries_is_absent_with_internet_groups_off() {
    let member = person();
    let mut book = Book::default();
    let id = Uuid::new_v4();
    book.groups.insert(id, (0, MessageStatus::Pending));
    let mut read = false;
    let out = group_deliveries(false, &book, || {
        read = true;
        BTreeMap::from([(id, group_copy([1; 32], member, 1))])
    });
    assert!(out.is_none());
    assert!(!read, "nothing is read with the setting off");
}

#[cfg(any(test, feature = "test-support"))]
fn fixed_detail(error: &anyhow::Error) -> String {
    error
        .to_string()
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(48)
        .collect()
}

/// Test only: the relay host of a URL, for diagnostics that must not print URLs.
#[cfg(any(test, feature = "test-support"))]
pub fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
        .to_string()
}

/// Test only: a compact view of the publisher's saved book for the bridge test diagnostics:
/// relay budgets, open schedules with per-replica state, and the recorded publication outcomes.
#[cfg(any(test, feature = "test-support"))]
pub async fn book_report(
    store: &super::journal::Store,
    now: u64,
    names: &BTreeMap<pathweft_core::NodeId, &'static str>,
) -> Result<serde_json::Value> {
    let book = store
        .guarded("publisher".into(), None, |b: &mut Book| Ok(b.clone()))
        .await?;
    let budgets = book
        .budgets
        .iter()
        .map(|(url, budget)| (host_of(url), budget.pause.saturating_sub(now)))
        .collect::<BTreeMap<_, _>>();
    let mut schedules = vec![];
    for (id, (schedule, expires)) in &book.schedules {
        let detail = schedule.diagnostics(now);
        if detail["delivered"] == true || detail["cancelled"] == true || now >= *expires {
            continue;
        }
        let kind = book.kinds.get(id).cloned().unwrap_or_else(|| {
            if book.groups.contains_key(id) {
                "group copy".into()
            } else if book.logs.contains_key(id) {
                "control".into()
            } else {
                "other".into()
            }
        });
        let member = book
            .members
            .get(id)
            .and_then(|member| names.get(member))
            .copied()
            .unwrap_or("-");
        schedules.push(serde_json::json!({"kind":kind,"member":member,"detail":detail}));
    }
    let transitions = book
        .transitions
        .iter()
        .map(|(at, kind, member, host, outcome, detail)| {
            serde_json::json!({
                "at": at,
                "kind": kind,
                "member": member.and_then(|m| names.get(&m)).copied().unwrap_or("-"),
                "host": host,
                "outcome": outcome,
                "detail": detail,
            })
        })
        .collect::<Vec<_>>();
    Ok(serde_json::json!({"budgets":budgets,"schedules":schedules,"transitions":transitions}))
}

#[cfg(test)]
mod kept_tests {
    use super::*;
    use crate::internet::{
        connector::{ConnectorMode, DirectConnector, RelayConnector},
        lab::LabRelay,
        relay_pool::RelayPool,
        url_policy::ApprovedRelay,
    };

    #[tokio::test(start_paused = true)]
    async fn a_backward_clock_jump_does_not_extend_a_kept_session() {
        static CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);
        fn clock() -> u64 {
            CLOCK.load(std::sync::atomic::Ordering::Relaxed)
        }
        let relay = LabRelay::new().await;
        let pool = RelayPool::new(ConnectorMode::Direct, 1, "lab".into());
        let connection = DirectConnector
            .connect(&ApprovedRelay::lab(relay.port), [7; 32], pool.token())
            .await
            .unwrap();
        let kept = KeptSessions::default();
        let now = clock();
        let entry = Kept {
            id: kept.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            relay: "relay".into(),
            key: [7; 32],
            session: Session::new(connection),
            idle: now + KEEP_IDLE,
            total: now + KEEP_TOTAL,
            expires: tokio::time::Instant::now() + std::time::Duration::from_secs(KEEP_IDLE),
            done: Arc::new(tokio::sync::Notify::new()),
        };
        kept.keep(now, entry, clock, pool.token());
        // The wall clock jumps back an hour; the monotonic deadline still ends it.
        CLOCK.store(
            now.saturating_sub(3600),
            std::sync::atomic::Ordering::Relaxed,
        );
        tokio::time::advance(std::time::Duration::from_secs(KEEP_IDLE + 1)).await;
        assert!(kept.take(clock(), "relay", [7; 32]).is_none());
    }
}
