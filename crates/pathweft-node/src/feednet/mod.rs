//! Announcement feed exchange between nodes (Phase 2). Feeds travel by push
//! (forwarding a first-accepted item to every neighbour) and by catch-up sync
//! (list, then get in batches). See `docs/feeds-spec.md`, "Phase 2".
//!
//! The node keeps the follow list and held items in memory and saves them to
//! `following.json` (debounced). Only followed feeds are verified, stored or
//! forwarded. Every limit is node-wide, because a receiver cannot tell which
//! neighbour a request came from.

mod limits;
pub(crate) mod protocol;
#[cfg(test)]
mod tests;

pub(crate) use protocol::PREFIX;

use crate::feeds::{self, FeedPublisher, NodeFollows, encode_hex};
use crate::{EventSink, wire};
use anyhow::{Context, Result, anyhow, bail, ensure};
use limits::TokenBucket;
use pathweft_core::{
    FeedCard, FeedPostKind, FeedPublicKey, FeedStore, Identity, IngestOutcome,
    feed::{Arrival, MAX_FEED_HOPS, MAX_FEED_POST_BYTES, MAX_GET_NUMBERS, Offered},
    link::LinkAuthConfig,
};
use protocol::{MAX_LIST_NUMBERS, Outcome, Reply, Request, WireItem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::AsyncWrite,
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    task::{AbortHandle, JoinSet},
    time::{Instant, MissedTickBehavior, interval, sleep, timeout},
};

/// Feeds are exchanged with at most this many neighbours.
pub const MAX_NEIGHBOURS: usize = 16;
/// A node catches up from at most this many relays.
pub const MAX_SYNC_FROM: usize = 8;
const MIN_SYNC_SECS: u64 = 30;
const MAX_SYNC_SECS: u64 = 86_400;
const DEFAULT_SYNC_SECS: u64 = 300;
/// Concurrent feed exchanges in each direction are bounded together.
const MAX_CONCURRENT_EXCHANGES: usize = 8;
const REQUESTS_PER_SECOND: f64 = 40.0;
const REQUEST_BURST: f64 = 80.0;
const SYNC_FEEDS_PER_ROUND: usize = 8;
const SAVE_DEBOUNCE_MS: u64 = 5_000;
const HOUSEKEEPING_MS: u64 = 10_000;
const FORWARD_QUEUE: usize = 256;
/// Waits before the first, second and third retry of a failed push to one
/// neighbour (owner choice, 4 December 2026). After the third retry the push is given up.
const PUSH_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(8),
    Duration::from_secs(30),
];
/// A first-accepted item to forward, with the neighbours it was accepted for.
struct ForwardJob {
    item: Arc<QueuedItem>,
    neighbours: Vec<(SocketAddr, Arc<()>)>,
}

struct QueuedItem {
    feed: FeedPublicKey,
    number: u64,
    // Retain one node-wide queue slot until every neighbour has taken the job.
    _slot: OwnedSemaphorePermit,
}
const SYNC_QUEUE: usize = 2 * MAX_NEIGHBOURS;
/// One inbound exchange may take this long to write its reply. The shared 2-second
/// limit on reading the first frame is in the node's connection handler.
const EXCHANGE_TIMEOUT: Duration = protocol::EXCHANGE_TIMEOUT;

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn default_sync_secs() -> u64 {
    DEFAULT_SYNC_SECS
}

/// The `feeds` section of a node config. Relative `dir` resolves against the config file.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FeedsConfig {
    /// Private directory holding `following.json`, and optionally `feed.key`/`feed.counter`.
    pub dir: PathBuf,
    /// Static neighbour addresses for feed exchange (in addition to discovery links).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub neighbours: Vec<SocketAddr>,
    /// Whether this device has a trusted wall clock. Default false.
    #[serde(default)]
    pub trusted_wall_clock: bool,
    /// Relays to catch up from, at most 8. Catch-up rounds run only against these
    /// addresses, on startup, when a link to one comes up, and every
    /// `sync_interval_secs`. Empty (the default) means no catch-up. Separate from
    /// `neighbours`: these addresses are not pushed to unless also listed there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sync_from: Vec<SocketAddr>,
    /// Seconds between sync rounds, 30 to 86400. Default 300.
    #[serde(default = "default_sync_secs")]
    pub sync_interval_secs: u64,
    /// Answer neighbours truthfully and serve catch-up (`list`/`get`). Default false:
    /// every push then gets the same `received` reply, and catch-up is refused, so
    /// neighbours cannot learn which feeds this device follows.
    #[serde(default)]
    pub serve_neighbours: bool,
}

impl FeedsConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.neighbours.len() <= MAX_NEIGHBOURS,
            "at most {MAX_NEIGHBOURS} feed neighbours"
        );
        let unique: BTreeSet<_> = self.neighbours.iter().collect();
        ensure!(
            unique.len() == self.neighbours.len(),
            "duplicate feed neighbour"
        );
        ensure!(
            self.neighbours.iter().all(|address| address.port() != 0),
            "feed neighbour port must not be zero"
        );
        for address in &self.neighbours {
            ensure_usable_address(address, "neighbour")?;
        }
        ensure!(
            self.sync_from.len() <= MAX_SYNC_FROM,
            "at most {MAX_SYNC_FROM} feed sync_from addresses"
        );
        let unique: BTreeSet<_> = self.sync_from.iter().collect();
        ensure!(
            unique.len() == self.sync_from.len(),
            "duplicate feed sync_from address"
        );
        ensure!(
            self.sync_from.iter().all(|address| address.port() != 0),
            "feed sync_from port must not be zero"
        );
        for address in &self.sync_from {
            ensure_usable_address(address, "sync_from")?;
        }
        ensure!(
            (MIN_SYNC_SECS..=MAX_SYNC_SECS).contains(&self.sync_interval_secs),
            "feed sync interval must be 30 to 86400 seconds"
        );
        Ok(())
    }
}

