//! Opt-in worker. A generation owns its sockets, timers and endpoint capability.
//! Dropping the pool revokes that capability before the runtime shuts down.
use super::{
    checkpoint::{Partition, Reconcile, Scan},
    connector::{ConnectorMode, DirectConnector, RelayConnector},
    core_adapter::{CoreAuthSigner, CoreEventVerifier, PeerRoute},
    endpoint::Endpoint,
    journal::{Store, VerifiedWork, WorkJournal},
    publisher::{Control, MessageStatus, Target},
    relay_pool::RelayPool,
    relay_session::{EventVerifier, Ingress, Limits, NostrSigner, PublishLimits, Reply, Session},
    retry::RelaySelectionPolicy,
    transport_store::TransportStore,
    url_policy::ApprovedRelay,
};
use crate::{Node, node::State};
use anyhow::{Result, anyhow, ensure};
use pathweft_core::{
    NodeId, PublicKey,
    internet::{keys, records::Body},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;
use uuid::Uuid;
use zeroize::Zeroizing;

pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// One live authorization snapshot. Bump version on changes including
/// expiry, removal, key rotation or relay changes. Re-enable to install
/// the next snapshot after the old worker closes.
pub trait RouteSource: Send + Sync + 'static {
    fn routes(&self) -> Vec<PeerRoute>;
    fn version(&self) -> u64;
    fn relays_for(&self, peer: NodeId) -> Option<Target>;
    /// Re-read authorization state. Bump `version` only on routing changes.
    fn refresh(&self, _now: u64) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    /// Extra inboxes to subscribe to: active invitations and pending exchanges.
    fn inboxes(&self) -> Vec<(Zeroizing<[u8; 32]>, [u8; 32])> {
        vec![]
    }
    /// Store-backed routes restrict reads to the relays advertised for each key.
    /// Static routes without inbox metadata use all configured readers.
    fn inbox_relays(&self) -> Option<BTreeMap<[u8; 32], Vec<String>>> {
        None
    }
    /// Identities with an active internet binding. Each was explicitly
    /// approved through an invite or descriptor import, so the node pins it.
    fn pins(&self) -> Vec<PublicKey> {
        vec![]
    }
    /// Authorization store for live verification and typed control routing.
    fn store(&self) -> Option<TransportStore> {
        None
    }
}

#[derive(Default)]
pub struct StaticRoutes {
    pub version: u64,
    pub pairs: Vec<(PeerRoute, Target)>,
}
impl RouteSource for StaticRoutes {
    fn version(&self) -> u64 {
        self.version
    }
    fn routes(&self) -> Vec<PeerRoute> {
        self.pairs
            .iter()
            .map(|(r, _)| PeerRoute {
                receiving_secret: r.receiving_secret.clone(),
                sender_transport_key: r.sender_transport_key,
                sender_public_key: r.sender_public_key,
            })
            .collect()
    }
    fn relays_for(&self, peer: NodeId) -> Option<Target> {
        self.pairs
            .iter()
            .find(|(r, _)| r.sender_public_key.node_id() == peer)
            .map(|(_, t)| Target {
                relays: t.relays.clone(),
                recipient: t.recipient,
                signer: t.signer.clone(),
            })
    }
}

#[derive(Clone)]
pub struct Relay {
    pub address: ApprovedRelay,
    /// NIP-11 limits obtained during relay approval. Unknown limits retain
    /// the protocol frame cap.
    pub limits: PublishLimits,
}
#[derive(Clone)]
pub struct Settings {
    pub generation: u64,
    pub mode: ConnectorMode,
    pub network: String,
    pub selection: RelaySelectionPolicy,
    pub relays: Vec<Relay>,
}
#[derive(Default, Clone)]
pub struct Snapshot {
    pub enabled: bool,
    pub generation: u64,
    pub messages: BTreeMap<Uuid, MessageStatus>,
    pub degraded: bool,
}
struct Running {
    pool: RelayPool,
    capacity: Arc<tokio::sync::Semaphore>,
    commands: mpsc::Sender<Command>,
    stopped: oneshot::Receiver<()>,
}
pub(super) struct QueuedControl {
    pub control: Control,
    pub published: Option<tokio::sync::watch::Sender<bool>>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

enum Command {
    Sync(oneshot::Sender<Result<()>>),
    Control(QueuedControl),
}
pub struct InternetService {
    node: Arc<State>,
    store: Store,
    routes: Arc<dyn RouteSource>,
    clock: fn() -> u64,
    running: Option<Running>,
    settings: Option<Settings>,
    snapshot: Arc<Mutex<Snapshot>>,
}
impl InternetService {
    pub fn new(
        node: &Node,
        store: Store,
        routes: Arc<dyn RouteSource>,
        clock: fn() -> u64,
    ) -> Self {
        if let Some(auth) = routes.store() {
            node.internet_state().attach_internet(auth);
        }
        Self {
            node: node.internet_state(),
            store,
            routes,
            clock,
            running: None,
            settings: None,
            snapshot: Default::default(),
        }
    }
    pub fn status(&self) -> Snapshot {
        self.snapshot.lock().unwrap().clone()
    }
    pub async fn stop(&mut self) {
        self.settings = None;
        self.halt().await;
    }
    /// Reinstall a worker that closed because the authorization snapshot
    /// changed (new contact, revoked key, expiry, invite activity). Call from
    /// the owner's periodic poll. Returns true when a worker was restarted.
    /// Also retries an enable that failed (for example a store read error)
    /// for as long as the owner has not called `stop`.
    pub async fn maintain(&mut self) -> Result<bool> {
        let restart = match &mut self.running {
            None => self.settings.is_some(),
            Some(running) => !matches!(
                running.stopped.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ),
        };
        if !restart {
            return Ok(false);
        }
        self.running = None;
        let Some(settings) = self.settings.clone() else {
            return Ok(false);
        };
        self.enable(settings).await?;
        Ok(true)
    }
    async fn halt(&mut self) {
        if let Some(Running { pool, stopped, .. }) = self.running.take() {
            drop(pool);
            let _ = stopped.await;
        }
        *self.snapshot.lock().unwrap() = Snapshot::default();
    }
    /// Flush due publications. Each connected reader independently scans
    /// history and maintains its live subscription.
    pub async fn sync(&self) -> Result<()> {
        let running = self.running.as_ref().ok_or_else(|| anyhow!("off"))?;
        let (tx, rx) = oneshot::channel();
        running
            .commands
            .try_send(Command::Sync(tx))
            .map_err(|_| anyhow!("busy"))?;
        rx.await?
    }
    /// The caller owns durable control records. Resubmit the same id, body
    /// and expiry on restart to resume its saved replica timers.
    pub fn send_control(&self, c: Control) -> Result<()> {
        self.enqueue_control(c, None)
    }
    fn enqueue_control(
        &self,
        c: Control,
        published: Option<tokio::sync::watch::Sender<bool>>,
    ) -> Result<()> {
        ensure!(
            !matches!(c.body, Body::Data(_)) && c.expires > (self.clock)(),
            "control"
        );
        Body::parse(&c.body.encode())?;
        let running = self.running.as_ref().ok_or_else(|| anyhow!("off"))?;
        let permit = running.capacity.clone().try_acquire_owned()?;
        running
            .commands
            .try_send(Command::Control(QueuedControl {
                control: c,
                published,
                _permit: permit,
            }))
            .map_err(|_| anyhow!("busy"))
    }
    /// Submit (or resubmit) work with a fixed expiry. Repeats keep the same
    /// id, so a caller can resubmit after any restart without duplicates.
    pub fn submit_control_work(
        &self,
        work: &super::invites::ControlWork,
        expires: u64,
    ) -> Result<()> {
        self.send_control(Self::control(work, expires)?)
    }

    /// True only after the publication schedule completes. Dropping the
    /// receiver cancels this submission. Closure without true means retry.
    pub fn track_control_work(
        &self,
        work: &super::invites::ControlWork,
        expires: u64,
    ) -> Result<tokio::sync::watch::Receiver<bool>> {
        let (published, receipt) = tokio::sync::watch::channel(false);
        self.enqueue_control(Self::control(work, expires)?, Some(published))?;
        Ok(receipt)
    }