/// Unspecified addresses are for listening. Multicast addresses name a group.
/// Check IPv4 addresses written in the IPv6 mapped form as IPv4.
fn ensure_usable_address(address: &SocketAddr, what: &str) -> Result<()> {
    let ip = address.ip().to_canonical();
    ensure!(!ip.is_unspecified(), "feed {what} address is unspecified");
    ensure!(!ip.is_multicast(), "feed {what} address is multicast");
    Ok(())
}

/// Kind of post a control request publishes. Defaults to a post.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PublishKind {
    #[default]
    Post,
    Correction,
    Retraction,
}

impl From<PublishKind> for FeedPostKind {
    fn from(kind: PublishKind) -> Self {
        match kind {
            PublishKind::Post => Self::Post,
            PublishKind::Correction => Self::Correction,
            PublishKind::Retraction => Self::Retraction,
        }
    }
}

#[derive(Default)]
struct Counters {
    verifications: AtomicU64,
    pushes_received: AtomicU64,
    pushes_ignored: AtomicU64,
    pushes_stored: AtomicU64,
    forwarded: AtomicU64,
    lists_served: AtomicU64,
    gets_served: AtomicU64,
    rate_limited: AtomicU64,
    busy: AtomicU64,
    sync_rounds: AtomicU64,
    synced_items: AtomicU64,
    exchanges_failed: AtomicU64,
    catchup_refused: AtomicU64,
    /// Pushes dropped because a forward queue was full.
    forward_dropped: AtomicU64,
    /// Pushes given up after the last retry.
    push_failed: AtomicU64,
}

/// Queues whose receiving ends are handed to the background tasks once.
struct Queues {
    forward: mpsc::Receiver<ForwardJob>,
    sync: mpsc::Receiver<SocketAddr>,
}

/// One neighbour's push queue and the task that works through it.
struct Lane {
    jobs: mpsc::UnboundedSender<Arc<QueuedItem>>,
    task: AbortHandle,
}

#[derive(Default)]
struct Neighbour {
    generation: Arc<()>,
    lane: Option<Lane>,
}

struct ProtectedFeedClient {
    identity: Arc<Identity>,
    public_relay: bool,
}

/// The running node's feed state.
pub(crate) struct FeedRuntime {
    name: String,
    dir: PathBuf,
    events: EventSink,
    trusted_wall_clock: bool,
    /// Relays this node catches up from. Empty means no catch-up rounds at all.
    sync_from: Vec<SocketAddr>,
    sync_interval_ms: u64,
    serve_neighbours: bool,
    /// The node's own feed, when it publishes one.
    own_feed: OnceLock<FeedPublicKey>,
    started: Instant,
    /// Lives as long as the node. Keeps file-mode commands out of this directory.
    _node_lock: File,
    follows: Mutex<NodeFollows>,
    publisher: Mutex<Option<FeedPublisher>>,
    static_neighbours: BTreeSet<SocketAddr>,
    neighbours: Mutex<BTreeMap<SocketAddr, Neighbour>>,
    cursor: Mutex<usize>,
    exchanges: Semaphore,
    bucket: Mutex<TokenBucket>,
    dirty: AtomicBool,
    last_save_ms: Mutex<Option<u64>>,
    forward_tx: mpsc::Sender<ForwardJob>,
    forward_slots: Arc<Semaphore>,
    sync_tx: mpsc::Sender<SocketAddr>,
    queues: Mutex<Option<Queues>>,
    protected: OnceLock<ProtectedFeedClient>,
    counters: Counters,
}

impl FeedRuntime {
    /// Open the node's feed state. Takes the node-lifetime lock, loads the follow
    /// list, opens the publisher if a feed key exists, and applies the restart rule:
    /// a device without a trusted clock discards every held item.
    pub(crate) fn open(settings: &FeedsConfig, name: &str, events: EventSink) -> Result<Arc<Self>> {
        settings.validate()?;
        let dir = settings.dir.as_path();
        let node_lock = feeds::hold_node_lock(dir)?;
        let started = Instant::now();
        let wall_now = settings
            .trusted_wall_clock
            .then(feeds::wall_clock_ms)
            .and_then(Result::ok);
        // A trusted-clock node counts the time it was off as item age (and drops what that expires).
        let mut follows = NodeFollows::open(dir, 0, wall_now)?;
        let publisher = if dir.join("feed.key").exists() {
            Some(FeedPublisher::open(dir)?)
        } else {
            None
        };
        let own_feed = OnceLock::new();
        if let Some(own) = publisher.as_ref().map(FeedPublisher::feed) {
            let _ = own_feed.set(own);
        }
        if !settings.trusted_wall_clock {
            // Without a trusted clock, held items are rebuilt by sync. The node's own feed is kept.
            match own_feed.get() {
                Some(own) => follows.store.discard_items_except(own),
                None => follows.store.discard_items(),
            }
        }
        if let Some(own) = own_feed.get() {
            // The publisher signs with its own wall clock, so its posts expire on it.
            follows.store.prune_feed(own, feeds::wall_clock_ms()?);
        }
        let save_wall = settings
            .trusted_wall_clock
            .then(feeds::wall_clock_ms)
            .and_then(Result::ok);
        follows.save(elapsed_ms(started), save_wall)?;
        let (forward_tx, forward_rx) = mpsc::channel(FORWARD_QUEUE);
        let (sync_tx, sync_rx) = mpsc::channel(SYNC_QUEUE);
        let bucket = TokenBucket::new(REQUESTS_PER_SECOND, REQUEST_BURST, 0);
        let static_neighbours: BTreeSet<SocketAddr> = settings.neighbours.iter().copied().collect();
        Ok(Arc::new(Self {
            name: name.to_string(),
            dir: settings.dir.clone(),
            events,
            trusted_wall_clock: settings.trusted_wall_clock,
            sync_from: settings.sync_from.clone(),
            sync_interval_ms: settings.sync_interval_secs * 1000,
            serve_neighbours: settings.serve_neighbours,
            own_feed,
            started,
            _node_lock: node_lock,
            follows: Mutex::new(follows),
            publisher: Mutex::new(publisher),
            static_neighbours: static_neighbours.clone(),
            neighbours: Mutex::new(
                static_neighbours
                    .iter()
                    .map(|&address| (address, Neighbour::default()))
                    .collect(),
            ),
            cursor: Mutex::new(0),
            exchanges: Semaphore::new(MAX_CONCURRENT_EXCHANGES),
            bucket: Mutex::new(bucket),
            dirty: AtomicBool::new(false),
            last_save_ms: Mutex::new(None),
            forward_tx,
            forward_slots: Arc::new(Semaphore::new(FORWARD_QUEUE)),
            sync_tx,
            queues: Mutex::new(Some(Queues {
                forward: forward_rx,
                sync: sync_rx,
            })),
            protected: OnceLock::new(),
            counters: Counters::default(),
        }))
    }

    pub(crate) fn enable_protected_links(&self, identity: Arc<Identity>, public_relay: bool) {
        let _ = self.protected.set(ProtectedFeedClient {
            identity,
            public_relay,
        });
    }

    /// Start the forwarding, catch-up and maintenance tasks. They are aborted with the node's other background work.
    /// Catch-up has its own task, so a relay that hangs delays neither housekeeping nor saves.
    pub(crate) fn spawn_into(self: &Arc<Self>, jobs: &mut JoinSet<()>) {
        let Some(Queues { forward, sync }) = self.queues.lock().unwrap().take() else {
            return;
        };
        let runtime = self.clone();
        jobs.spawn(async move { runtime.forward_loop(forward).await });
        let runtime = self.clone();
        jobs.spawn(async move { runtime.maintenance_loop().await });
        let runtime = self.clone();
        jobs.spawn(async move { runtime.sync_loop(sync).await });
    }

    /// Save any unsaved change now. Called once when the node stops.
    pub(crate) fn flush(&self) {
        self.save_if_due(true);
    }

    fn mono(&self) -> u64 {
        elapsed_ms(self.started)
    }

    /// Wall-clock milliseconds, only on a device with a trusted clock.
    fn wall(&self) -> Option<u64> {
        if self.trusted_wall_clock {
            feeds::wall_clock_ms().ok()
        } else {
            None
        }
    }

    fn emit(&self, event: &str, details: Value) {
        (self.events)(json!({"node": self.name, "event": event, "details": details}));
    }

    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn save_if_due(&self, force: bool) {
        if !self.dirty.load(Ordering::Relaxed) {
            return;
        }
        let now = self.mono();
        if !force {
            let last = *self.last_save_ms.lock().unwrap();
            if last.is_some_and(|at| now.saturating_sub(at) < SAVE_DEBOUNCE_MS) {
                return;
            }
        }
        // Cleared before writing, so a change made during the write is saved next time.
        self.dirty.store(false, Ordering::Relaxed);
        let saved = {
            let mut follows = self.follows.lock().unwrap();
            let now = self.mono();
            *self.last_save_ms.lock().unwrap() = Some(now);
            follows.save(now, self.wall())
        };
        if let Err(error) = saved {
            self.dirty.store(true, Ordering::Relaxed);
            self.emit("feeds_save_failed", json!({"error": format!("{error:#}")}));
        }
    }

    fn housekeep(&self) {
        let (mono, wall) = (self.mono(), self.wall());
        let mut follows = self.follows.lock().unwrap();
        self.housekeeping(&mut follows.store, mono, wall);
    }

    /// Age and expiry rules for held items. The own feed always expires on this
    /// node's wall clock, even when the clock is not trusted for other feeds.
    fn housekeeping(&self, store: &mut FeedStore, mono: u64, wall: Option<u64>) {
        store.age_prune(mono);
        if let Some(now) = wall {
            store.prune(now);
        }
        if let Some(own) = self.own_feed.get()
            && let Ok(now) = feeds::wall_clock_ms()
        {
            store.prune_feed(own, now);
        }
    }

    fn prepare_reply(&self, body: &[u8]) -> (Reply, Option<tokio::sync::SemaphorePermit<'_>>) {
        let limited = !self.bucket.lock().unwrap().take(self.mono());
        let permit = if limited {
            None
        } else {
            self.exchanges.try_acquire().ok()
        };
        let reply = if limited {
            self.counters.rate_limited.fetch_add(1, Ordering::Relaxed);
            Reply::failure("rate limited")
        } else if permit.is_none() {
            self.counters.busy.fetch_add(1, Ordering::Relaxed);
            Reply::failure("busy")
        } else {
            self.answer(body)
        };
        (reply, permit)
    }