    fn control(work: &super::invites::ControlWork, expires: u64) -> Result<Control> {
        Ok(Control {
            id: control_id(work),
            target: Target {
                relays: work.relays.clone(),
                recipient: work.recipient,
                signer: work.signer.clone(),
            },
            body: Body::parse(&work.body.encode())?,
            expires,
        })
    }
    pub async fn enable(&mut self, s: Settings) -> Result<()> {
        self.halt().await;
        if s.mode != ConnectorMode::Direct {
            self.settings = None;
            anyhow::bail!("WaitingForTor");
        }
        self.settings = Some(s.clone());
        self.routes.refresh((self.clock)()).await?;
        // Store route refreshes install pins under the same disk permit as revocation.
        if self.routes.store().is_none() {
            self.node.replace_internet_pins(self.routes.pins());
        }
        let pool = RelayPool::new(s.mode, s.generation, s.network);
        let endpoint = Arc::new(Endpoint {
            node: self.node.clone(),
            store: self.store.clone(),
            routes: self.routes.clone(),
            version: self.routes.version(),
            policy: pool.token(),
            clock: self.clock,
        });
        let store = self.routes.store();
        let (control_tx, control_rx) = mpsc::channel(32);
        let mut verifier = match &store {
            Some(store) => CoreEventVerifier::live(store.clone(), control_tx),
            None => CoreEventVerifier::new(self.node.internet_identity()),
        };
        let mut keys = vec![];
        for route in self.routes.routes() {
            if self.node.internet_peer(route.sender_public_key.node_id())
                == Some(route.sender_public_key)
            {
                keys.push((route.receiving_secret.clone(), verifier.add_route(route)?));
            }
        }
        for (secret, key) in self.routes.inboxes() {
            if keys::public_key(&secret).ok() == Some(key) && !keys.iter().any(|k| k.1 == key) {
                keys.push((secret, key));
            }
        }
        let relays = s
            .relays
            .into_iter()
            .filter(|r| {
                !s.selection
                    .select(std::slice::from_ref(&r.address.url))
                    .is_empty()
            })
            .map(|r| (r.address.url.clone(), r))
            .collect();
        let (events, inbound) = mpsc::channel(128);
        let worker = Arc::new(Worker {
            endpoint,
            verifier: CryptoVerifier(events),
            relays,
            selection: s.selection,
            journal: WorkJournal::new(self.store.clone()),
            wake: Notify::new(),
            failures: Default::default(),
        });
        let allowed = self.routes.inbox_relays();
        let mut subscriptions = Vec::new();
        for op in worker.relays.keys() {
            let selected = reader_keys(&keys, allowed.as_ref(), op);
            if !selected.is_empty() {
                subscriptions.push((op.clone(), selected));
            }
        }
        let (commands, rx) = mpsc::channel(64);
        let capacity = Arc::new(tokio::sync::Semaphore::new(64));
        let controls = store.map(|store| ControlLoop {
            store,
            input: control_rx,
            commands: commands.clone(),
            capacity: capacity.clone(),
            clock: self.clock,
        });
        let routes = self.routes.clone();
        let clock = self.clock;
        let (done, stopped) = oneshot::channel();
        let mut cancel = pool.token();
        let offers = self.node.internet_notifications();
        let snapshot = self.snapshot.clone();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(3)
            .build()?;
        let generation = s.generation;
        let (ready, start) = oneshot::channel();
        std::thread::Builder::new()
            .name("internet-io".into())
            .spawn(move || {
                runtime.block_on(async {
                    *snapshot.lock().unwrap() = Snapshot {
                        enabled: true,
                        generation,
                        ..Default::default()
                    };
                    let _ = ready.send(());
                    let mut readers = tokio::task::JoinSet::new();
                    readers.spawn(verify_events(inbound, Arc::new(verifier)));
                    if let Some(controls) = controls {
                        readers.spawn(controls.run());
                    }
                    readers.spawn(async move {
                        loop {
                            let _ = routes.refresh(clock()).await;
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                    });
                    // Three readers leave one socket for publication. Rotate any
                    // additional approved operators through those same slots.
                    for slot in 0..subscriptions.len().min(3) {
                        let operators = subscriptions
                            .iter()
                            .skip(slot)
                            .step_by(3)
                            .cloned()
                            .collect();
                        let w = worker.clone();
                        readers.spawn(async move { w.read_loop(operators).await });
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => {},
                        _ = worker.run(rx,offers,&snapshot) => {},
                        _ = worker.routes_changed() => {},
                    }
                    readers.shutdown().await;
                    snapshot.lock().unwrap().enabled = false;
                });
                // Detached blocking crypto or storage work is bounded; do not
                // let one stuck call keep the old generation alive forever.
                runtime.shutdown_timeout(Duration::from_secs(5));
                let _ = done.send(());
            })?;
        start.await?;
        self.running = Some(Running {
            pool,
            capacity,
            commands,
            stopped,
        });
        Ok(())
    }
}

fn make_control(work: super::invites::ControlWork, now: u64) -> Control {
    Control {
        id: control_id(&work),
        target: Target {
            relays: work.relays,
            recipient: work.recipient,
            signer: work.signer,
        },
        body: work.body,
        // Retries resubmit the same id; the state machine owns expiry.
        expires: now.saturating_add(3600),
    }
}
/// Same recipient, body and signing key: same publication. Copies of one
/// update signed under two keys (after an unconfirmed rotation) differ.
fn control_id(work: &super::invites::ControlWork) -> Uuid {
    let mut h = Sha256::new();
    h.update(work.recipient);
    h.update(keys::public_key(&work.signer).unwrap_or_default());
    h.update(work.body.encode().as_bytes());
    let digest: [u8; 32] = h.finalize().into();
    Uuid::from_slice(&digest[..16]).unwrap_or_default()
}

/// Routes verified typed controls into the authorization state machines and
/// publishes their replies and durable retries. Never touches chat or contacts.
struct ControlLoop {
    store: TransportStore,
    input: mpsc::Receiver<super::core_adapter::VerifiedControl>,
    commands: mpsc::Sender<Command>,
    capacity: Arc<tokio::sync::Semaphore>,
    clock: fn() -> u64,
}
impl ControlLoop {
    /// False when the control was not queued.
    fn submit(&self, work: super::invites::ControlWork) -> bool {
        let Ok(permit) = self.capacity.clone().try_acquire_owned() else {
            return false;
        };
        let control = make_control(work, (self.clock)());
        self.commands
            .try_send(Command::Control(QueuedControl {
                control,
                published: None,
                _permit: permit,
            }))
            .is_ok()
    }
    async fn run(mut self) {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        // Controls queued by an earlier loop died with it: do not wait out
        // their back-off.
        let mut retry_now: Option<Option<Vec<PublicKey>>> = Some(None);
        loop {
            tokio::select! {
                control = self.input.recv() => {
                    let Some(control) = control else { break };
                    if let Ok(Some(work)) = self.store.receive(control, false, (self.clock)()).await {
                        let _ = self.submit(work);
                    }
                }
                _ = tick.tick() => {
                    let now = (self.clock)();
                    // Renewals mark the binding as updating; `retries` then
                    // resends the update until the peer confirms it.
                    let _ = self.store.renew_due(now).await;
                    if let Some(only) = retry_now.take()
                        && self.store.retry_updates_now(now, only.clone()).await.is_err()
                    {
                        retry_now = Some(only);
                    }
                    if let Ok(work) = self.store.retries_by_contact(now).await {
                        let mut dropped = vec![];
                        for (pin, w) in work {
                            if !self.submit(w) && let Some(pin) = pin {
                                dropped.push(pin);
                            }
                        }
                        if !dropped.is_empty() {
                            retry_now = Some(match retry_now.take() {
                                Some(None) => None,
                                Some(Some(mut earlier)) => {
                                    earlier.extend(dropped);
                                    Some(earlier)
                                }
                                None => Some(dropped),
                            });
                        }
                    }
                }
            }
        }
    }
}

// Both directions share the same two crypto slots. Storage has a third
// blocking thread and its own per-owner serialization gate.
pub(super) static CRYPTO: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
struct Check {
    event: serde_json::Value,
    now: u64,
    reply: oneshot::Sender<Result<Option<VerifiedWork>>>,
}
pub(super) struct CryptoVerifier(mpsc::Sender<Check>);
impl EventVerifier for CryptoVerifier {
    async fn verify(&self, event: serde_json::Value, now: u64) -> Result<Option<VerifiedWork>> {
        let (reply, result) = oneshot::channel();
        self.0
            .try_send(Check { event, now, reply })
            .map_err(|_| anyhow!("ingress full"))?;
        result.await?
    }
}
async fn verify_events(mut input: mpsc::Receiver<Check>, verifier: Arc<CoreEventVerifier>) {
    while let Some(Check { event, now, reply }) = input.recv().await {
        let Ok(permit) = CRYPTO.acquire().await else {
            break;
        };
        let verifier = verifier.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if !reply.is_closed() {
                let result =
                    tokio::runtime::Handle::current().block_on(verifier.verify(event, now));
                let _ = reply.send(result);
            }
        });
    }
}
type Keys = Vec<(zeroize::Zeroizing<[u8; 32]>, [u8; 32])>;
fn reader_keys(keys: &Keys, allowed: Option<&BTreeMap<[u8; 32], Vec<String>>>, op: &str) -> Keys {
    keys.iter()
        .filter(|(_, key)| {
            allowed.is_none_or(|map| {
                map.get(key)
                    .is_some_and(|urls| urls.iter().any(|url| url == op))
            })
        })
        .cloned()
        .collect()
}