    /// Serve one inbound `PWF1` frame and write its reply. The rate limit and the
    /// concurrency bound apply before any parsing, verification or storage. A slow
    /// reader has the exchange timeout (8 seconds) to take the reply, as long as the
    /// requester is willing to wait for it, and holds one exchange slot meanwhile.
    pub(crate) async fn serve_frame<S: AsyncWrite + Unpin>(
        &self,
        stream: &mut S,
        body: &[u8],
    ) -> Result<()> {
        let (reply, permit) = self.prepare_reply(body);
        let written = timeout(EXCHANGE_TIMEOUT, wire::write(stream, &reply)).await;
        drop(permit);
        written.map_err(|_| anyhow!("feed reply timed out"))?
    }

    /// Serve one inbound `PWF1` frame over a `ProtectedLink` stream and close gracefully.
    pub(crate) async fn serve_protected_frame(
        &self,
        link: &mut crate::protected::ProtectedStream<TcpStream>,
        body: &[u8],
    ) -> Result<()> {
        let (reply, permit) = self.prepare_reply(body);
        let payload = serde_json::to_vec(&reply)?;
        let written = timeout(EXCHANGE_TIMEOUT, link.send_data(&payload)).await;
        drop(permit);
        written.map_err(|_| anyhow!("protected feed reply timed out"))??;
        link.close_gracefully().await;
        Ok(())
    }

    /// Fuzzing only: the reply to one request body from a neighbour.
    #[cfg(fuzzing)]
    pub(crate) fn fuzz_answer(&self, body: &[u8]) -> Vec<u8> {
        serde_json::to_vec(&self.answer(body)).unwrap_or_default()
    }

    fn answer(&self, body: &[u8]) -> Reply {
        let result = match protocol::parse_request(body) {
            Ok(Request::Post {
                hops_left,
                age_ms,
                post,
            }) => self.receive_post(hops_left, age_ms, &post),
            Ok(Request::List { feed }) => self.serve_list(&feed),
            Ok(Request::Get { feed, numbers }) => self.serve_get(&feed, &numbers),
            Err(error) => Err(error),
        };
        result.unwrap_or_else(|error| Reply::failure(format!("{error:#}")))
    }

    fn receive_post(&self, hops_left: u8, age_ms: u64, post: &str) -> Result<Reply> {
        self.counters
            .pushes_received
            .fetch_add(1, Ordering::Relaxed);
        let bytes = feeds::decode_post_hex(post)?;
        let (mono, wall) = (self.mono(), self.wall());
        let outcome = {
            let mut follows = self.follows.lock().unwrap();
            // Cheap check first: a post for a feed we do not follow is never verified or stored.
            if !follows.store.is_followed_bytes(&bytes) {
                self.counters.pushes_ignored.fetch_add(1, Ordering::Relaxed);
                return Ok(self.push_reply(Outcome::Ignored));
            }
            match self.ingest(
                &mut follows.store,
                &bytes,
                Arrival { hops_left, age_ms },
                wall,
                mono,
            ) {
                Ok(outcome) => outcome,
                Err(error) => {
                    self.counters.pushes_ignored.fetch_add(1, Ordering::Relaxed);
                    if self.serve_neighbours {
                        return Err(error);
                    }
                    return Ok(self.push_reply(Outcome::Ignored));
                }
            }
        };
        self.finish_ingest(&bytes, outcome, None);
        Ok(self.push_reply(outcome.into()))
    }

    /// The reply to a push. With `serve_neighbours` off every push gets the same
    /// reply, whatever happened inside, so a neighbour learns nothing about follows.
    fn push_reply(&self, outcome: Outcome) -> Reply {
        if self.serve_neighbours {
            Reply::outcome(outcome)
        } else {
            Reply::outcome(Outcome::Received)
        }
    }

    /// Verify and apply one item. Every call is one signature verification.
    /// Callers check that the feed is followed first.
    fn ingest(
        &self,
        store: &mut FeedStore,
        bytes: &[u8],
        arrival: Arrival,
        wall: Option<u64>,
        mono: u64,
    ) -> Result<IngestOutcome> {
        self.counters.verifications.fetch_add(1, Ordering::Relaxed);
        store
            .ingest_with(bytes, arrival, wall, mono)
            .map_err(Into::into)
    }

    /// Bookkeeping after an ingest: mark for saving, count, and queue forwarding
    /// on first acceptance. Duplicates and ignored items never forward.
    fn finish_ingest(&self, bytes: &[u8], outcome: IngestOutcome, source: Option<SocketAddr>) {
        let outcome = Outcome::from(outcome);
        match outcome {
            Outcome::Ignored => {
                self.counters.pushes_ignored.fetch_add(1, Ordering::Relaxed);
            }
            Outcome::Duplicate => {}
            _ => self.mark_dirty(),
        }
        if outcome.is_first_acceptance() {
            self.counters.pushes_stored.fetch_add(1, Ordering::Relaxed);
            if let Some((feed, number)) = post_identity(bytes) {
                self.schedule(feed, number, source);
            }
        }
    }

    fn serve_list(&self, feed: &str) -> Result<Reply> {
        if !self.serve_neighbours {
            self.counters
                .catchup_refused
                .fetch_add(1, Ordering::Relaxed);
            return Ok(Reply::failure("not available"));
        }
        let key = protocol::parse_key(feed)?;
        let (mono, wall) = (self.mono(), self.wall());
        let mut follows = self.follows.lock().unwrap();
        self.housekeeping(&mut follows.store, mono, wall);
        let mut numbers = follows.store.offerable_numbers(&key, mono);
        numbers.truncate(MAX_LIST_NUMBERS);
        self.counters.lists_served.fetch_add(1, Ordering::Relaxed);
        Ok(Reply::numbers(numbers))
    }