/// Only a relay that keeps refusing reads as rate limited backs off further. A dropped socket, a
/// timeout or a network error retries after a flat ~30 s, so a session that ran for a while and
/// then dropped (common on mobile) never holds incoming messages back for long (review E-82 H/M).
fn next_read_failures(failures: u32, error: &anyhow::Error) -> u32 {
    if error.chain().any(|e| e.to_string() == "read rate limited") {
        failures.saturating_add(1)
    } else {
        1
    }
}

#[test]
fn only_rate_limited_reads_back_off_further() {
    let limited = anyhow::anyhow!("read rate limited").context("receive");
    assert_eq!(next_read_failures(0, &limited), 1);
    assert_eq!(next_read_failures(3, &limited), 4);
    assert_eq!(next_read_failures(u32::MAX, &limited), u32::MAX);
    assert_eq!(
        next_read_failures(5, &anyhow::anyhow!("live subscription closed")),
        1
    );
    assert_eq!(next_read_failures(0, &anyhow::anyhow!("protocol")), 1);
}

fn read_retry_delay(failures: u32, jitter_byte: u8) -> Duration {
    let shift = failures.saturating_sub(1).min(5);
    let seconds = (30_u64 << shift).min(15 * 60);
    Duration::from_millis(seconds * 1000 + seconds * 100 * u64::from(jitter_byte) / 255)
}

#[test]
fn read_retry_doubles_then_caps_before_jitter() {
    for (failures, seconds) in [(1, 30), (2, 60), (5, 480), (6, 900), (u32::MAX, 900)] {
        assert_eq!(read_retry_delay(failures, 0), Duration::from_secs(seconds));
        assert_eq!(
            read_retry_delay(failures, 255),
            Duration::from_millis(seconds * 1100)
        );
    }
}

pub(super) struct Worker {
    pub endpoint: Arc<Endpoint>,
    pub relays: BTreeMap<String, Relay>,
    pub(super) selection: RelaySelectionPolicy,
    verifier: CryptoVerifier,
    journal: WorkJournal,
    wake: Notify,
    /// Set when one item of a publication pass failed without failing the
    /// pass; surfaces as `Snapshot::degraded` (no identifiers are kept).
    pub failures: std::sync::atomic::AtomicBool,
}
impl Worker {
    pub fn input(&self) -> Ingress<'_, CryptoVerifier, Endpoint> {
        Ingress {
            verifier: &self.verifier,
            dispatcher: &self.endpoint,
            journal: &self.journal,
            clock: self.endpoint.clock,
        }
    }
    pub fn now(&self) -> u64 {
        (self.endpoint.clock)()
    }
    pub fn target(&self, peer: NodeId) -> Option<Target> {
        let key = self.endpoint.node.internet_peer(peer)?;
        self.endpoint
            .routes
            .routes()
            .iter()
            .any(|r| r.sender_public_key == key)
            .then_some(())?;
        self.endpoint.routes.relays_for(peer)
    }

    async fn routes_changed(&self) {
        while self.endpoint.current() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn read_loop(&self, operators: Vec<(String, Keys)>) {
        let mut rotation = operators
            .into_iter()
            .map(|op| (op, Reconcile::default(), 0_u32, Instant::now()))
            .collect::<Vec<_>>();
        let shared = rotation.len() > 1;
        loop {
            for ((op, keys), reconcile, failures, next_try) in &mut rotation {
                if !self.endpoint.current() {
                    return;
                }
                if *next_try > Instant::now() {
                    continue;
                }
                reconcile.trigger();
                let jitter = Uuid::new_v4().as_bytes()[0] % 61;
                let full = reconcile.due(self.now(), true, jitter).unwrap_or(false);
                let interval = if shared { 60 } else { 1770 + u64::from(jitter) };
                match self.receive(op, keys, full, interval).await {
                    Ok(()) => *failures = 0,
                    Err(e) => {
                        *failures = next_read_failures(*failures, &e);
                        *next_try = Instant::now()
                            + read_retry_delay(*failures, Uuid::new_v4().as_bytes()[0]);
                    }
                }
            }
            // A successful reader still has a past deadline and can rotate immediately.
            let Some(earliest) = rotation.iter().map(|entry| entry.3).min() else {
                return;
            };
            while self.endpoint.current() && Instant::now() < earliest {
                tokio::time::sleep_until(earliest.min(Instant::now() + Duration::from_secs(2)))
                    .await;
            }
        }
    }
    async fn receive(&self, op: &str, keys: &Keys, full: bool, interval: u64) -> Result<()> {
        let relay = &self.relays[op];
        let policy = self.endpoint.policy.clone();
        let signer = CoreAuthSigner::new(keys[0].0.clone())?;
        let connection = DirectConnector
            .connect(&relay.address, signer.pubkey(), policy.clone())
            .await?;
        let mut session = Session::new(connection);
        let partition = Partition {
            relay: relay.address.url.clone(),
            keys: keys.iter().map(|k| k.1).collect(),
            mode: policy.mode,
            generation: policy.number(),
            key_mode: "pair".into(),
        };
        let mut scan = Scan::begin(
            &self.endpoint.store,
            partition,
            policy,
            self.now(),
            true,
            full,
            relay.limits.command.unwrap_or(8192).min(8192),
        )
        .await?;
        let limits = Limits {
            slots: 4,
            bytes: relay.limits.command.unwrap_or(8192).min(8192),
            page: 256,
            suspect_cap: None,
        };
        session
            .catch_up(
                &mut scan,
                &self.endpoint.store,
                limits,
                &signer,
                &self.input(),
            )
            .await?;
        self.wake.notify_one();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(interval);
        while self.endpoint.current() {
            let Ok(reply) =
                tokio::time::timeout_at(deadline, session.listen(&signer, &self.input())).await
            else {
                break;
            };
            self.wake.notify_one();
            ensure!(reply? == Reply::Received, "live subscription closed");
        }
        Ok(())
    }

    fn refresh(
        &self,
        snapshot: &Mutex<Snapshot>,
        update: Option<&Result<BTreeMap<Uuid, MessageStatus>>>,
    ) {
        let rows = self.endpoint.node.internet_rows();
        let now = self.now().saturating_mul(1000);
        let mut state = snapshot.lock().unwrap();
        if let Some(result) = update {
            let failed = self
                .failures
                .swap(false, std::sync::atomic::Ordering::Relaxed);
            state.degraded = result.is_err() || failed;
            if let Ok(messages) = result {
                state.messages = messages.clone();
            }
        }
        state.messages.retain(|id, _| {
            rows.iter()
                .any(|row| row.message_id() == *id && row.internet_live(now))
        });
        for row in rows {
            if row.state == crate::outbox::DeliveryState::Delivered {
                state
                    .messages
                    .insert(row.message_id(), MessageStatus::Delivered);
            }
        }
    }

    async fn run(
        &self,
        mut commands: mpsc::Receiver<Command>,
        mut offers: mpsc::Receiver<Uuid>,
        snapshot: &Mutex<Snapshot>,
    ) {
        let mut controls = vec![];
        self.wake.notify_one();
        while self.endpoint.current() {
            let mut ack = None;
            tokio::select! {
                command = commands.recv() => match command {
                    None => break,
                    Some(Command::Sync(tx)) => ack=Some(tx),
                    Some(Command::Control(c)) => {
                        controls.retain(|old: &QueuedControl| old.control.id != c.control.id);
                        controls.push(c);
                    }
                },
                Some(_) = offers.recv() => { while offers.try_recv().is_ok() {} },
                _ = self.wake.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(10)) => {},
            }
            let publish = self.outbound(&mut controls);
            tokio::pin!(publish);
            let result = loop {
                tokio::select! {
                    result = &mut publish => break result,
                    Some(_) = offers.recv() => {
                        while offers.try_recv().is_ok() {}
                        // An unrelated slow relay must not hide a local receipt.
                        self.refresh(snapshot,None);
                        self.wake.notify_one();
                    }
                }
            };
            self.refresh(snapshot, Some(&result));
            if let Some(tx) = ack {
                let _ = tx.send(result.map(|_| ()));
            }
        }
    }
}