    fn serve_get(&self, feed: &str, numbers: &[u64]) -> Result<Reply> {
        if !self.serve_neighbours {
            self.counters
                .catchup_refused
                .fetch_add(1, Ordering::Relaxed);
            return Ok(Reply::failure("not available"));
        }
        let key = protocol::parse_key(feed)?;
        let (mono, wall) = (self.mono(), self.wall());
        let mut follows = self.follows.lock().unwrap();
        self.housekeeping(&mut follows.store, mono, wall);
        let items = follows
            .store
            .offered(&key, numbers, mono)
            .into_iter()
            .map(|offer| WireItem {
                hops_left: offer.hops_left,
                age_ms: offer.age_ms,
                post: encode_hex(&offer.bytes),
            })
            .collect();
        self.counters.gets_served.fetch_add(1, Ordering::Relaxed);
        Ok(Reply::items(items))
    }

    /// One outbound request and its reply, bounded by the shared concurrency limit and the exchange timeout.
    async fn exchange(&self, address: SocketAddr, request: &Request) -> Result<Reply> {
        let _permit = self
            .exchanges
            .acquire()
            .await
            .context("feed exchanges are closed")?;
        let mut body = PREFIX.to_vec();
        body.extend(serde_json::to_vec(request)?);
        let outcome = timeout(EXCHANGE_TIMEOUT, async {
            if let Some(cfg) = self.protected.get() {
                let stream = TcpStream::connect(address)
                    .await
                    .context("connect to protected feed neighbour")?;
                let auth = LinkAuthConfig {
                    identity: cfg.public_relay.then_some(cfg.identity.as_ref()),
                    public_relay: cfg.public_relay,
                    expected_peer: None,
                };
                let mut link = crate::protected::ProtectedStream::connect_initiator(stream, auth)
                    .await
                    .context("protected feed link handshake failed")?;
                link.send_data(&body).await?;
                let reply_bytes = link
                    .recv_data()
                    .await?
                    .context("protected feed neighbour closed before reply")?;
                link.close_gracefully().await;
                let reply: Reply =
                    serde_json::from_slice(&reply_bytes).context("invalid protected feed reply")?;
                Ok::<Reply, anyhow::Error>(reply)
            } else {
                let mut stream = TcpStream::connect(address)
                    .await
                    .context("connect to feed neighbour")?;
                wire::write_bytes(&mut stream, &body).await?;
                let reply: Reply = wire::read(&mut stream).await?;
                Ok::<Reply, anyhow::Error>(reply)
            }
        })
        .await;
        match outcome {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(error)) => {
                self.counters
                    .exchanges_failed
                    .fetch_add(1, Ordering::Relaxed);
                Err(error)
            }
            Err(_) => {
                self.counters
                    .exchanges_failed
                    .fetch_add(1, Ordering::Relaxed);
                bail!("feed exchange timed out")
            }
        }
    }

    /// Push one offered item to one neighbour and return its outcome.
    pub(crate) async fn push_to(&self, address: SocketAddr, offered: &Offered) -> Result<Outcome> {
        let request = Request::Post {
            hops_left: offered.hops_left,
            age_ms: offered.age_ms,
            post: encode_hex(&offered.bytes),
        };
        let reply = self.exchange(address, &request).await?;
        expect_ok(&reply)?;
        reply.outcome.context("neighbour did not report an outcome")
    }

    /// Hand each queued first acceptance to every neighbour's own push queue, in
    /// queue order. Each neighbour is served by its own task, one item at a time in
    /// the order queued, so a target normally reaches a neighbour before its
    /// correction, and a slow or stalled neighbour delays no other. The tasks live
    /// in `workers`, so they stop when this task does.
    async fn forward_loop(self: Arc<Self>, mut jobs: mpsc::Receiver<ForwardJob>) {
        let mut workers = JoinSet::new();
        loop {
            tokio::select! {
                Some(_) = workers.join_next(), if !workers.is_empty() => {}
                job = jobs.recv() => {
                    let Some(job) = job else { break };
                    let mut neighbours = self.neighbours.lock().unwrap();
                    for (address, generation) in job.neighbours {
                        let Some(neighbour) = neighbours.get_mut(&address) else { continue };
                        // A link_down may have happened before dispatch.
                        if !Arc::ptr_eq(&neighbour.generation, &generation) {
                            continue;
                        }
                        let lane = neighbour.lane.get_or_insert_with(|| {
                            // The shared slot on each item bounds this channel.
                            let (jobs, mut queue) = mpsc::unbounded_channel::<Arc<QueuedItem>>();
                            let runtime = self.clone();
                            let task = workers.spawn(async move {
                                while let Some(item) = queue.recv().await {
                                    let (feed, number) = (item.feed, item.number);
                                    drop(item);
                                    runtime.push_item(address, feed, number).await;
                                }
                            });
                            Lane { jobs, task }
                        });
                        let _ = lane.jobs.send(job.item.clone());
                    }
                }
            }
        }
    }

    /// The item as it can be offered now, with its current age. `None` once it is
    /// gone, expired or no longer offerable.
    fn offer_now(&self, feed: &FeedPublicKey, number: u64) -> Option<Offered> {
        self.follows
            .lock()
            .unwrap()
            .store
            .forward_info(feed, number, self.mono())
    }

    /// Push one item to one neighbour. Recheck its current age before every attempt.
    async fn push_item(&self, address: SocketAddr, feed: FeedPublicKey, number: u64) {
        let mut offered = self.offer_now(&feed, number);
        if offered.is_none() {
            return;
        }
        self.counters.forwarded.fetch_add(1, Ordering::Relaxed);
        let mut delays = PUSH_RETRY_DELAYS.into_iter();
        while let Some(item) = offered {
            if self.push_to(address, &item).await.is_ok() {
                return;
            }
            let Some(delay) = delays.next() else {
                self.counters.push_failed.fetch_add(1, Ordering::Relaxed);
                self.emit("feed_forward_failed", json!({"address": address}));
                return;
            };
            sleep(delay).await;
            offered = self.offer_now(&feed, number);
        }
    }

    /// Queue one accepted item for forwarding to the neighbours present now.
    fn schedule(&self, feed: FeedPublicKey, number: u64, skip: Option<SocketAddr>) {
        let neighbours: Vec<_> = self
            .neighbours
            .lock()
            .unwrap()
            .iter()
            .filter(|(address, _)| Some(**address) != skip)
            .map(|(&address, neighbour)| (address, neighbour.generation.clone()))
            .collect();
        if neighbours.is_empty() {
            return;
        }
        match self.forward_slots.clone().try_acquire_owned() {
            Ok(slot) => {
                let item = Arc::new(QueuedItem {
                    feed,
                    number,
                    _slot: slot,
                });
                // Every message in the channel already holds a slot.
                let _ = self.forward_tx.try_send(ForwardJob { item, neighbours });
            }
            Err(_) => {
                self.counters
                    .forward_dropped
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Up to `SYNC_FEEDS_PER_ROUND` followed feeds, rotated with a persistent cursor.
    fn next_sync_feeds(&self) -> Vec<FeedPublicKey> {
        let keys = self.follows.lock().unwrap().store.followed();
        if keys.is_empty() {
            return Vec::new();
        }
        let mut cursor = self.cursor.lock().unwrap();
        let start = *cursor % keys.len();
        let take = keys.len().min(SYNC_FEEDS_PER_ROUND);
        *cursor = (start + take) % keys.len();
        (0..take).map(|i| keys[(start + i) % keys.len()]).collect()
    }

    /// One catch-up round with one neighbour: for each rotated feed, list, then get what is lacking.
    async fn sync_round(&self, address: SocketAddr) {
        self.counters.sync_rounds.fetch_add(1, Ordering::Relaxed);
        for feed in self.next_sync_feeds() {
            if let Err(error) = self.sync_feed(address, feed).await {
                self.emit(
                    "feed_sync_failed",
                    json!({"address": address, "feed": feed.to_string(), "error": format!("{error:#}")}),
                );
                break;
            }
        }
    }

    async fn sync_feed(&self, address: SocketAddr, feed: FeedPublicKey) -> Result<()> {
        let listed = self
            .exchange(
                address,
                &Request::List {
                    feed: feed.to_string(),
                },
            )
            .await?;
        expect_ok(&listed)?;
        let numbers = listed.numbers.context("list reply has no numbers")?;
        ensure!(numbers.len() <= MAX_LIST_NUMBERS, "list reply is too long");
        let lacking = self.follows.lock().unwrap().store.lacking(&feed, &numbers);
        // Each batch is ingested before the next is fetched, so overall order is ascending.
        let mut accepted = Vec::new();
        for batch in lacking.chunks(MAX_GET_NUMBERS) {
            let fetched = self
                .exchange(
                    address,
                    &Request::Get {
                        feed: feed.to_string(),
                        numbers: batch.to_vec(),
                    },
                )
                .await?;
            expect_ok(&fetched)?;
            let items = fetched.items.context("get reply has no items")?;
            ensure!(items.len() <= MAX_GET_NUMBERS, "get reply is too long");
            let mut decoded: Vec<(u64, Vec<u8>, WireItem)> = items
                .into_iter()
                .filter_map(|item| {
                    let bytes = feeds::decode_post_hex(&item.post).ok()?;
                    let (key, number) = post_identity(&bytes)?;
                    (key == feed).then_some((number, bytes, item))
                })
                .collect();
            decoded.sort_by_key(|(number, _, _)| *number);
            let (mono, wall) = (self.mono(), self.wall());
            for (number, bytes, item) in decoded {
                let outcome = {
                    let mut follows = self.follows.lock().unwrap();
                    if !follows.store.is_followed_bytes(&bytes) {
                        continue;
                    }
                    self.ingest(
                        &mut follows.store,
                        &bytes,
                        Arrival {
                            hops_left: item.hops_left,
                            age_ms: item.age_ms,
                        },
                        wall,
                        mono,
                    )
                };
                let Ok(outcome) = outcome else { continue };
                self.finish_ingest(&bytes, outcome, Some(address));
                if Outcome::from(outcome).is_first_acceptance() {
                    accepted.push(number);
                }
            }
        }
        self.counters
            .synced_items
            .fetch_add(accepted.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    /// Housekeeping and the debounced save. Forwarding and catch-up have their own
    /// tasks, so nothing here waits on a neighbour.
    async fn maintenance_loop(self: Arc<Self>) {
        let mut ticks = interval(Duration::from_secs(1));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last_housekeeping: Option<u64> = None;
        loop {
            ticks.tick().await;
            let now = self.mono();
            if last_housekeeping.is_none_or(|at| now.saturating_sub(at) >= HOUSEKEEPING_MS) {
                last_housekeeping = Some(now);
                self.housekeep();
            }
            self.save_if_due(false);
        }
    }

    /// Catch-up rounds, on their own task: periodic, and triggered by a `sync_from`
    /// link coming up. Rounds run one at a time and only against `sync_from`
    /// addresses, never against other neighbours.
    async fn sync_loop(self: Arc<Self>, mut syncs: mpsc::Receiver<SocketAddr>) {
        let mut ticks = interval(Duration::from_secs(1));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last_sync: Option<u64> = None;
        loop {
            tokio::select! {
                _ = ticks.tick() => {
                    let now = self.mono();
                    if sync_due(&self.sync_from, last_sync, now, self.sync_interval_ms) {
                        last_sync = Some(now);
                        for address in self.sync_from.clone() {
                            self.sync_round(address).await;
                        }
                    }
                }
                Some(address) = syncs.recv() => {
                    self.sync_round(address).await;
                }
            }
        }
    }

    /// A feed neighbour came up (discovery `link_up`). Adds it to the push neighbours and,
    /// only if it is one of the `sync_from` relays, runs a catch-up round with it now.
    pub(crate) fn neighbour_up(&self, address: SocketAddr) {
        let added = {
            let mut neighbours = self.neighbours.lock().unwrap();
            if neighbours.contains_key(&address) || neighbours.len() < MAX_NEIGHBOURS {
                neighbours.entry(address).or_default();
                true
            } else {
                false
            }
        };
        if !added {
            self.emit("feed_neighbour_limit", json!({"address": address}));
        }
        // Catch-up does not depend on the push-neighbour set, so a full set does not block it.
        if self.sync_from.contains(&address) {
            let _ = self.sync_tx.try_send(address);
        }
    }

    /// A feed neighbour went away (discovery `link_down`). Static neighbours stay in
    /// the neighbour set, but every push still queued or waiting to be retried for
    /// this address is dropped, whatever kind of neighbour it is.
    pub(crate) fn neighbour_down(&self, address: SocketAddr) {
        let mut neighbours = self.neighbours.lock().unwrap();
        if let Some(old) = neighbours.remove(&address) {
            if let Some(lane) = old.lane {
                lane.task.abort();
            }
            if self.static_neighbours.contains(&address) {
                neighbours.insert(address, Neighbour::default());
            }
        }
    }

    pub(crate) fn status(&self) -> Value {
        let followed = self.follows.lock().unwrap().store.followed().len();
        let c = &self.counters;
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        json!({
            "enabled": true,
            "publisher": self.publisher.lock().unwrap().is_some(),
            "trusted_wall_clock": self.trusted_wall_clock,
            "sync_from": self.sync_from.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "sync_interval_secs": self.sync_interval_ms / 1000,
            "followed": followed,
            "neighbours": self.neighbours.lock().unwrap().len(),
            "feed_verifications": load(&c.verifications),
            "pushes_received": load(&c.pushes_received),
            "pushes_ignored": load(&c.pushes_ignored),
            "pushes_stored": load(&c.pushes_stored),
            "forwarded": load(&c.forwarded),
            "lists_served": load(&c.lists_served),
            "gets_served": load(&c.gets_served),
            "rate_limited": load(&c.rate_limited),
            "busy": load(&c.busy),
            "sync_rounds": load(&c.sync_rounds),
            "synced_items": load(&c.synced_items),
            "exchanges_failed": load(&c.exchanges_failed),
            "serve_neighbours": self.serve_neighbours,
            "catchup_refused": load(&c.catchup_refused),
            "forward_dropped": load(&c.forward_dropped),
            "push_failed": load(&c.push_failed),
        })
    }

    /// Follow a feed from its card text.
    pub(crate) fn follow(&self, card: &str) -> Result<Value> {
        let card = FeedCard::parse(card)?;
        let mut follows = self.follows.lock().unwrap();
        follows.store.follow(card.key)?;
        follows.names.insert(card.key, card.name.clone());
        self.mark_dirty();
        Ok(json!({
            "followed": card.key.to_string(),
            "feed_id": card.key.feed_id().to_string(),
            "name": card.name,
        }))
    }

    pub(crate) fn unfollow(&self, key: &str) -> Result<Value> {
        let key = protocol::parse_key(key)?;
        let mut follows = self.follows.lock().unwrap();
        ensure!(follows.store.unfollow(&key), "this feed is not followed");
        follows.names.remove(&key);
        self.mark_dirty();
        Ok(json!({"unfollowed": key.to_string()}))
    }

    pub(crate) fn list(&self) -> Value {
        let (mono, wall) = (self.mono(), self.wall());
        let mut follows = self.follows.lock().unwrap();
        self.housekeeping(&mut follows.store, mono, wall);
        let feeds: Vec<Value> = follows
            .store
            .followed()
            .into_iter()
            .map(|key| {
                let name = follows.names.get(&key).cloned().flatten();
                json!({
                    "key": key.to_string(),
                    "feed_id": key.feed_id().to_string(),
                    "name": name,
                    "posts": follows.store.visible(&key).len(),
                    "warning": conflict_warning(&follows.store.conflicts(&key)),
                })
            })
            .collect();
        Value::Array(feeds)
    }

    pub(crate) fn read(&self, key: &str) -> Result<Value> {
        let key = protocol::parse_key(key)?;
        let (mono, wall) = (self.mono(), self.wall());
        let mut follows = self.follows.lock().unwrap();
        ensure!(
            follows.names.contains_key(&key),
            "this feed is not followed"
        );
        self.housekeeping(&mut follows.store, mono, wall);
        let name = follows.names.get(&key).cloned().flatten();
        let posts: Vec<Value> = follows
            .store
            .visible(&key)
            .iter()
            .map(|post| {
                json!({
                    "number": post.number,
                    "text": post.text,
                    "corrected": post.corrected,
                    "published_ms": post.published_ms,
                    "expires_ms": post.expires_ms,
                })
            })
            .collect();
        Ok(json!({
            "key": key.to_string(),
            "feed_id": key.feed_id().to_string(),
            "name": name,
            "warning": conflict_warning(&follows.store.conflicts(&key)),
            "posts": posts,
        }))
    }

    /// Create a feed key and counter in this node's feed directory.
    pub(crate) fn create_feed(&self, name: Option<String>) -> Result<Value> {
        let mut guard = self.publisher.lock().unwrap();
        ensure!(
            guard.is_none(),
            "a feed key already exists in this directory; refusing to overwrite it"
        );
        let card = FeedPublisher::create(&self.dir, name)?;
        let publisher = FeedPublisher::open(&self.dir)?;
        let _ = self.own_feed.set(publisher.feed());
        *guard = Some(publisher);
        Ok(json!({
            "feed_id": card.key.feed_id().to_string(),
            "card": card.to_string(),
        }))
    }

    /// Return this node's feed ID and feed card.
    pub(crate) fn card(&self) -> Result<Value> {
        let guard = self.publisher.lock().unwrap();
        let publisher = guard
            .as_ref()
            .context("this node has no feed key; run `pathweft feed new` first")?;
        let card = publisher.card()?;
        Ok(json!({
            "feed_id": card.key.feed_id().to_string(),
            "card": card.to_string(),
        }))
    }

    /// Verify and store one post given as hex, without forwarding it.
    pub(crate) fn ingest_hex(&self, hex: &str) -> Result<Value> {
        let bytes = feeds::decode_post_hex(hex)?;
        let (mono, wall) = (self.mono(), self.wall());
        let outcome = {
            let mut follows = self.follows.lock().unwrap();
            follows.store.ingest_with(
                &bytes,
                Arrival {
                    hops_left: 1,
                    age_ms: 0,
                },
                wall,
                mono,
            )?
        };
        if matches!(
            outcome,
            IngestOutcome::Stored
                | IngestOutcome::Corrected
                | IngestOutcome::Retracted
                | IngestOutcome::Conflict
        ) {
            self.mark_dirty();
        }
        let warning = (outcome == IngestOutcome::Conflict).then_some(
            "a held post has this number but different bytes; the feed's key may be compromised",
        );
        Ok(json!({
            "outcome": format!("{outcome:?}"),
            "warning": warning,
        }))
    }

    /// Publish one post from this node's feed. The counter is persisted before signing.
    /// The node follows its own feed if needed, stores the post with the chosen reach,
    /// and queues it for every neighbour.
    pub(crate) fn publish(
        &self,
        kind: PublishKind,
        target: u64,
        text: &str,
        hops: Option<u8>,
        lifetime_ms: Option<u64>,
    ) -> Result<Value> {
        let hops = hops.unwrap_or(MAX_FEED_HOPS);
        let (post, feed, name) = {
            let guard = self.publisher.lock().unwrap();
            let publisher = guard
                .as_ref()
                .context("this node has no feed key; run `pathweft feed new` first")?;
            ensure!((1..=MAX_FEED_HOPS).contains(&hops), "hops must be 1 to 3");
            let wall = feeds::wall_clock_ms()?;
            let post = publisher.publish(kind.into(), target, text, lifetime_ms, wall)?;
            (post, publisher.feed(), publisher.card()?.name)
        };
        let outcome: Outcome = {
            let mut follows = self.follows.lock().unwrap();
            if !follows.store.is_followed_bytes(&post.bytes) {
                follows.store.follow(feed)?;
            }
            follows.names.entry(feed).or_insert(name);
            let (mono, wall) = (self.mono(), self.wall());
            let outcome = follows.store.ingest_own(&post.bytes, hops, wall, mono)?;
            outcome.into()
        };
        if !outcome.is_first_acceptance() {
            let what = match kind {
                PublishKind::Post => "post",
                PublishKind::Correction => "correction",
                PublishKind::Retraction => "retraction",
            };
            bail!(
                "own {what} was not accepted ({outcome:?}); nothing was changed. A correction or retraction needs its target post still held by this node: it may have expired, or been lost across a restart"
            );
        }
        self.mark_dirty();
        self.schedule(feed, post.number, None);
        Ok(json!({
            "feed": feed.to_string(),
            "number": post.number,
            "post": encode_hex(&post.bytes),
            "hops": hops,
            "outcome": outcome,
        }))
    }
}

/// Whether a periodic catch-up round is due: only with at least one `sync_from`
/// relay, on the first check, then once `interval_ms` has passed.
fn sync_due(sync_from: &[SocketAddr], last: Option<u64>, now: u64, interval_ms: u64) -> bool {
    !sync_from.is_empty() && last.is_none_or(|at| now.saturating_sub(at) >= interval_ms)
}

fn expect_ok(reply: &Reply) -> Result<()> {
    ensure!(
        reply.ok,
        "{}",
        reply
            .error
            .as_deref()
            .unwrap_or("neighbour rejected the request")
    );
    Ok(())
}

/// Feed key and post number from a post's exact bytes: version (1), feed key (32),
/// then the number (8, big-endian). Used only for bytes that have been verified or
/// are about to be; the store checks the signature itself.
fn post_identity(bytes: &[u8]) -> Option<(FeedPublicKey, u64)> {
    if bytes.len() < 41 || bytes.len() > MAX_FEED_POST_BYTES {
        return None;
    }
    let key: [u8; 32] = bytes[1..33].try_into().ok()?;
    let number = u64::from_be_bytes(bytes[33..41].try_into().ok()?);
    Some((FeedPublicKey::from_bytes(key), number))
}

/// Shown when a feed has conflicting posts for a number.
fn conflict_warning(numbers: &[u64]) -> Option<String> {
    (!numbers.is_empty()).then(|| {
        let listed: Vec<String> = numbers.iter().map(u64::to_string).collect();
        format!(
            "this feed signed two different posts with number {}; its key may be compromised",
            listed.join(", ")
        )
    })
}