#[cfg(test)]
#[test]
fn copies_signed_under_two_keys_are_separate_publications() {
    let work = |signer: u8| super::invites::ControlWork {
        recipient: [7; 32],
        relays: vec![],
        signer: Zeroizing::new([signer; 32]),
        body: Body::Update(vec![1, 2, 3]),
    };
    assert_eq!(control_id(&work(1)), control_id(&work(1)));
    assert_ne!(control_id(&work(1)), control_id(&work(2)));
    let c = make_control(work(1), 10);
    assert_eq!(c.expires, 3610);
    assert_eq!(c.id, control_id(&work(1)));
}

#[cfg(test)]
#[path = "tests/chat_relay.rs"]
pub(crate) mod chat_relay;

#[test]
fn rotating_readers_never_send_other_inbox_keys() {
    let keys: Keys = (1..=3)
        .map(|i| (zeroize::Zeroizing::new([0; 32]), [i; 32]))
        .collect();
    let allowed = BTreeMap::from([
        ([1; 32], vec!["a".to_owned()]),
        ([2; 32], vec!["b".to_owned()]),
    ]);
    for (op, id) in [("a", 1), ("b", 2)] {
        let selected = reader_keys(&keys, Some(&allowed), op);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].1, [id; 32]);
    }
    assert!(reader_keys(&keys, Some(&allowed), "other").is_empty());
    assert_eq!(reader_keys(&keys, None, "static").len(), 3);
}

#[cfg(test)]
pub(super) async fn check_control_ticks(
    store: TransportStore,
    clock: fn() -> u64,
    recipients: [[u8; 32]; 2],
) -> Result<()> {
    let (tx, input) = mpsc::channel(1);
    let (commands, mut rx) = mpsc::channel(4);
    // The first submission holds the only permit for the entire first tick.
    let capacity = Arc::new(tokio::sync::Semaphore::new(1));
    let task = tokio::spawn(
        ControlLoop {
            store,
            input,
            commands,
            capacity: capacity.clone(),
            clock,
        }
        .run(),
    );
    // Keep the store clock fixed so ordinary scheduled retries cannot fire.
    let start = tokio::time::Instant::now();
    for (tick, recipient) in recipients.into_iter().enumerate() {
        let Some(Command::Control(queued)) =
            tokio::time::timeout(Duration::from_secs(61), rx.recv()).await?
        else {
            panic!("missing update")
        };
        assert_eq!(queued.control.target.recipient, recipient);
        assert_eq!(start.elapsed().as_secs(), tick as u64 * 60);
        if tick == 0 {
            capacity.add_permits(1);
        }
    }
    drop(tx);
    task.await?;
    assert!(rx.try_recv().is_err());
    Ok(())
}
