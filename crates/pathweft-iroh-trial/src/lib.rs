//! iroh direct-connection trial (D-98), step 2: the real runner behind
//! `pathweft_node::DirectRunner`. Deleted when the trial ends; nothing else
//! depends on this crate yet (step 3 connects Android).
//!
//! Privacy rules for this file: no address, key, secret or iroh error text
//! ever reaches a return value, a log line or a panic message. iroh errors
//! are matched structurally and mapped to fixed outcome words only; no
//! `tracing` subscriber is installed anywhere.

#![forbid(unsafe_code)]
#[cfg(panic = "abort")]
compile_error!("the iroh trial needs unwinding");

use iroh::dns::{BoxIter, DnsError, DnsResolver, Resolver, TxtRecordData};

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
use iroh::endpoint::{Connection, IncomingAddr, QuicTransportConfig, presets};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, NetReportConfig, RelayConfig, RelayMap, RelayMode,
    RelayUrl, SecretKey, TransportAddr, Watcher,
};
use n0_error::e;
use pathweft_node::{
    DirectMeasured, DirectNetKind, DirectPath, DirectProgress, DirectReadySignal, DirectRunRequest,
    DirectRunner, DirectRunnerOutcome, DirectStage, DirectVerdict,
};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, mpsc};
use std::time::Duration;
use tokio::sync::{Notify, mpsc as tmpsc, oneshot};
use zeroize::Zeroize;

pub const ALPN: &[u8] = b"pathweft/iroh-trial/1";
/// The one shipped relay. Trailing dot is iroh's own form for this host.
pub const RELAY_HOST: &str = "aps1-1.relay.n0.iroh.link.";

const CODE_DONE: u32 = 1;
const CODE_STOPPED: u32 = 2;
const CODE_PROTOCOL: u32 = 3;
const KIND_ECHO: u8 = 1;
const KIND_LAST: u8 = 2;
const KIND_VERDICT: u8 = 3;
const FRAME_LEN: usize = 64;
const MAX_FRAMES: usize = 34;
const MAX_ADMITTED: usize = 8;

/// All durations of a run, in one place so tests can shorten them.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub dns: Duration,
    pub bind: Duration,
    pub online_total: Duration,
    pub dial: Duration,
    pub wait_caller: Duration,
    pub handshake: Duration,
    pub measure: Duration,
    pub echo: Duration,
    pub last_echo_wait: Duration,
    pub verdicts: Duration,
    pub close_wait: Duration,
    pub ep_close: Duration,
    pub sample: Duration,
    pub hard_ask: Duration,
    pub hard_answer: Duration,
    pub slot_wait: Duration,
    pub flush: Duration,
    pub shutdown: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            dns: Duration::from_secs(5),
            bind: Duration::from_secs(5),
            online_total: Duration::from_secs(15),
            dial: Duration::from_secs(20),
            wait_caller: Duration::from_secs(180),
            handshake: Duration::from_secs(10),
            measure: Duration::from_secs(30),
            echo: Duration::from_secs(1),
            last_echo_wait: Duration::from_secs(2),
            verdicts: Duration::from_secs(3),
            close_wait: Duration::from_secs(1),
            ep_close: Duration::from_secs(1),
            sample: Duration::from_millis(100),
            // Below the module caps (80 s dial phase, 250 s answering).
            // Worst-case sums from these constants are checked against
            // the caps in test 20; hard limits must cover the whole run.
            // One answerer case is NOT covered by that sum: a caller
            // accepted near the end of the 180 s wait who then vanishes
            // (QUIC's 30 s idle timeout, and the asker's 2 s echo wait
            // on its side) can run past `hard_answer`. The result is
            // then Error on the answerer's row only. That is accepted
            // because the node's answering cap is 250 s: there is no
            // room to cover it without giving up the probe.
            hard_ask: Duration::from_secs(77),
            hard_answer: Duration::from_secs(245),
            slot_wait: Duration::from_secs(2),
            flush: Duration::from_millis(200),
            shutdown: Duration::from_millis(750),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Ask,
    Answer,
}

/// Normalise a host name for comparison: lower case, no trailing dot.
fn norm_host(host: &str) -> String {
    let h = host.trim_end_matches('.');
    h.to_ascii_lowercase()
}

/// A resolver that answers exactly one host from a pre-looked-up result and
/// refuses everything else. The system lookup happens once, before iroh
/// starts, under our own timer (step2-spec section 2: never `lookup_host`
/// inside iroh's 3 s windows).
#[derive(Clone)]
pub struct FixedHost {
    host: String,
    v4: Vec<Ipv4Addr>,
    v6: Vec<Ipv6Addr>,
}

impl FixedHost {
    pub fn new(host: &str, v4: Vec<Ipv4Addr>, v6: Vec<Ipv6Addr>) -> Self {
        Self {
            host: norm_host(host),
            v4,
            v6,
        }
    }
    fn matches(&self, host: &str) -> bool {
        norm_host(host) == self.host
    }
}

impl fmt::Debug for FixedHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FixedHost")
    }
}

impl Resolver for FixedHost {
    fn lookup_ipv4(&self, host: String) -> BoxFuture<Result<BoxIter<Ipv4Addr>, DnsError>> {
        let out: Result<BoxIter<Ipv4Addr>, DnsError> = if self.matches(&host) && !self.v4.is_empty()
        {
            Ok(Box::new(self.v4.clone().into_iter()) as BoxIter<Ipv4Addr>)
        } else {
            Err(e!(DnsError::NoResponse {}))
        };
        Box::pin(async move { out })
    }
    fn lookup_ipv6(&self, host: String) -> BoxFuture<Result<BoxIter<Ipv6Addr>, DnsError>> {
        let out: Result<BoxIter<Ipv6Addr>, DnsError> = if self.matches(&host) && !self.v6.is_empty()
        {
            Ok(Box::new(self.v6.clone().into_iter()) as BoxIter<Ipv6Addr>)
        } else {
            Err(e!(DnsError::NoResponse {}))
        };
        Box::pin(async move { out })
    }
    fn lookup_txt(&self, _host: String) -> BoxFuture<Result<BoxIter<TxtRecordData>, DnsError>> {
        Box::pin(async move { Err(e!(DnsError::NoResponse {})) })
    }
    fn clear_cache(&self) {}
    fn reset(&self) -> Box<dyn Resolver> {
        Box::new(self.clone())
    }
}

/// Shipped admission rule: only the expected peer, through the expected relay.
fn admit(from: &IncomingAddr, peer: &EndpointId, relay: &RelayUrl) -> bool {
    matches!(from, IncomingAddr::Relay { url, endpoint_id } if endpoint_id == peer && url == relay)
}

/// One owned snapshot of the selected path. Plain data, safe across awaits
/// and usable in tests without a connection.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sample {
    Ip { v6: bool, lan: bool },
    Relay,
}

impl Sample {
    fn path_word(self) -> Option<DirectPath> {
        match self {
            Sample::Ip { v6: true, .. } => Some(DirectPath::V6),
            Sample::Ip { v6: false, .. } => Some(DirectPath::V4),
            Sample::Relay => None,
        }
    }
}

/// Same-LAN test on plain addresses (spec 4.4): private, link-local, or the
/// same /64 as our local address. The caller adds the Wi-Fi condition.
fn ip_is_lan(peer: IpAddr, local: Option<IpAddr>) -> bool {
    match (peer, local) {
        (IpAddr::V4(p), _) => p.is_private() || p.is_link_local() || p.is_loopback(),
        (IpAddr::V6(p), Some(IpAddr::V6(l))) => {
            p.is_unique_local() || p.is_unicast_link_local() || p.is_loopback() || same_64(p, l)
        }
        (IpAddr::V6(p), _) => p.is_unique_local() || p.is_unicast_link_local() || p.is_loopback(),
    }
}

fn same_64(a: Ipv6Addr, b: Ipv6Addr) -> bool {
    let (x, y) = (a.octets(), b.octets());
    x[..8] == y[..8]
}

/// Snapshot the selected path of `conn`; `None` when nothing is selected
/// (normal for a moment when a path is dropped) or the kind is not IP/relay.
fn sample(conn: &Connection) -> Option<Sample> {
    let paths = conn.paths();
    let p = paths.iter().find(|p| p.is_selected())?;
    match p.remote_addr() {
        TransportAddr::Ip(a) => {
            let local = match p.local_addr() {
                iroh::endpoint::LocalTransportAddr::Ip(local) => *local,
                _ => None,
            };
            Some(Sample::Ip {
                v6: a.is_ipv6(),
                lan: ip_is_lan(a.ip(), local),
            })
        }
        TransportAddr::Relay(_) => Some(Sample::Relay),
        _ => None,
    }
}

/// Transport limits (spec section 2). The limit is on what the peer may open,
/// so the asker allows none; idle timeouts are left alone on purpose.
fn transport_idle(role: Role, idle: Option<Duration>) -> QuicTransportConfig {
    let mut builder = QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(iroh::endpoint::VarInt::from_u32(match role {
            Role::Answer => 1,
            Role::Ask => 0,
        }))
        .max_concurrent_uni_streams(iroh::endpoint::VarInt::from_u32(0))
        .stream_receive_window(iroh::endpoint::VarInt::from_u32(16 * 1024))
        .receive_window(iroh::endpoint::VarInt::from_u32(16 * 1024))
        .send_window(16 * 1024)
        .datagram_receive_buffer_size(None);
    if let Some(d) = idle
        && let Ok(v) = iroh::endpoint::IdleTimeout::try_from(d)
    {
        builder = builder.max_idle_timeout(Some(v));
    }
    builder.build()
}

/// The shipped net-report config: captive-portal probe off, HTTPS probes on.
fn net_report_config() -> NetReportConfig {
    let mut net = NetReportConfig::default();
    net.captive_portal_check = false;
    net
}

/// The shipped relay: one entry, the AP relay, UDP port from iroh's default.
fn shipped_relay() -> (RelayMap, RelayUrl) {
    let url: RelayUrl = format!("https://{RELAY_HOST}").parse().unwrap_or_else(|_| {
        // The constant is a valid URL by construction; this branch is dead
        // but must not panic with content. Fall back to the parsed default
        // form iroh itself uses.
        format!("https://{}", iroh::defaults::prod::AP_RELAY_HOSTNAME)
            .parse()
            .unwrap_or_else(|_| {
                "https://aps1-1.relay.n0.iroh.link."
                    .parse()
                    .expect("constant")
            })
    });
    (RelayMap::from(RelayConfig::from(url.clone())), url)
}

/// Plain kinds of dial failure, mapped from iroh errors without formatting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DialKind {
    TimedOut,
    Reset,
    Stopped,
    Other,
}

/// Spec 4.1: before a connection, what a dial failure becomes.
fn classify_before_connect(kind: DialKind, relay_connected_now: bool) -> DirectRunnerOutcome {
    match kind {
        DialKind::Stopped => DirectRunnerOutcome::PeerStopped,
        DialKind::TimedOut | DialKind::Reset => {
            if relay_connected_now {
                DirectRunnerOutcome::DialFailed
            } else {
                DirectRunnerOutcome::RelayDown
            }
        }
        DialKind::Other => DirectRunnerOutcome::Error,
    }
}

/// Spec 4.3: the verdict at the fixing moment. `sample` is `None` when no
/// path was selected even after the grace sampling; `last_echo` is whether
/// the LAST echo came back (the answerer substitutes receiving VERDICT).
fn fix_verdict(selected: Option<Sample>, last_echo: bool) -> DirectVerdict {
    match selected {
        Some(Sample::Ip { .. }) if last_echo => DirectVerdict::Direct,
        _ => DirectVerdict::Relay,
    }
}

/// Spec 3/4.1: a panic flag turns these into `Error`; a finished measurement
/// with exchanged verdicts stays.
fn panic_adjust(outcome: DirectRunnerOutcome, panicked: bool) -> DirectRunnerOutcome {
    if !panicked {
        return outcome;
    }
    match outcome {
        DirectRunnerOutcome::DialFailed
        | DirectRunnerOutcome::RelayDown
        | DirectRunnerOutcome::Measured(DirectMeasured {
            peer_verdict: None, ..
        }) => DirectRunnerOutcome::Error,
        other => other,
    }
}

fn median_ms(mut v: Vec<u64>) -> Option<u64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    Some(v[v.len() / 2])
}

// --- test-only network configuration ---------------------------------------

/// Injected faults for Level 1 tests (spec section 5). Only test networks
/// can set one; the shipped runner always passes `None`.
#[derive(Clone)]
pub enum Fault {
    PanicInRun,
    PanicInTask,
    Spin(Arc<AtomicBool>),
}

/// Test network: loopback endpoints, or a local relay from `relay-tests`.
/// Shipped code cannot name this type.
#[cfg(any(test, feature = "test-support"))]
pub struct TestNet {
    /// `(map, url, tls config)` of a local relay; `None` means loopback only.
    pub relay: Option<(RelayMap, RelayUrl, Option<iroh::tls::CaTlsConfig>)>,
    /// Loopback address the asker dials.
    pub peer_ip: Option<std::net::SocketAddr>,
    /// Admit direct IP callers (loopback tests need this).
    pub allow_ip_caller: bool,
    /// Drop IP transports entirely (forced-relay test R2).
    pub clear_ip_transports: bool,
    /// Test hook: when set, the bound loopback address is sent here once
    /// per run, after iroh binds port 0. Tests learn the address this way
    /// instead of probing a port, freeing it and racing other tests for it.
    pub bound_tx:
        Option<Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<std::net::SocketAddr>>>>>,
    /// Bind only this loopback IP (and clear the default transports), so
    /// the endpoint has sockets of one address family only.
    pub only_ip: Option<std::net::IpAddr>,
    /// Short QUIC idle timeout for the connection-dies test (13) only.
    pub idle_timeout: Option<Duration>,
    pub limits: Limits,
    pub fault: Option<Fault>,
}

#[cfg(any(test, feature = "test-support"))]
impl Default for TestNet {
    fn default() -> Self {
        Self {
            relay: None,
            peer_ip: None,
            allow_ip_caller: true,
            clear_ip_transports: false,
            bound_tx: Some(Arc::new(std::sync::Mutex::new(None))),
            only_ip: None,
            idle_timeout: None,
            limits: Limits::default(),
            fault: None,
        }
    }
}

/// Step 3 (section 5): a test network through a local relay whose one
/// certificate is the only trusted root. Never `insecure_skip_verify`:
/// that needs iroh's `test-utils` feature and would pull its packages
/// into the main lock. The Android crate names no iroh type, so this
/// helper builds the whole `TestNet` from plain values.
#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::result_unit_err)] // the step 3 signature: Err(()) carries no detail to leak
pub fn test_relay_net(
    url: &str,
    quic_port: u16,
    cert_der: Vec<u8>,
    limits: Limits,
) -> Result<TestNet, ()> {
    let url: RelayUrl = url.parse().map_err(|_| ())?;
    let mut cfg = RelayConfig::from(url.clone());
    if quic_port != 0 {
        // `From<RelayUrl>` always carries a QUIC config; only its port moves.
        match &mut cfg.quic {
            Some(q) => q.port = quic_port,
            None => return Err(()),
        }
    }
    let map = RelayMap::from(cfg);
    let ca = iroh::tls::CaTlsConfig::custom_roots([cert_der.into()]);
    Ok(TestNet {
        relay: Some((map, url, Some(ca))),
        peer_ip: None,
        allow_ip_caller: false,
        clear_ip_transports: false,
        idle_timeout: None,
        limits,
        fault: None,
        ..TestNet::default()
    })
}

#[cfg(any(test, feature = "test-support"))]
fn norm_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

/// Step 3 (section 5): with the relay off, bind a throwaway endpoint and
/// poll its disclosed addresses for up to 3 s; true only when every
/// expected address is among them. Answers yes/no only: the addresses
/// themselves never leave this crate through this helper.
#[cfg(any(test, feature = "test-support"))]
pub async fn probe_addresses(expect: &[IpAddr]) -> bool {
    if expect.is_empty() {
        return true;
    }
    let want: Vec<IpAddr> = expect.iter().map(|ip| norm_ip(*ip)).collect();
    let ep = Endpoint::builder(presets::Minimal)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await;
    let Ok(ep) = ep else { return false };
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let found = loop {
        let have: Vec<IpAddr> = ep
            .addr()
            .addrs
            .iter()
            .filter_map(|a| match a {
                TransportAddr::Ip(s) => Some(norm_ip(s.ip())),
                _ => None,
            })
            .collect();
        if want.iter().all(|w| have.contains(w)) {
            break true;
        }
        if std::time::Instant::now() >= deadline {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let _ = tokio::time::timeout(Duration::from_secs(1), ep.close()).await;
    found
}

/// Step 3 (section 5): one system lookup of `host` through the same
/// `prelookup` every run does before iroh starts. True when the name
/// resolves through the host resolver (Android's `getaddrinfo` on a
/// phone, libc here). No address is returned.
#[cfg(any(test, feature = "test-support"))]
pub async fn lookup_ok(host: &str) -> bool {
    let stop = StopSignal::new();
    prelookup(host, 443, &Limits::default(), &stop)
        .await
        .is_ok()
}

#[cfg(any(test, feature = "test-support"))]
fn admit_test(
    from: &IncomingAddr,
    peer: &EndpointId,
    relay: Option<&RelayUrl>,
    allow_ip: bool,
) -> bool {
    // Relay callers go through the shipped `admit` (tests 2, 4 and R4
    // exercise it this way); only direct IP callers get the test waiver.
    match from {
        IncomingAddr::Relay { .. } => relay.is_some_and(|u| admit(from, peer, u)),
        IncomingAddr::Ip(_) => allow_ip,
        _ => false,
    }
}

// --- stop signal and panic hook --------------------------------------------

#[derive(Clone)]
struct StopSignal {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl StopSignal {
    fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        }
    }
    fn request(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    fn is_set(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
    async fn waited(&self) {
        loop {
            if self.is_set() {
                return;
            }
            let n = self.notify.notified();
            tokio::pin!(n);
            if self.is_set() {
                return;
            }
            n.await;
        }
    }
}

static PANICKED: AtomicBool = AtomicBool::new(false);
static HOOK: Once = Once::new();

thread_local! {
    /// The panic flag of the runner whose runtime this thread serves, set
    /// by the runtime's `on_thread_start`. Keeps parallel runs (and tests)
    /// from crediting one run's panic to another.
    static RUN_FLAG: std::cell::RefCell<Option<Arc<AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

/// Install once: panics on `pw-direct*` threads set the flag and print
/// nothing (a message could hold an address); other panics keep the
/// previous hook. `ndk-context` panics are expected on Android and ignored.
fn install_hook() {
    HOOK.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            let ours = thread.name().is_some_and(|n| n.starts_with("pw-direct"));
            let ndk = info
                .location()
                .is_some_and(|l| l.file().contains("ndk-context"));
            if ours && !ndk {
                let local = RUN_FLAG.try_with(|f| f.borrow().clone()).ok().flatten();
                match local {
                    Some(flag) => flag.store(true, Ordering::SeqCst),
                    None => PANICKED.store(true, Ordering::SeqCst),
                }
            } else {
                prev(info);
            }
        }));
    });
}

// --- runner, control thread, slot ------------------------------------------

#[derive(Clone, Copy)]
enum Msg {
    Stop,
    Done(DirectRunnerOutcome),
}

struct StopGuard {
    tx: Option<mpsc::Sender<Msg>>,
}

impl Drop for StopGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Msg::Stop);
        }
    }
}

struct RunCfg {
    role: Role,
    run_bytes: [u8; 16],
    peer_key: [u8; 32],
    secret: [u8; 32],
    facts_wifi: bool,
    ready: Option<DirectReadySignal>,
    progress: ProgressCell,
}

/// Where the latest call is, for the screen: fixed words and times only.
type ProgressCell = Arc<Mutex<Option<ProgressState>>>;

struct ProgressState {
    run: String,
    stage: DirectStage,
    since: std::time::Instant,
    connect_ms: Option<u64>,
}

fn set_stage(cell: &ProgressCell, stage: DirectStage) {
    let mut state = cell.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(state) = state.as_mut() {
        state.stage = stage;
    }
}

/// The step "trying directly" begins when the two phones are connected.
fn set_connected(cell: &ProgressCell, since: std::time::Instant, connect_ms: u64) {
    let mut state = cell.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(state) = state.as_mut() {
        state.stage = DirectStage::Trying;
        state.since = since;
        state.connect_ms = Some(connect_ms);
    }
}

impl Drop for RunCfg {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

#[derive(Clone)]
enum NetCfg {
    Shipped,
    #[cfg(any(test, feature = "test-support"))]
    Test(Arc<TestNet>),
}

struct Active {
    stop_tx: mpsc::Sender<Msg>,
    token: u64,
}

static SLOT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Clears the slot on drop, including when the control thread panics
/// (finding 7: a thread-start failure must not wedge every later run).
struct SlotGuard {
    inner: Arc<Inner>,
    token: u64,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut slot = self.inner.slot.lock().unwrap_or_else(|p| p.into_inner());
        if slot.as_ref().is_some_and(|a| a.token == self.token) {
            *slot = None;
        }
    }
}

struct Inner {
    slot: Mutex<Option<Active>>,
    alive: Arc<AtomicUsize>,
    panicked: Arc<AtomicBool>,
    net: NetCfg,
    /// The cell of the latest call; each call gets its own.
    progress: Mutex<ProgressCell>,
}

impl Inner {
    /// A fresh cell content for a new call, and the cell itself for its run.
    fn start_progress(&self, run: &str) -> ProgressCell {
        let cell: ProgressCell = Arc::new(Mutex::new(Some(ProgressState {
            run: run.to_owned(),
            stage: DirectStage::Connecting,
            since: std::time::Instant::now(),
            connect_ms: None,
        })));
        *self.progress.lock().unwrap_or_else(|p| p.into_inner()) = cell.clone();
        cell
    }

    fn limits(&self) -> Limits {
        match &self.net {
            NetCfg::Shipped => Limits::default(),
            #[cfg(any(test, feature = "test-support"))]
            NetCfg::Test(n) => n.limits,
        }
    }
    fn alive_count(&self) -> usize {
        self.alive.load(Ordering::SeqCst)
    }
}

/// The shipped runner. One run at a time; see the spec section 3 diagram.
pub struct IrohRunner {
    inner: Arc<Inner>,
}

impl IrohRunner {
    pub fn new() -> Self {
        install_hook();
        Self {
            inner: Arc::new(Inner {
                slot: Mutex::new(None),
                alive: Arc::new(AtomicUsize::new(0)),
                panicked: Arc::new(AtomicBool::new(false)),
                progress: Default::default(),
                net: NetCfg::Shipped,
            }),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_test_net(net: TestNet) -> Self {
        install_hook();
        Self {
            inner: Arc::new(Inner {
                slot: Mutex::new(None),
                alive: Arc::new(AtomicUsize::new(0)),
                panicked: Arc::new(AtomicBool::new(false)),
                progress: Default::default(),
                net: NetCfg::Test(Arc::new(net)),
            }),
        }
    }

    /// Test/support introspection: runtime threads still running.
    #[cfg(any(test, feature = "test-support"))]
    pub fn alive(&self) -> usize {
        self.inner.alive_count()
    }

    /// Test hook: install a sender for the bound loopback address of the
    /// next run and return its receiver. Re-install before each run that
    /// needs the address (a runner is reusable). Shipped builds have no
    /// `TestNet`, so this method does not exist there.
    #[cfg(any(test, feature = "test-support"))]
    pub fn bound_receiver(&self) -> tokio::sync::oneshot::Receiver<std::net::SocketAddr> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if let NetCfg::Test(n) = &self.inner.net
            && let Some(cell) = &n.bound_tx
        {
            *cell.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
        }
        rx
    }
}

impl Default for IrohRunner {
    fn default() -> Self {
        Self::new()
    }
}

fn run_bytes_of(run: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    if run.len() == 32
        && let Ok(bytes) = hex_decode(run)
    {
        out.copy_from_slice(&bytes);
        return out;
    }
    // Node runs are 32 hex chars (16 bytes); anything else is hashed down
    // by truncation of its bytes so the wire form stays 16 bytes.
    let b = run.as_bytes();
    let n = b.len().min(16);
    out[..n].copy_from_slice(&b[..n]);
    out
}

fn hex_decode(s: &str) -> Result<[u8; 16], ()> {
    let mut out = [0u8; 16];
    let b = s.as_bytes();
    if b.len() != 32 {
        return Err(());
    }
    for i in 0..16 {
        let hi = hex_val(b[2 * i])?;
        let lo = hex_val(b[2 * i + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_val(c: u8) -> Result<u8, ()> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(()),
    }
}

fn start(
    inner: Arc<Inner>,
    cfg: RunCfg,
) -> Pin<Box<dyn Future<Output = DirectRunnerOutcome> + Send>> {
    let limits = inner.limits();
    let hard = match cfg.role {
        Role::Ask => limits.hard_ask,
        Role::Answer => limits.hard_answer,
    };
    // One channel for Stop and Done (finding 8): the control thread blocks
    // in a single recv_timeout instead of polling.
    let (stop_tx, msg_rx) = mpsc::channel::<Msg>();
    let (out_tx, out_rx) = oneshot::channel::<DirectRunnerOutcome>();
    let stop_signal = StopSignal::new();
    let ctl_signal = stop_signal.clone();
    let ctl_inner = inner.clone();
    let slot_tx = stop_tx.clone();
    let _ = std::thread::Builder::new()
        .name("pw-direct".to_owned())
        .spawn(move || {
            control(
                ctl_inner, cfg, ctl_signal, slot_tx, msg_rx, out_tx, hard, limits,
            )
        });
    let guard = StopGuard { tx: Some(stop_tx) };
    Box::pin(async move {
        let _guard = guard;
        out_rx.await.unwrap_or(DirectRunnerOutcome::Error)
    })
}

#[allow(clippy::too_many_arguments)]
fn control(
    inner: Arc<Inner>,
    cfg: RunCfg,
    stop_signal: StopSignal,
    slot_tx: mpsc::Sender<Msg>,
    msg_rx: mpsc::Receiver<Msg>,
    out_tx: oneshot::Sender<DirectRunnerOutcome>,
    hard: Duration,
    limits: Limits,
) {
    // Acquire the one slot, waiting briefly for a finishing run. The slot
    // guard clears it on drop, including a panic in this thread.
    let token = SLOT_SEQ.fetch_add(1, Ordering::SeqCst);
    let deadline = std::time::Instant::now() + limits.slot_wait;
    let acquired = loop {
        {
            let mut slot = inner.slot.lock().unwrap_or_else(|p| p.into_inner());
            if slot.is_none() {
                *slot = Some(Active {
                    stop_tx: slot_tx.clone(),
                    token,
                });
                break true;
            }
        }
        if std::time::Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if !acquired || inner.alive_count() > 0 {
        if acquired {
            let mut slot = inner.slot.lock().unwrap_or_else(|p| p.into_inner());
            if slot.as_ref().is_some_and(|a| a.token == token) {
                *slot = None;
            }
        }
        let _ = out_tx.send(DirectRunnerOutcome::Error);
        return;
    }
    let _slot_guard = SlotGuard {
        inner: inner.clone(),
        token,
    };
    inner.panicked.store(false, Ordering::SeqCst);
    let alive = inner.alive.clone();
    let alive_start = {
        let a = alive.clone();
        let flag = inner.panicked.clone();
        move || {
            let _ = RUN_FLAG.try_with(|f| *f.borrow_mut() = Some(flag.clone()));
            a.fetch_add(1, Ordering::SeqCst);
        }
    };
    let alive_stop = {
        let a = alive.clone();
        move || {
            let _ = RUN_FLAG.try_with(|f| *f.borrow_mut() = None);
            a.fetch_sub(1, Ordering::SeqCst);
        }
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(4)
        .thread_name("pw-direct-rt")
        .on_thread_start(alive_start)
        .on_thread_stop(alive_stop)
        .enable_all()
        .build();
    let rt = match rt {
        Ok(rt) => rt,
        Err(_) => {
            let _ = out_tx.send(DirectRunnerOutcome::Error);
            return;
        }
    };
    let net = inner.net.clone();
    let fault: Option<Fault> = match &net {
        NetCfg::Shipped => None,
        #[cfg(any(test, feature = "test-support"))]
        NetCfg::Test(n) => n.fault.clone(),
    };
    let spawn_signal = stop_signal.clone();
    let done_tx = slot_tx.clone();
    rt.spawn(async move {
        // Outer wrapper: a panic in `run` still yields Done(Error), so the
        // control thread's single blocking wait always wakes.
        let outcome = match tokio::spawn(run(cfg, spawn_signal, net, fault)).await {
            Ok(o) => o,
            Err(_) => DirectRunnerOutcome::Error,
        };
        let _ = done_tx.send(Msg::Done(outcome));
    });
    // One blocking wait for Done, Stop, or the hard limit (finding 8). The
    // hard limit is this plain OS wait, outside tokio, so it always fires.
    let outcome: Option<DirectRunnerOutcome> = match msg_rx.recv_timeout(hard) {
        Ok(Msg::Done(o)) => Some(o),
        Ok(Msg::Stop) => {
            stop_signal.request();
            // Finding A: the node aborts the task *and* calls stop(), so a
            // second Stop arrives during the flush. Loop until the flush
            // deadline, ignoring further Stops, so the STOPPED close gets
            // its full flush window instead of an instant shutdown.
            let flush_deadline = std::time::Instant::now() + limits.flush;
            let mut found = None;
            loop {
                let remaining = flush_deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match msg_rx.recv_timeout(remaining) {
                    Ok(Msg::Done(o)) => {
                        found = Some(o);
                        break;
                    }
                    Ok(Msg::Stop) => continue,
                    Err(_) => break,
                }
            }
            Some(found.unwrap_or(DirectRunnerOutcome::PeerStopped))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            stop_signal.request();
            Some(DirectRunnerOutcome::Error)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Some(DirectRunnerOutcome::Error),
    };
    rt.shutdown_timeout(limits.shutdown);
    let panicked =
        inner.panicked.swap(false, Ordering::SeqCst) || PANICKED.swap(false, Ordering::SeqCst);
    let outcome = panic_adjust(outcome.unwrap_or(DirectRunnerOutcome::Error), panicked);
    // The outcome is sent after the runtime is gone, so runs never overlap.
    let _ = out_tx.send(outcome);
}

// --- the run itself ---------------------------------------------------------

fn relay_connected(ep: &Endpoint) -> bool {
    ep.home_relay_status()
        .get()
        .iter()
        .any(|s| s.is_connected())
}

/// The relay-up decision (finding 2): up only if iroh says connected
/// AND the TCP probe succeeded. Pure, for the decision-table test.
fn relay_decision(connected: bool, probe_ok: Option<bool>) -> bool {
    connected && probe_ok.unwrap_or(false)
}

/// Is the configured relay up right now (spec 4.1 "connected now")?
/// iroh's home-relay status can keep reporting "connected" for many
/// seconds after the relay goes away (measured 2026-12-24: still
/// connected 8 s after the server stopped, while a fresh endpoint could
/// not come online), and a bare TCP answer is not enough either (the
/// relay may be restarting or refusing us). So: up only if iroh says
/// connected AND a probe of the first lookup's addresses succeeds.
/// All addresses are tried in parallel, retried until 4 s in total
/// (a lost first SYN is retried by the kernel within one connect; a
/// fast refusal is retried by us). The probe never starts after a stop
/// and ends at once on stop; it fits inside the hard limits (worst
/// asker path 15+20+30+2+0.5+3+4+1 = 75.5 s < 77 s hard). Returns None when stopped.
async fn relay_up_now(ep: &Endpoint, prepared: &Prepared, stop: &StopSignal) -> Option<bool> {
    if stop.is_set() {
        return None;
    }
    if prepared.relay_url().is_none() {
        return Some(true);
    }
    if !relay_connected(ep) {
        return Some(false);
    }
    let port = prepared.relay_port();
    // The pre-lookup used the relay URL's port; socket addresses from it
    // already carry that port, but rebuild defensively from the IPs.
    let targets: Vec<SocketAddr> = prepared
        .addrs()
        .iter()
        .map(|a| SocketAddr::new(a.ip(), port))
        .collect();
    if targets.is_empty() {
        return Some(relay_decision(relay_connected(ep), Some(false)));
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    loop {
        if stop.is_set() {
            return None;
        }
        let mut set = tokio::task::JoinSet::new();
        for a in &targets {
            let a = *a;
            set.spawn(async move { tokio::net::TcpStream::connect(a).await.is_ok() });
        }
        let mut probe_ok = false;
        let mut left = targets.len();
        while left > 0 {
            tokio::select! {
                biased;
                _ = stop.waited() => return None,
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                    left = 0;
                }
                j = set.join_next() => {
                    left -= 1;
                    if matches!(j, Some(Ok(true))) {
                        probe_ok = true;
                        break;
                    }
                }
            }
        }
        if probe_ok {
            return Some(relay_decision(relay_connected(ep), Some(true)));
        }
        if std::time::Instant::now() >= deadline {
            return Some(relay_decision(relay_connected(ep), Some(false)));
        }
        tokio::select! {
            biased;
            _ = stop.waited() => return None,
            _ = tokio::time::sleep(Duration::from_millis(150)) => {}
        }
    }
}

/// Map an iroh `ConnectionError` (noq-proto) to a plain kind:
/// `ApplicationClosed` with our STOPPED code is `Stopped`; `TimedOut` and
/// `Reset` keep their names; every other variant (`VersionMismatch`,
/// `TransportError`, `ConnectionClosed`, `LocallyClosed`,
/// `CidsExhausted`, and any future one) is `Other`.
fn conn_err_kind(err: &iroh::endpoint::ConnectionError) -> DialKind {
    match err {
        iroh::endpoint::ConnectionError::ApplicationClosed(c)
            if c.error_code == iroh::endpoint::VarInt::from_u32(CODE_STOPPED) =>
        {
            DialKind::Stopped
        }
        iroh::endpoint::ConnectionError::TimedOut => DialKind::TimedOut,
        iroh::endpoint::ConnectionError::Reset => DialKind::Reset,
        _ => DialKind::Other,
    }
}

/// Map a `ConnectError` from `Endpoint::connect` (iroh 1.7.0:
/// `endpoint.rs:1003`, `endpoint/connection.rs:467`, `endpoint.rs:977`;
/// every variant of each, read in source) to a plain kind:
///
/// | Error | Kind |
/// |---|---|
/// | `ConnectError::Connection { ConnectionError }` | inner mapping below |
/// | `ConnectError::Connecting { ConnectionError { ConnectionError } }` | inner |
/// | `ConnectError::Connecting { HandshakeFailure { AuthenticationError } }` | Other (wrong key/ALPN → Error row) |
/// | `ConnectError::Connecting { InternalConsistencyError }` | Other |
/// | `ConnectError::Connecting { LocallyRejected }` | Other |
/// | `ConnectError::Connect { SelfConnect }` | Other |
/// | `ConnectError::Connect { NoAddress }` | Other |
/// | `ConnectError::Connect { Noq { QuicConnectError } }` (proto `ConnectError`: EndpointStopping, CidsExhausted, InvalidServerName, InvalidRemoteAddress, NoDefaultClientConfig, UnsupportedVersion) | Other |
/// | `ConnectError::Connect { InternalConsistencyError }` | Other |
/// | `ConnectError::Connect { LocallyRejected }` | Other |
/// | `ConnectError::Connect { EndpointClosed }` | Other |
/// | `ConnectError::Connect { InvalidAlpn }` | Other |
///
/// Inner `ConnectionError` mapping is `conn_err_kind`. Note `connect()`
/// awaits the `Connecting` future, so a failure mid-handshake arrives as
/// the nested `Connecting` form, not `Connection` (finding 3).
fn dial_kind(err: &iroh::endpoint::ConnectError) -> DialKind {
    use iroh::endpoint::{ConnectError, ConnectingError};
    match err {
        ConnectError::Connection { source, .. } => conn_err_kind(source),
        ConnectError::Connecting {
            source: ConnectingError::ConnectionError { source, .. },
            ..
        } => conn_err_kind(source),
        _ => DialKind::Other,
    }
}

fn classify_close(reason: Option<&iroh::endpoint::ConnectionError>) -> DialKind {
    match reason {
        Some(e) => conn_err_kind(e),
        None => DialKind::Other,
    }
}

/// One system lookup of the relay host, before iroh starts (spec section 2).
async fn prelookup(
    host: &str,
    port: u16,
    limits: &Limits,
    stop: &StopSignal,
) -> Result<(FixedHost, Vec<SocketAddr>), DirectRunnerOutcome> {
    let fut = tokio::net::lookup_host((host, port));
    let res = tokio::select! {
        biased;
        _ = stop.waited() => return Err(DirectRunnerOutcome::PeerStopped),
        r = tokio::time::timeout(limits.dns, fut) => r,
    };
    let addrs = match res {
        Ok(Ok(a)) => a,
        _ => return Err(DirectRunnerOutcome::RelayDown),
    };
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    let mut all: Vec<SocketAddr> = Vec::new();
    for a in addrs {
        all.push(a);
        match a.ip() {
            IpAddr::V4(x) => v4.push(x),
            IpAddr::V6(x) => {
                if let Some(mapped) = x.to_ipv4_mapped() {
                    v4.push(mapped);
                } else {
                    v6.push(x);
                }
            }
        }
    }
    if v4.is_empty() && v6.is_empty() {
        return Err(DirectRunnerOutcome::RelayDown);
    }
    Ok((FixedHost::new(host, v4, v6), all))
}

#[derive(Clone)]
#[cfg_attr(not(any(test, feature = "test-support")), allow(dead_code))]
enum Prepared {
    Shipped {
        url: RelayUrl,
        addrs: Vec<SocketAddr>,
    },
    #[cfg(any(test, feature = "test-support"))]
    TestRelay {
        url: RelayUrl,
        addrs: Vec<SocketAddr>,
    },
    Loopback,
}

impl Prepared {
    fn relay_url(&self) -> Option<&RelayUrl> {
        match self {
            Prepared::Shipped { url, .. } => Some(url),
            #[cfg(any(test, feature = "test-support"))]
            Prepared::TestRelay { url, .. } => Some(url),
            Prepared::Loopback => None,
        }
    }
    fn is_loopback(&self) -> bool {
        matches!(self, Prepared::Loopback)
    }
    /// Addresses from the one pre-iroh lookup; the relay probe reuses
    /// these and never resolves again (finding 2).
    fn addrs(&self) -> &[SocketAddr] {
        match self {
            Prepared::Shipped { addrs, .. } => addrs,
            #[cfg(any(test, feature = "test-support"))]
            Prepared::TestRelay { addrs, .. } => addrs,
            Prepared::Loopback => &[],
        }
    }
    fn relay_port(&self) -> u16 {
        self.relay_url()
            .and_then(|u| u.port_or_known_default())
            .unwrap_or(443)
    }
}

async fn build_endpoint(
    cfg: &RunCfg,
    net: &NetCfg,
    prepared: &Prepared,
    resolver: Option<FixedHost>,
) -> Result<Endpoint, ()> {
    let secret = SecretKey::from_bytes(&cfg.secret);
    let alpns = match cfg.role {
        Role::Answer => vec![ALPN.to_vec()],
        Role::Ask => vec![],
    };
    let idle = match net {
        NetCfg::Shipped => None,
        #[cfg(any(test, feature = "test-support"))]
        NetCfg::Test(n) => n.idle_timeout,
    };
    let mut b = Endpoint::builder(presets::Minimal)
        .secret_key(secret)
        .alpns(alpns)
        .transport_config(transport_idle(cfg.role, idle));
    match net {
        NetCfg::Shipped => {
            let (map, _url) = shipped_relay();
            b = b
                .relay_mode(RelayMode::Custom(map))
                .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
                .net_report_config(net_report_config());
            let _ = prepared;
            if let Some(r) = resolver {
                b = b.dns_resolver(DnsResolver::custom(r));
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        NetCfg::Test(n) => {
            // Test networks use the shipped net-report and port-mapper
            // settings wherever loopback allows (both are inert without a
            // relay but must not break binding). What cannot be the same:
            // loopback has no relay to resolve (no FixedHost), the :0 bind
            // (tests learn the bound address via the bound_tx hook), the
            // optional idle-timeout override, and the Disabled-vs-Custom
            // relay mode below.
            b = b
                .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
                .net_report_config(net_report_config());
            if n.clear_ip_transports || n.only_ip.is_some() {
                b = b.clear_ip_transports();
            }
            match &n.relay {
                Some((map, _url, ca)) => {
                    b = b.relay_mode(RelayMode::Custom(map.clone()));
                    if let Some(ip) = n.only_ip {
                        let bind = std::net::SocketAddr::new(ip, 0).to_string();
                        b = b.bind_addr(bind.as_str()).map_err(|_| ())?;
                    }
                    if let Some(ca) = ca {
                        b = b.ca_tls_config(ca.clone());
                    }
                    if let Some(r) = resolver {
                        b = b.dns_resolver(DnsResolver::custom(r));
                    }
                }
                None => {
                    b = b.relay_mode(RelayMode::Disabled);
                    let bind = match n.only_ip {
                        Some(ip) => std::net::SocketAddr::new(ip, 0).to_string(),
                        None => "127.0.0.1:0".to_owned(),
                    };
                    b = b.bind_addr(bind.as_str()).map_err(|_| ())?;
                    if let Some(r) = resolver {
                        b = b.dns_resolver(DnsResolver::custom(r));
                    }
                }
            }
        }
    }
    b.bind().await.map_err(|_| ())
}

/// The bound loopback address of `ep` (test hook): the loopback address of
/// the wanted family among the endpoint's disclosed addresses.
#[cfg(any(test, feature = "test-support"))]
fn bound_ip_addr(ep: &Endpoint, v6: bool) -> Option<std::net::SocketAddr> {
    let ips: Vec<std::net::SocketAddr> = ep
        .addr()
        .addrs
        .iter()
        .filter_map(|a| match a {
            TransportAddr::Ip(s) => Some(*s),
            _ => None,
        })
        .collect();
    ips.iter()
        .find(|s| s.is_ipv6() == v6 && s.ip().is_loopback())
        .copied()
        .or_else(|| ips.iter().find(|s| s.is_ipv6() == v6).copied())
        .or_else(|| ips.iter().find(|s| s.ip().is_loopback()).copied())
}

/// Drain stray incoming connections silently (spec section 2: the asker is
/// also a server; both roles keep an accept loop until the end).
fn spawn_drain(ep: Endpoint) {
    tokio::spawn(async move {
        while let Some(inc) = ep.accept().await {
            inc.ignore();
        }
    });
}

async fn wait_online(
    ep: &Endpoint,
    deadline: std::time::Instant,
    stop: &StopSignal,
) -> Result<(), DirectRunnerOutcome> {
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    tokio::select! {
        biased;
        _ = stop.waited() => Err(DirectRunnerOutcome::PeerStopped),
        _ = tokio::time::timeout(remaining, ep.online()) => {
            if relay_connected(ep) {
                Ok(())
            } else {
                Err(DirectRunnerOutcome::RelayDown)
            }
        }
    }
}

async fn run(
    mut cfg: RunCfg,
    stop: StopSignal,
    net: NetCfg,
    fault: Option<Fault>,
) -> DirectRunnerOutcome {
    if matches!(fault, Some(Fault::PanicInRun)) {
        panic!("run fault");
    }
    if let Some(Fault::PanicInTask) = fault {
        tokio::spawn(async {
            panic!("task fault");
        });
    }
    if let Some(Fault::Spin(ref flag)) = fault {
        let flag = flag.clone();
        tokio::spawn(async move {
            while flag.load(Ordering::SeqCst) {
                std::hint::spin_loop();
            }
        });
    }
    let limits = match &net {
        NetCfg::Shipped => Limits::default(),
        #[cfg(any(test, feature = "test-support"))]
        NetCfg::Test(n) => n.limits,
    };
    let started = std::time::Instant::now();
    let own = *SecretKey::from_bytes(&cfg.secret).public().as_bytes();
    let peer = match EndpointId::from_bytes(&cfg.peer_key) {
        Ok(p) if *p.as_bytes() != own => p,
        _ => return DirectRunnerOutcome::DialFailed,
    };
    // Prepare relay + fixed DNS answers before any endpoint exists.
    let (prepared, resolver) = match &net {
        NetCfg::Shipped => {
            let (_map, url) = shipped_relay();
            let host = norm_host(RELAY_HOST);
            match prelookup(&host, 443, &limits, &stop).await {
                Ok((fh, addrs)) => (Prepared::Shipped { url, addrs }, Some(fh)),
                Err(o) => return o,
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        NetCfg::Test(n) => match &n.relay {
            Some((_map, url, _ca)) => {
                let host = url.host_str().unwrap_or("127.0.0.1").to_owned();
                let port = url.port_or_known_default().unwrap_or(443);
                match prelookup(&host, port, &limits, &stop).await {
                    Ok((fh, addrs)) => (
                        Prepared::TestRelay {
                            url: url.clone(),
                            addrs,
                        },
                        Some(fh),
                    ),
                    Err(o) => return o,
                }
            }
            None => (Prepared::Loopback, None),
        },
    };
    let ep = {
        let fut = build_endpoint(&cfg, &net, &prepared, resolver);
        tokio::select! {
            biased;
            _ = stop.waited() => return DirectRunnerOutcome::PeerStopped,
            r = tokio::time::timeout(limits.bind, fut) => match r {
                Ok(Ok(ep)) => ep,
                _ => return DirectRunnerOutcome::Error,
            },
        }
    };
    // Test hook: tell the test the bound address (port 0 was bound by iroh).
    #[cfg(any(test, feature = "test-support"))]
    if let NetCfg::Test(n) = &net
        && let Some(cell) = &n.bound_tx
        && let Ok(mut slot) = cell.lock()
        && let Some(tx) = slot.take()
    {
        let v6 = n.only_ip.is_some_and(|ip| ip.is_ipv6());
        if let Some(a) = bound_ip_addr(&ep, v6) {
            let _ = tx.send(a);
        }
    }
    let outcome = serve(
        &mut cfg, &ep, &net, &prepared, peer, &limits, &stop, started,
    )
    .await;
    // Endpoint closed (bounded) before the outcome is reported.
    let _ = tokio::time::timeout(limits.ep_close, ep.close()).await;
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    cfg: &mut RunCfg,
    ep: &Endpoint,
    net: &NetCfg,
    prepared: &Prepared,
    peer: EndpointId,
    limits: &Limits,
    stop: &StopSignal,
    started: std::time::Instant,
) -> DirectRunnerOutcome {
    let online_deadline = started + limits.online_total;
    match cfg.role {
        Role::Answer => {
            if !prepared.is_loopback()
                && let Err(o) = wait_online(ep, online_deadline, stop).await
            {
                return o;
            }
            if let Some(ready) = cfg.ready.take() {
                ready.signal();
            }
            let accepted = accept_caller(ep, net, prepared, &peer, limits, stop).await;
            let (conn, accept_started) = match accepted {
                Ok(v) => v,
                Err(o) => return o,
            };
            spawn_drain(ep.clone());
            measure(
                Role::Answer,
                cfg,
                ep,
                prepared,
                conn,
                limits,
                stop,
                accept_started,
                None,
            )
            .await
        }
        Role::Ask => {
            spawn_drain(ep.clone());
            if !prepared.is_loopback()
                && let Err(o) = wait_online(ep, online_deadline, stop).await
            {
                return o;
            }
            let dial_started = std::time::Instant::now();
            let mut addr = EndpointAddr::new(peer);
            #[cfg(any(test, feature = "test-support"))]
            if prepared.is_loopback()
                && let NetCfg::Test(n) = net
            {
                match n.peer_ip {
                    Some(ip) => addr = addr.with_ip_addr(ip),
                    None => return DirectRunnerOutcome::Error,
                }
            }
            if let Some(url) = prepared.relay_url() {
                addr = addr.with_relay_url(url.clone());
            }
            let conn = {
                let fut = ep.connect(addr, ALPN);
                tokio::select! {
                    biased;
                    _ = stop.waited() => return DirectRunnerOutcome::PeerStopped,
                    r = tokio::time::timeout(limits.dial, fut) => match r {
                        Ok(Ok(c)) => c,
                        Ok(Err(e)) => {
                            let kind = dial_kind(&e);
                            if prepared.is_loopback() && kind == DialKind::TimedOut {
                                return DirectRunnerOutcome::DialFailed;
                            }
                            let now = if matches!(kind, DialKind::TimedOut | DialKind::Reset) {
                                match relay_up_now(ep, prepared, stop).await {
                                    Some(up) => up,
                                    None => return DirectRunnerOutcome::PeerStopped,
                                }
                            } else {
                                relay_connected(ep)
                            };
                            return classify_before_connect(kind, now);
                        }
                        Err(_) => {
                            if prepared.is_loopback() {
                                return DirectRunnerOutcome::DialFailed;
                            }
                            let now = match relay_up_now(ep, prepared, stop).await {
                                Some(up) => up,
                                None => return DirectRunnerOutcome::PeerStopped,
                            };
                            return classify_before_connect(DialKind::TimedOut, now);
                        }
                    },
                }
            };
            let connect_ms = dial_started.elapsed().as_millis() as u64;
            if conn.remote_id() != peer || conn.alpn() != ALPN {
                conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                return DirectRunnerOutcome::Error;
            }
            measure(
                Role::Ask,
                cfg,
                ep,
                prepared,
                conn,
                limits,
                stop,
                dial_started,
                Some(connect_ms),
            )
            .await
        }
    }
}

/// Answerer: wait for the one admitted caller. Everything else is ignored
/// silently, with no await between inspecting an `Incoming` and deciding.
async fn accept_caller(
    ep: &Endpoint,
    net: &NetCfg,
    prepared: &Prepared,
    peer: &EndpointId,
    limits: &Limits,
    stop: &StopSignal,
) -> Result<(Connection, std::time::Instant), DirectRunnerOutcome> {
    let deadline = std::time::Instant::now() + limits.wait_caller;
    let mut admitted = 0usize;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            if prepared.is_loopback() {
                return Err(DirectRunnerOutcome::DialFailed);
            }
            return Err(match relay_up_now(ep, prepared, stop).await {
                None => DirectRunnerOutcome::PeerStopped,
                Some(true) => DirectRunnerOutcome::DialFailed,
                Some(false) => DirectRunnerOutcome::RelayDown,
            });
        }
        let inc = tokio::select! {
            biased;
            _ = stop.waited() => return Err(DirectRunnerOutcome::PeerStopped),
            r = tokio::time::timeout(remaining, ep.accept()) => match r {
                Ok(Some(i)) => i,
                Ok(None) => return Err(DirectRunnerOutcome::Error),
                Err(_) => continue,
            },
        };
        let from = inc.remote_addr();
        let ok = match net {
            NetCfg::Shipped => admit(&from, peer, prepared.relay_url().expect("shipped relay")),
            #[cfg(any(test, feature = "test-support"))]
            NetCfg::Test(n) => admit_test(&from, peer, prepared.relay_url(), n.allow_ip_caller),
        };
        let wrong_alpn = inc
            .decrypt()
            .and_then(|d| d.alpns())
            .is_some_and(|mut l| !l.any(|a| a.as_deref().ok() == Some(ALPN)));
        if !ok || wrong_alpn {
            inc.ignore();
            continue;
        }
        admitted += 1;
        if admitted > MAX_ADMITTED {
            inc.ignore();
            continue;
        }
        let accepting = match inc.accept() {
            Ok(a) => a,
            Err(_) => continue,
        };
        let accept_started = std::time::Instant::now();
        let conn = tokio::select! {
            biased;
            _ = stop.waited() => return Err(DirectRunnerOutcome::PeerStopped),
            r = tokio::time::timeout(limits.handshake, accepting) => match r {
                Ok(Ok(c)) => c,
                _ => continue,
            },
        };
        if conn.remote_id() != *peer || conn.alpn() != ALPN {
            conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
            return Err(DirectRunnerOutcome::Error);
        }
        return Ok((conn, accept_started));
    }
}

fn frame(kind: u8, seq: u32, run: &[u8; 16], verdict: u8) -> [u8; FRAME_LEN] {
    let mut f = [0u8; FRAME_LEN];
    f[0] = kind;
    f[1..5].copy_from_slice(&seq.to_be_bytes());
    f[5..21].copy_from_slice(run);
    f[21] = verdict;
    f
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Relay,
    Direct,
}

struct Tracker {
    ever_ip: bool,
    dropped_back: bool,
    first_ip_at: Option<std::time::Instant>,
    first_ip_path: Option<DirectPath>,
    lan: bool,
    bucket: Option<Bucket>,
    progress: Option<ProgressCell>,
}

impl Tracker {
    fn new() -> Self {
        Self {
            ever_ip: false,
            dropped_back: false,
            first_ip_at: None,
            first_ip_path: None,
            lan: false,
            bucket: None,
            progress: None,
        }
    }
    fn track(&mut self, s: Option<Sample>, now: std::time::Instant, wifi: bool) {
        match s {
            Some(Sample::Ip { lan, .. }) => {
                if wifi && lan {
                    self.lan = true;
                }
                if !self.ever_ip {
                    self.first_ip_at = Some(now);
                    self.first_ip_path = s.unwrap().path_word();
                }
                self.ever_ip = true;
                self.bucket = Some(Bucket::Direct);
                if let Some(cell) = &self.progress {
                    set_stage(cell, DirectStage::DirectNow);
                }
            }
            Some(Sample::Relay) => {
                if self.ever_ip {
                    self.dropped_back = true;
                }
                self.bucket = Some(Bucket::Relay);
                if let Some(cell) = &self.progress {
                    set_stage(cell, DirectStage::Trying);
                }
            }
            None => {}
        }
    }
}

enum ReaderEvent {
    Frame([u8; FRAME_LEN]),
    Closed,
}

#[allow(clippy::too_many_arguments)]
async fn measure(
    role: Role,
    cfg: &RunCfg,
    ep: &Endpoint,
    prepared: &Prepared,
    conn: Connection,
    limits: &Limits,
    stop: &StopSignal,
    t_ref: std::time::Instant,
    connect_ms: Option<u64>,
) -> DirectRunnerOutcome {
    let (mut send, mut recv) = match role {
        Role::Ask => {
            let fut = conn.open_bi();
            match tokio::select! {
                biased;
                _ = stop.waited() => {
                    conn.close(iroh::endpoint::VarInt::from_u32(CODE_STOPPED), b"");
                    return DirectRunnerOutcome::PeerStopped;
                }
                r = fut => r,
            } {
                Ok(pair) => pair,
                Err(_) => {
                    // Findings 6/E: honour the close reason; our own stop
                    // during the poll (None) is PeerStopped, not Measured.
                    if matches!(
                        close_kind_polled(&conn, stop).await,
                        Some(DialKind::Stopped) | None
                    ) {
                        return DirectRunnerOutcome::PeerStopped;
                    }
                    return DirectRunnerOutcome::Measured(measured_relay(
                        cfg,
                        t_ref,
                        connect_ms,
                        &Tracker::new(),
                        None,
                        None,
                        None,
                    ));
                }
            }
        }
        Role::Answer => match tokio::select! {
            biased;
            _ = stop.waited() => {
                conn.close(iroh::endpoint::VarInt::from_u32(CODE_STOPPED), b"");
                return DirectRunnerOutcome::PeerStopped;
            }
            r = conn.accept_bi() => r,
        } {
            Ok(pair) => pair,
            Err(_) => {
                if matches!(
                    close_kind_polled(&conn, stop).await,
                    Some(DialKind::Stopped) | None
                ) {
                    return DirectRunnerOutcome::PeerStopped;
                }
                return DirectRunnerOutcome::Measured(measured_relay(
                    cfg,
                    t_ref,
                    connect_ms,
                    &Tracker::new(),
                    None,
                    None,
                    None,
                ));
            }
        },
    };
    let (ev_tx, mut ev_rx) = tmpsc::channel::<ReaderEvent>(64);
    tokio::spawn(async move {
        loop {
            let mut buf = [0u8; FRAME_LEN];
            match recv.read_exact(&mut buf).await {
                Ok(()) => {
                    if ev_tx.send(ReaderEvent::Frame(buf)).await.is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let _ = ev_tx.send(ReaderEvent::Closed).await;
                    break;
                }
            }
        }
    });
    let t0 = std::time::Instant::now();
    let mut tr = Tracker::new();
    let connected_ms =
        connect_ms.unwrap_or_else(|| t0.saturating_duration_since(t_ref).as_millis() as u64);
    set_connected(&cfg.progress, t0, connected_ms);
    tr.progress = Some(cfg.progress.clone());
    tr.track(sample(&conn), t0, cfg.facts_wifi);
    measure_loop(
        role, cfg, &conn, ep, prepared, &mut send, &mut ev_rx, limits, stop, t_ref, t0, connect_ms,
        tr,
    )
    .await
}

fn measured_relay(
    _cfg: &RunCfg,
    t_ref: std::time::Instant,
    connect_ms: Option<u64>,
    tr: &Tracker,
    peer_verdict: Option<DirectVerdict>,
    rtt_relay: Option<u64>,
    rtt_direct: Option<u64>,
) -> DirectMeasured {
    DirectMeasured {
        verdict: DirectVerdict::Relay,
        connect_ms,
        direct_ms: tr
            .first_ip_at
            .map(|t| t.saturating_duration_since(t_ref).as_millis() as u64),
        path: tr.first_ip_path,
        same_lan: tr.lan,
        rtt_relay_ms: rtt_relay,
        rtt_direct_ms: rtt_direct,
        dropped_back: tr.dropped_back,
        peer_verdict,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ClosedAction {
    PeerStopped,
    RelayDown,
    MeasuredRelay,
}

/// Spec 4.3, connection lost while measuring (pure; test 12 covers it).
fn classify_closed(
    kind: DialKind,
    ever_ip: bool,
    is_loopback: bool,
    relay_connected_now: bool,
    echo_done: bool,
) -> ClosedAction {
    match kind {
        DialKind::Stopped => ClosedAction::PeerStopped,
        // RelayDown only when the last echo is missing (`!echo_done`,
        // same meaning as in `excusable`): if the echo completed, the
        // relay carried the protocol for the full measure window and a
        // later drop is iroh's failure, never an excuse.
        _ if !ever_ip && !is_loopback && !relay_connected_now && !echo_done => {
            ClosedAction::RelayDown
        }
        _ => ClosedAction::MeasuredRelay,
    }
}

/// May a measured run with no peer verdict be excused as a relay fault
/// after the corrected relay check (findings 5 and D)? Only when no IP
/// path was ever seen, the last echo never completed (asker) resp. LAST
/// was never received (answerer), and this is not a loopback test net.
/// A run where an IP path was seen or the echo completed proved the
/// relay carried the protocol for the full measure window; a later
/// drop is iroh's failure to go direct, never an excuse.
fn excusable(
    peer_verdict: Option<DirectVerdict>,
    ever_ip: bool,
    echo_done: bool,
    is_loopback: bool,
) -> bool {
    peer_verdict.is_none() && !ever_ip && !echo_done && !is_loopback
}

fn verdict_byte(v: DirectVerdict) -> u8 {
    match v {
        DirectVerdict::Direct => 1,
        DirectVerdict::Relay => 0,
    }
}

async fn grace_sample(
    conn: &Connection,
    limits: &Limits,
    stop: &StopSignal,
) -> Result<Option<Sample>, DirectRunnerOutcome> {
    let grace = Duration::from_millis(500).min(limits.measure.max(Duration::from_millis(500)));
    let until = std::time::Instant::now() + grace;
    loop {
        if let Some(s) = sample(conn) {
            return Ok(Some(s));
        }
        if std::time::Instant::now() >= until {
            return Ok(None);
        }
        tokio::select! {
            biased;
            _ = stop.waited() => return Err(DirectRunnerOutcome::PeerStopped),
            _ = tokio::time::sleep(limits.sample.min(Duration::from_millis(100))) => {}
        }
    }
}

/// Next wake-up of the measuring loop (finding 4): the sampling cadence,
/// or any pending deadline due sooner. Callers clear each deadline when
/// it fires or is consumed, so a passed deadline never spins the loop.
fn loop_wake(
    sample: Duration,
    echo_due: Option<std::time::Instant>,
    last_deadline: Option<std::time::Instant>,
    await_peer: Option<std::time::Instant>,
    close_deadline: Option<std::time::Instant>,
) -> std::time::Instant {
    let mut wake = std::time::Instant::now() + sample;
    for d in [echo_due, last_deadline, await_peer, close_deadline]
        .into_iter()
        .flatten()
    {
        wake = wake.min(d);
    }
    wake
}

/// One bounded stream write. A dead peer stops acking and `write_all`
/// blocks once congestion/window buffers fill (about 33 small frames
/// measured 2026-12-24); without a bound the measuring loop would never
/// reach its own deadlines. On timeout the caller classifies as lost.
async fn write_frame(send: &mut iroh::endpoint::SendStream, bytes: &[u8], limits: &Limits) -> bool {
    tokio::time::timeout(
        limits.last_echo_wait.max(Duration::from_millis(250)),
        send.write_all(bytes),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
async fn measure_loop(
    role: Role,
    cfg: &RunCfg,
    conn: &Connection,
    ep: &Endpoint,
    prepared: &Prepared,
    send: &mut iroh::endpoint::SendStream,
    ev_rx: &mut tmpsc::Receiver<ReaderEvent>,
    limits: &Limits,
    stop: &StopSignal,
    t_ref: std::time::Instant,
    t0: std::time::Instant,
    connect_ms: Option<u64>,
    mut tr: Tracker,
) -> DirectRunnerOutcome {
    let eff_connect_ms =
        connect_ms.unwrap_or_else(|| t0.saturating_duration_since(t_ref).as_millis() as u64);
    let mut seq_next: u32 = 0;
    let mut next_echo = t0;
    let mut sent: HashMap<u32, (std::time::Instant, Option<Bucket>)> = HashMap::new();
    let mut rtt_relay: Vec<u64> = Vec::new();
    let mut rtt_direct: Vec<u64> = Vec::new();
    let mut frames_rx = 0usize;
    let mut frames_tx = 0usize;
    let mut last_sent = false;
    let mut last_echoed = false;
    let mut last_deadline: Option<std::time::Instant> = None;
    let mut verdict: Option<DirectVerdict> = None;
    let mut verdict_sent = false;
    let mut fix_path: Option<DirectPath> = None;
    let mut peer_verdict: Option<DirectVerdict> = None;
    let mut await_peer: Option<std::time::Instant> = None;
    let mut got_last = false;
    let mut sent_reply = false;
    let mut close_deadline: Option<std::time::Instant> = None;
    let build = |peer: Option<DirectVerdict>,
                 verdict: Option<DirectVerdict>,
                 fix_path: Option<DirectPath>,
                 tr: &Tracker,
                 rtt_relay: &Vec<u64>,
                 rtt_direct: &Vec<u64>|
     -> DirectRunnerOutcome {
        DirectRunnerOutcome::Measured(DirectMeasured {
            verdict: verdict.unwrap_or(DirectVerdict::Relay),
            connect_ms: Some(eff_connect_ms),
            direct_ms: tr
                .first_ip_at
                .map(|t| t.saturating_duration_since(t_ref).as_millis() as u64),
            path: fix_path.or(tr.first_ip_path),
            same_lan: tr.lan,
            rtt_relay_ms: median_ms(rtt_relay.clone()),
            rtt_direct_ms: median_ms(rtt_direct.clone()),
            dropped_back: tr.dropped_back,
            peer_verdict: peer,
        })
    };
    'outer: loop {
        // Finding 4: deadlines are cleared when they fire or are consumed
        // (last_deadline below), so wake is never left in the past.
        // frames_tx<MAX: at the frame cap the send branch cannot fire;
        // leaving echo_wake at a past next_echo would busy-spin (the
        // finding-4 shape via a different deadline).
        let echo_wake =
            if role == Role::Ask && verdict.is_none() && !last_sent && frames_tx < MAX_FRAMES {
                Some(next_echo.min(t0 + limits.measure))
            } else {
                None
            };
        let wake = loop_wake(
            limits.sample,
            echo_wake,
            last_deadline,
            await_peer,
            close_deadline,
        );
        let ev = tokio::select! {
            biased;
            _ = stop.waited() => {
                conn.close(iroh::endpoint::VarInt::from_u32(CODE_STOPPED), b"");
                return DirectRunnerOutcome::PeerStopped;
            }
            e = ev_rx.recv() => e,
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(wake)) => None,
        };
        let now = std::time::Instant::now();
        match ev {
            None => {
                // Tick: sample, echo schedule, deadlines.
                let s = sample(conn);
                tr.track(s, now, cfg.facts_wifi);
                if role == Role::Answer
                    && !got_last
                    && let Ok(Ok(_second)) =
                        tokio::time::timeout(Duration::ZERO, conn.accept_bi()).await
                {
                    conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                    return DirectRunnerOutcome::Error;
                }
                if role == Role::Ask && verdict.is_none() && !last_sent {
                    let due_last = now.duration_since(t0) >= limits.measure;
                    if (due_last || now >= next_echo) && frames_tx < MAX_FRAMES {
                        let (kind, sq) = if due_last {
                            (KIND_LAST, seq_next)
                        } else {
                            (KIND_ECHO, seq_next)
                        };
                        let f = frame(kind, sq, &cfg.run_bytes, 0);
                        if !write_frame(send, &f, limits).await {
                            return closed_outcome(
                                conn,
                                ep,
                                prepared,
                                &tr,
                                peer_verdict,
                                verdict,
                                fix_path,
                                &rtt_relay,
                                &rtt_direct,
                                eff_connect_ms,
                                t_ref,
                                stop,
                                last_echoed || got_last,
                            )
                            .await;
                        }
                        frames_tx += 1;
                        sent.insert(sq, (now, tr.bucket));
                        seq_next += 1;
                        next_echo = now + limits.echo;
                        if due_last {
                            last_sent = true;
                            last_deadline = Some(now + limits.last_echo_wait);
                        }
                        continue 'outer;
                    }
                }
                if role == Role::Ask
                    && last_sent
                    && !last_echoed
                    && verdict.is_none()
                    && last_deadline.is_some_and(|d| now >= d)
                {
                    // Missing last echo after the wait: verdict Relay,
                    // frozen here (finding 1). Clear the deadline so the
                    // loop cannot spin on it (finding 4).
                    last_deadline = None;
                    let now_sample = sample(conn);
                    verdict = Some(fix_verdict(now_sample, false));
                    fix_path = now_sample.and_then(|s| s.path_word());
                    if frames_tx < MAX_FRAMES {
                        let f = frame(
                            KIND_VERDICT,
                            0,
                            &cfg.run_bytes,
                            verdict_byte(verdict.unwrap()),
                        );
                        if write_frame(send, &f, limits).await {
                            frames_tx += 1;
                            verdict_sent = true;
                        }
                    }
                    await_peer = Some(now + limits.verdicts);
                    continue 'outer;
                }
                if let Some(d) = await_peer
                    && now >= d
                {
                    // Finding B: the peer verdict never arrived and the
                    // connection never closed (relay lost, QUIC idle not
                    // yet fired). The same relay check as in
                    // closed_outcome decides RelayDown vs Measured.
                    if excusable(
                        peer_verdict,
                        tr.ever_ip,
                        last_echoed,
                        prepared.is_loopback(),
                    ) {
                        match relay_up_now(ep, prepared, stop).await {
                            None => {
                                conn.close(iroh::endpoint::VarInt::from_u32(CODE_STOPPED), b"");
                                return DirectRunnerOutcome::PeerStopped;
                            }
                            Some(false) => return DirectRunnerOutcome::RelayDown,
                            Some(true) => {}
                        }
                    }
                    conn.close(iroh::endpoint::VarInt::from_u32(CODE_DONE), b"");
                    return build(
                        peer_verdict,
                        verdict,
                        fix_path,
                        &tr,
                        &rtt_relay,
                        &rtt_direct,
                    );
                }
                if let Some(d) = close_deadline
                    && now >= d
                {
                    return build(
                        peer_verdict,
                        verdict,
                        fix_path,
                        &tr,
                        &rtt_relay,
                        &rtt_direct,
                    );
                }
            }
            Some(ReaderEvent::Closed) => {
                if close_deadline.is_some() {
                    return build(
                        peer_verdict,
                        verdict,
                        fix_path,
                        &tr,
                        &rtt_relay,
                        &rtt_direct,
                    );
                }
                return closed_outcome(
                    conn,
                    ep,
                    prepared,
                    &tr,
                    peer_verdict,
                    verdict,
                    fix_path,
                    &rtt_relay,
                    &rtt_direct,
                    eff_connect_ms,
                    t_ref,
                    stop,
                    last_echoed || got_last,
                )
                .await;
            }
            Some(ReaderEvent::Frame(f)) => {
                frames_rx += 1;
                let proto_err = frames_rx > MAX_FRAMES
                    || f[5..21] != cfg.run_bytes[..]
                    || f[22..].iter().any(|b| *b != 0)
                    || !(KIND_ECHO..=KIND_VERDICT).contains(&f[0]);
                if proto_err {
                    conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                    return DirectRunnerOutcome::Error;
                }
                let kind = f[0];
                let sq = u32::from_be_bytes([f[1], f[2], f[3], f[4]]);
                if kind != KIND_VERDICT && f[21] != 0 {
                    conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                    return DirectRunnerOutcome::Error;
                }
                // Fresh sample at receipt, for RTT bucketing (asker).
                let s_now = sample(conn);
                tr.track(s_now, now, cfg.facts_wifi);
                // Late-frame audit (finding 1): once `verdict` is fixed it
                // never changes and exactly one verdict frame is sent.
                // ECHO after the fix only records RTT (known seq) or is a
                // protocol error (unknown seq); VERDICT is accepted once
                // as the peer's verdict; duplicates and wrong-order kinds
                // are protocol errors in every arm below.
                match (role, kind) {
                    (Role::Ask, KIND_ECHO) => match sent.remove(&sq) {
                        Some((sent_at, bucket_then)) => {
                            if bucket_then.is_some() && bucket_then == tr.bucket {
                                let ms = sent_at.elapsed().as_millis() as u64;
                                match tr.bucket {
                                    Some(Bucket::Relay) => rtt_relay.push(ms),
                                    Some(Bucket::Direct) => rtt_direct.push(ms),
                                    None => {}
                                }
                            }
                        }
                        None => {
                            conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                            return DirectRunnerOutcome::Error;
                        }
                    },
                    (Role::Answer, KIND_ECHO) => {
                        if got_last {
                            conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                            return DirectRunnerOutcome::Error;
                        }
                        if !write_frame(send, &f, limits).await {
                            return closed_outcome(
                                conn,
                                ep,
                                prepared,
                                &tr,
                                peer_verdict,
                                verdict,
                                fix_path,
                                &rtt_relay,
                                &rtt_direct,
                                eff_connect_ms,
                                t_ref,
                                stop,
                                last_echoed || got_last,
                            )
                            .await;
                        }
                        frames_tx += 1;
                    }
                    (Role::Ask, KIND_LAST) => {
                        // Finding 1: a late LAST echo after the timeout fix
                        // must not thaw the verdict or send a second verdict
                        // frame. (A duplicate LAST after a timely echo is
                        // still a protocol error via the check below.)
                        if verdict.is_some() && !last_echoed {
                            last_echoed = true;
                            last_deadline = None;
                            sent.remove(&sq);
                            continue 'outer;
                        }
                        if !last_sent || last_echoed {
                            conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                            return DirectRunnerOutcome::Error;
                        }
                        last_echoed = true;
                        last_deadline = None;
                        if let Some((sent_at, bucket_then)) = sent.remove(&sq)
                            && bucket_then.is_some()
                            && bucket_then == tr.bucket
                        {
                            let ms = sent_at.elapsed().as_millis() as u64;
                            match tr.bucket {
                                Some(Bucket::Relay) => rtt_relay.push(ms),
                                Some(Bucket::Direct) => rtt_direct.push(ms),
                                None => {}
                            }
                        }
                        let sampled = match grace_sample(conn, limits, stop).await {
                            Ok(s) => s,
                            Err(o) => {
                                conn.close(iroh::endpoint::VarInt::from_u32(CODE_STOPPED), b"");
                                return o;
                            }
                        };
                        tr.track(sampled, std::time::Instant::now(), cfg.facts_wifi);
                        verdict = Some(fix_verdict(sampled, true));
                        fix_path = sampled.and_then(|s| s.path_word());
                        if frames_tx >= MAX_FRAMES || verdict_sent {
                            conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                            return DirectRunnerOutcome::Error;
                        }
                        let vf = frame(
                            KIND_VERDICT,
                            0,
                            &cfg.run_bytes,
                            verdict_byte(verdict.unwrap()),
                        );
                        if !write_frame(send, &vf, limits).await {
                            return closed_outcome(
                                conn,
                                ep,
                                prepared,
                                &tr,
                                peer_verdict,
                                verdict,
                                fix_path,
                                &rtt_relay,
                                &rtt_direct,
                                eff_connect_ms,
                                t_ref,
                                stop,
                                last_echoed || got_last,
                            )
                            .await;
                        }
                        frames_tx += 1;
                        verdict_sent = true;
                        await_peer = Some(std::time::Instant::now() + limits.verdicts);
                    }
                    (Role::Answer, KIND_LAST) => {
                        if got_last {
                            conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                            return DirectRunnerOutcome::Error;
                        }
                        if !write_frame(send, &f, limits).await {
                            return closed_outcome(
                                conn,
                                ep,
                                prepared,
                                &tr,
                                peer_verdict,
                                verdict,
                                fix_path,
                                &rtt_relay,
                                &rtt_direct,
                                eff_connect_ms,
                                t_ref,
                                stop,
                                last_echoed || got_last,
                            )
                            .await;
                        }
                        frames_tx += 1;
                        got_last = true;
                        let sampled = match grace_sample(conn, limits, stop).await {
                            Ok(s) => s,
                            Err(o) => {
                                conn.close(iroh::endpoint::VarInt::from_u32(CODE_STOPPED), b"");
                                return o;
                            }
                        };
                        tr.track(sampled, std::time::Instant::now(), cfg.facts_wifi);
                        verdict = Some(fix_verdict(sampled, true));
                        fix_path = sampled.and_then(|s| s.path_word());
                    }
                    (Role::Ask, KIND_VERDICT) => {
                        let parsed = match f[21] {
                            0 => DirectVerdict::Relay,
                            1 => DirectVerdict::Direct,
                            _ => {
                                conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                                return DirectRunnerOutcome::Error;
                            }
                        };
                        if verdict.is_none() || peer_verdict.is_some() {
                            conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                            return DirectRunnerOutcome::Error;
                        }
                        peer_verdict = Some(parsed);
                        conn.close(iroh::endpoint::VarInt::from_u32(CODE_DONE), b"");
                        return build(
                            peer_verdict,
                            verdict,
                            fix_path,
                            &tr,
                            &rtt_relay,
                            &rtt_direct,
                        );
                    }
                    (Role::Answer, KIND_VERDICT) => {
                        let parsed = match f[21] {
                            0 => DirectVerdict::Relay,
                            1 => DirectVerdict::Direct,
                            _ => {
                                conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                                return DirectRunnerOutcome::Error;
                            }
                        };
                        if !got_last || sent_reply {
                            conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                            return DirectRunnerOutcome::Error;
                        }
                        peer_verdict = Some(parsed);
                        let mine = verdict.unwrap_or(DirectVerdict::Relay);
                        let vf = frame(KIND_VERDICT, 0, &cfg.run_bytes, verdict_byte(mine));
                        if !write_frame(send, &vf, limits).await {
                            return closed_outcome(
                                conn,
                                ep,
                                prepared,
                                &tr,
                                peer_verdict,
                                verdict,
                                fix_path,
                                &rtt_relay,
                                &rtt_direct,
                                eff_connect_ms,
                                t_ref,
                                stop,
                                last_echoed || got_last,
                            )
                            .await;
                        }
                        frames_tx += 1;
                        sent_reply = true;
                        close_deadline = Some(std::time::Instant::now() + limits.close_wait);
                    }
                    _ => {
                        conn.close(iroh::endpoint::VarInt::from_u32(CODE_PROTOCOL), b"");
                        return DirectRunnerOutcome::Error;
                    }
                }
            }
        }
    }
}

/// Classify the connection close reason, polling briefly: the reader can
/// report Closed a moment before the reason is recorded, and a STOPPED
/// close must not be misread as Other. None means stopped meanwhile.
async fn close_kind_polled(conn: &Connection, stop: &StopSignal) -> Option<DialKind> {
    let mut reason = conn.close_reason();
    for _ in 0..20 {
        if let Some(r) = &reason {
            return Some(classify_close(Some(r)));
        }
        tokio::select! {
            biased;
            _ = stop.waited() => return None,
            _ = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
        reason = conn.close_reason();
    }
    Some(classify_close(reason.as_ref()))
}

#[allow(clippy::too_many_arguments)]
async fn closed_outcome(
    conn: &Connection,
    ep: &Endpoint,
    prepared: &Prepared,
    tr: &Tracker,
    peer_verdict: Option<DirectVerdict>,
    verdict: Option<DirectVerdict>,
    fix_path: Option<DirectPath>,
    rtt_relay: &[u64],
    rtt_direct: &[u64],
    eff_connect_ms: u64,
    t_ref: std::time::Instant,
    stop: &StopSignal,
    echo_done: bool,
) -> DirectRunnerOutcome {
    let kind = match close_kind_polled(conn, stop).await {
        Some(k) => k,
        None => return DirectRunnerOutcome::PeerStopped,
    };
    let relay_now = !prepared.is_loopback() && relay_connected(ep);
    match classify_closed(
        kind,
        tr.ever_ip,
        prepared.is_loopback(),
        relay_now,
        echo_done,
    ) {
        ClosedAction::PeerStopped => DirectRunnerOutcome::PeerStopped,
        ClosedAction::RelayDown => DirectRunnerOutcome::RelayDown,
        ClosedAction::MeasuredRelay => {
            // Finding 5: no peer verdict and never an IP path may be a
            // relay fault, not a counted failure. Ask the corrected
            // relay check before recording Measured.
            if excusable(peer_verdict, tr.ever_ip, echo_done, prepared.is_loopback()) {
                match relay_up_now(ep, prepared, stop).await {
                    None => return DirectRunnerOutcome::PeerStopped,
                    Some(false) => return DirectRunnerOutcome::RelayDown,
                    Some(true) => {}
                }
            }
            DirectRunnerOutcome::Measured(DirectMeasured {
                verdict: verdict.unwrap_or(DirectVerdict::Relay),
                connect_ms: Some(eff_connect_ms),
                direct_ms: tr
                    .first_ip_at
                    .map(|t| t.saturating_duration_since(t_ref).as_millis() as u64),
                path: fix_path.or(tr.first_ip_path),
                same_lan: tr.lan,
                rtt_relay_ms: median_ms(rtt_relay.to_owned()),
                rtt_direct_ms: median_ms(rtt_direct.to_owned()),
                dropped_back: tr.dropped_back,
                peer_verdict,
            })
        }
    }
}

// --- the trait --------------------------------------------------------------

impl DirectRunner for IrohRunner {
    fn progress(&self, run: &str) -> Option<DirectProgress> {
        let cell = self
            .inner
            .progress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let state = cell.lock().unwrap_or_else(|p| p.into_inner());
        let state = state.as_ref().filter(|state| state.run == run)?;
        Some(DirectProgress {
            stage: state.stage,
            for_ms: state.since.elapsed().as_millis() as u64,
            connect_ms: state.connect_ms,
        })
    }

    fn public_key(&self, secret: &[u8; 32]) -> [u8; 32] {
        *SecretKey::from_bytes(secret).public().as_bytes()
    }

    fn answer<'a>(
        &'a self,
        req: DirectRunRequest,
        ready: DirectReadySignal,
    ) -> Pin<Box<dyn Future<Output = DirectRunnerOutcome> + Send + 'a>> {
        let cfg = RunCfg {
            role: Role::Answer,
            run_bytes: run_bytes_of(&req.run),
            peer_key: req.peer_key,
            secret: *req.own_secret,
            facts_wifi: req.facts.kind == DirectNetKind::Wifi,
            ready: Some(ready),
            progress: self.inner.start_progress(&req.run),
        };
        start(self.inner.clone(), cfg)
    }

    fn dial<'a>(
        &'a self,
        req: DirectRunRequest,
    ) -> Pin<Box<dyn Future<Output = DirectRunnerOutcome> + Send + 'a>> {
        let cfg = RunCfg {
            role: Role::Ask,
            run_bytes: run_bytes_of(&req.run),
            peer_key: req.peer_key,
            secret: *req.own_secret,
            facts_wifi: req.facts.kind == DirectNetKind::Wifi,
            ready: None,
            progress: self.inner.start_progress(&req.run),
        };
        start(self.inner.clone(), cfg)
    }

    fn stop(&self) {
        let slot = self.inner.slot.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(active) = &*slot {
            let _ = active.stop_tx.send(Msg::Stop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_node::{DirectNetworkFacts, DirectOperator};

    /// A run still closing cannot write its step into the next run's screen.
    #[test]
    fn each_run_has_its_own_progress() {
        let runner = IrohRunner::new();
        let first = runner.inner.start_progress("first");
        let second = runner.inner.start_progress("second");
        set_connected(&first, std::time::Instant::now(), 5);
        set_stage(&first, DirectStage::DirectNow);
        assert!(runner.progress("first").is_none());
        let shown = runner.progress("second").unwrap();
        assert_eq!(shown.stage, DirectStage::Connecting);
        assert_eq!(shown.connect_ms, None);
        set_connected(&second, std::time::Instant::now(), 7);
        let shown = runner.progress("second").unwrap();
        assert_eq!(shown.stage, DirectStage::Trying);
        assert_eq!(shown.connect_ms, Some(7));
    }
    use std::net::UdpSocket as StdUdp;

    fn short_limits() -> Limits {
        Limits {
            dns: Duration::from_secs(1),
            bind: Duration::from_secs(1),
            online_total: Duration::from_secs(1),
            dial: Duration::from_secs(2),
            wait_caller: Duration::from_secs(3),
            handshake: Duration::from_secs(1),
            measure: Duration::from_millis(300),
            echo: Duration::from_millis(50),
            last_echo_wait: Duration::from_millis(500),
            verdicts: Duration::from_secs(1),
            close_wait: Duration::from_millis(300),
            ep_close: Duration::from_secs(1),
            sample: Duration::from_millis(10),
            slot_wait: Duration::from_millis(400),
            ..Limits::default()
        }
    }

    fn secret(n: u8) -> [u8; 32] {
        [n; 32]
    }

    fn facts_wifi() -> DirectNetworkFacts {
        DirectNetworkFacts {
            kind: DirectNetKind::Wifi,
            metered: false,
            roaming: false,
            vpn: false,
            captive: false,
            validated: true,
            internet_chat: true,
            mobile_data_allowed: true,
            operator: None,
            v4: true,
            v6: false,
            network: 0,
        }
    }

    fn facts_mobile() -> DirectNetworkFacts {
        DirectNetworkFacts {
            kind: DirectNetKind::Mobile,
            operator: Some(DirectOperator::Other),
            ..facts_wifi()
        }
    }

    const RUN: &str = "00112233445566778899aabbccddeeff";

    fn req(runner: &IrohRunner, own: [u8; 32], peer_secret: [u8; 32]) -> DirectRunRequest {
        DirectRunRequest {
            run: RUN.to_owned(),
            peer_key: runner.public_key(&peer_secret),
            own_secret: zeroize::Zeroizing::new(own),
            facts: facts_mobile(),
        }
    }

    fn loopback_runner(
        peer_ip: Option<std::net::SocketAddr>,
        allow_ip: bool,
        limits: Limits,
    ) -> IrohRunner {
        loopback_runner_ip(peer_ip, allow_ip, limits, None)
    }

    fn loopback_runner_ip(
        peer_ip: Option<std::net::SocketAddr>,
        allow_ip: bool,
        limits: Limits,
        only_ip: Option<std::net::IpAddr>,
    ) -> IrohRunner {
        IrohRunner::with_test_net(TestNet {
            relay: None,
            peer_ip,
            allow_ip_caller: allow_ip,
            clear_ip_transports: false,
            bound_tx: Some(Arc::new(std::sync::Mutex::new(None))),
            only_ip,
            idle_timeout: None,
            limits,
            fault: None,
        })
    }

    /// The address iroh bound for this run (port 0 in, real port out).
    /// No probe-and-release: the port stays bound by the endpoint, so
    /// parallel tests cannot take it in a gap.
    async fn recv_bound(rx: oneshot::Receiver<std::net::SocketAddr>) -> std::net::SocketAddr {
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .expect("bound address not reported in time")
            .expect("bound channel closed")
    }

    /// After a run ends its port must be bindable again; wait for that
    /// condition (the old socket's release is not instant under load).
    fn rebind_when_free(port: std::net::SocketAddr) -> StdUdp {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            match StdUdp::bind(port) {
                Ok(s) => return s,
                Err(e) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "port never freed after run: {e:?}"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    async fn wait_ready(rx: &mut oneshot::Receiver<()>) {
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .expect("ready not signalled in time")
            .expect("ready channel closed");
    }

    fn ready_signal() -> (DirectReadySignal, oneshot::Receiver<()>) {
        DirectReadySignal::new(Arc::new(Notify::new()))
    }

    async fn pair_direct(
        asker_limits: Limits,
        answer_limits: Limits,
    ) -> (DirectRunnerOutcome, DirectRunnerOutcome) {
        let ans = loopback_runner(None, true, answer_limits);
        let bound_rx = ans.bound_receiver();
        let (sig, mut rx) = ready_signal();
        let a_secret = secret(11);
        let b_secret = secret(22);
        let ans_fut = ans.answer(req(&ans, a_secret, b_secret), sig);
        wait_ready(&mut rx).await;
        let port = recv_bound(bound_rx).await;
        let ask = loopback_runner(Some(port), false, asker_limits);
        let ask_fut = ask.dial(req(&ask, b_secret, a_secret));
        tokio::join!(ans_fut, ask_fut)
    }

    /// Single-family pair: both endpoints carry sockets of one family
    /// only, so the selected path must be that family.
    async fn pair_direct_family(
        only_ip: std::net::IpAddr,
    ) -> (DirectRunnerOutcome, DirectRunnerOutcome) {
        let ans = loopback_runner_ip(None, true, short_limits(), Some(only_ip));
        let bound_rx = ans.bound_receiver();
        let (sig, mut rx) = ready_signal();
        let ans_fut = ans.answer(req(&ans, secret(11), secret(22)), sig);
        wait_ready(&mut rx).await;
        let port = recv_bound(bound_rx).await;
        assert_eq!(port.ip(), only_ip, "bound address family");
        let ask = loopback_runner_ip(Some(port), false, short_limits(), Some(only_ip));
        let ask_fut = ask.dial(req(&ask, secret(22), secret(11)));
        tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(ans_fut, ask_fut)
        })
        .await
        .expect("family pair timed out")
    }

    fn assert_direct(o: &DirectRunnerOutcome) {
        // Family is not the subject here: binding 127.0.0.1:0 replaces
        // only iroh's IPv4 default; its IPv6 default [::]:0 stays
        // (iroh endpoint.rs defaults, transports.rs is_ipv6_default),
        // so on loopback both families are real direct paths and the
        // race may pick either. Single-family tests pin the family.
        match o {
            DirectRunnerOutcome::Measured(m) => {
                assert_eq!(m.verdict, DirectVerdict::Direct);
                assert_eq!(m.peer_verdict, Some(DirectVerdict::Direct));
                assert!(
                    matches!(m.path, Some(DirectPath::V4 | DirectPath::V6)),
                    "direct path must be an IP path"
                );
                assert!(m.connect_ms.is_some());
                assert!(m.direct_ms.is_some());
            }
            other => panic!("expected Measured direct, got {}", word(other)),
        }
    }

    fn assert_direct_family(o: &DirectRunnerOutcome, family: DirectPath) {
        match o {
            DirectRunnerOutcome::Measured(m) => {
                assert_eq!(m.verdict, DirectVerdict::Direct);
                assert_eq!(m.peer_verdict, Some(DirectVerdict::Direct));
                assert_eq!(m.path, Some(family));
                assert!(m.connect_ms.is_some());
                assert!(m.direct_ms.is_some());
            }
            other => panic!("expected Measured direct, got {}", word(other)),
        }
    }

    fn word(o: &DirectRunnerOutcome) -> &'static str {
        match o {
            DirectRunnerOutcome::Measured(_) => "measured",
            DirectRunnerOutcome::DialFailed => "dialfailed",
            DirectRunnerOutcome::NobodyConnected => "nobody",
            DirectRunnerOutcome::PeerStopped => "peerstopped",
            DirectRunnerOutcome::RelayDown => "relaydown",
            DirectRunnerOutcome::Error => "error",
        }
    }

    /// UDP forwarder on loopback: counts bytes returned toward the caller,
    /// optionally drops everything after a deadline.
    struct Forwarder {
        addr: std::net::SocketAddr,
        returned: Arc<AtomicUsize>,
        forwarded: Arc<AtomicUsize>,
        drop_at: Arc<Mutex<Option<std::time::Instant>>>,
    }

    async fn start_forwarder(target: std::net::SocketAddr) -> Forwarder {
        let sock = Arc::new(
            tokio::net::UdpSocket::bind("127.0.0.1:0")
                .await
                .expect("fwd bind"),
        );
        let addr = sock.local_addr().expect("fwd addr");
        let returned = Arc::new(AtomicUsize::new(0));
        let forwarded = Arc::new(AtomicUsize::new(0));
        let drop_at: Arc<Mutex<Option<std::time::Instant>>> = Arc::new(Mutex::new(None));
        let ret2 = returned.clone();
        let fwd2 = forwarded.clone();
        let drop2 = drop_at.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 65535];
            let mut caller: Option<std::net::SocketAddr> = None;
            loop {
                let (n, src) = match sock.recv_from(&mut buf).await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let dropping = drop2
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .is_some_and(|d| std::time::Instant::now() >= d);
                if dropping {
                    continue;
                }
                if src == target {
                    if let Some(c) = caller {
                        ret2.fetch_add(n, Ordering::SeqCst);
                        let _ = sock.send_to(&buf[..n], c).await;
                    }
                } else {
                    caller = Some(src);
                    fwd2.fetch_add(n, Ordering::SeqCst);
                    let _ = sock.send_to(&buf[..n], target).await;
                }
            }
        });
        Forwarder {
            addr,
            returned,
            forwarded,
            drop_at,
        }
    }

    async fn raw_endpoint(sec: [u8; 32], alpns: Vec<Vec<u8>>, bind_loopback: bool) -> Endpoint {
        raw_endpoint_role(sec, alpns, bind_loopback, Role::Ask).await
    }

    async fn raw_endpoint_role(
        sec: [u8; 32],
        alpns: Vec<Vec<u8>>,
        bind_loopback: bool,
        role: Role,
    ) -> Endpoint {
        let mut b = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&sec))
            .alpns(alpns)
            .relay_mode(RelayMode::Disabled)
            .transport_config(transport_idle(role, None));
        if bind_loopback {
            b = b.bind_addr("127.0.0.1:0").expect("bind addr");
        }
        b.bind().await.expect("bind")
    }

    // Test 1: two runners finish direct on both sides.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t01_pair_direct() {
        let (a, b) = tokio::time::timeout(
            Duration::from_secs(10),
            pair_direct(short_limits(), short_limits()),
        )
        .await
        .expect("pair timed out");
        assert_direct(&a);
        assert_direct(&b);
    }

    // Test 1c/1d: single-family endpoints; path must be that family.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t01c_family_v4_only() {
        let (a, b) = tokio::time::timeout(
            Duration::from_secs(20),
            pair_direct_family(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        )
        .await
        .expect("v4 pair timed out");
        assert_direct_family(&a, DirectPath::V4);
        assert_direct_family(&b, DirectPath::V4);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t01d_family_v6_only() {
        let (a, b) = tokio::time::timeout(
            Duration::from_secs(20),
            pair_direct_family(std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)),
        )
        .await
        .expect("v6 pair timed out");
        assert_direct_family(&a, DirectPath::V6);
        assert_direct_family(&b, DirectPath::V6);
    }

    // Test 2: a direct IP caller gets no byte back (shipped filter).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t02_direct_caller_no_reply() {
        let mut lim = short_limits();
        lim.wait_caller = Duration::from_millis(900);
        let ans = loopback_runner(None, false, lim);
        let bound_rx = ans.bound_receiver();
        let a_secret = secret(31);
        let raw_secret = secret(32);
        let (sig, mut rx) = ready_signal();
        let ans_fut = ans.answer(req(&ans, a_secret, raw_secret), sig);
        wait_ready(&mut rx).await;
        let port = recv_bound(bound_rx).await;
        let fwd = start_forwarder(port).await;
        let raw = raw_endpoint(raw_secret, vec![ALPN.to_vec()], true).await;
        let peer_id = ans.public_key(&a_secret);
        let peer = EndpointId::from_bytes(&peer_id).expect("peer id");
        let addr = EndpointAddr::new(peer).with_ip_addr(fwd.addr);
        let caller = raw.connect(addr, ALPN);
        let _ = tokio::time::timeout(Duration::from_millis(400), caller).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        // The packets really reached the answerer (not a dead port).
        assert!(
            fwd.forwarded.load(Ordering::SeqCst) > 0,
            "no packets reached the answerer"
        );
        let outcome = tokio::time::timeout(Duration::from_secs(3), ans_fut)
            .await
            .expect("answerer stuck");
        assert_eq!(
            outcome,
            DirectRunnerOutcome::DialFailed,
            "{}",
            word(&outcome)
        );
        assert_eq!(
            fwd.returned.load(Ordering::SeqCst),
            0,
            "bytes returned to direct caller"
        );
    }

    // Test 3: admit() on hand-made values.
    #[test]
    fn t03_admit() {
        let peer = SecretKey::from_bytes(&secret(41)).public();
        let peer = EndpointId::from_bytes(peer.as_bytes()).expect("peer");
        let other_pub = SecretKey::from_bytes(&secret(42)).public();
        let other = EndpointId::from_bytes(other_pub.as_bytes()).expect("other");
        let url: RelayUrl = "https://aps1-1.relay.n0.iroh.link.".parse().expect("url");
        let other_url: RelayUrl = "https://example.invalid/".parse().expect("url");
        let good = IncomingAddr::Relay {
            url: url.clone(),
            endpoint_id: peer,
        };
        let wrong_key = IncomingAddr::Relay {
            url: url.clone(),
            endpoint_id: other,
        };
        let wrong_relay = IncomingAddr::Relay {
            url: other_url,
            endpoint_id: peer,
        };
        let ip = IncomingAddr::Ip("127.0.0.1:9".parse().expect("ip"));
        assert!(admit(&good, &peer, &url));
        assert!(!admit(&wrong_key, &peer, &url));
        assert!(!admit(&wrong_relay, &peer, &url));
        assert!(!admit(&ip, &peer, &url));
    }

    // Test 4: wrong ALPN gets no byte back; right caller still succeeds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t04_wrong_alpn_then_right() {
        let ans = loopback_runner(None, true, short_limits());
        let bound_rx = ans.bound_receiver();
        let a_secret = secret(51);
        let raw_secret = secret(52);
        let (sig, mut rx) = ready_signal();
        let ans_fut = ans.answer(req(&ans, a_secret, raw_secret), sig);
        wait_ready(&mut rx).await;
        let port = recv_bound(bound_rx).await;
        let fwd = start_forwarder(port).await;
        let raw = raw_endpoint(raw_secret, vec![b"wrong/alpn".to_vec()], true).await;
        let peer = EndpointId::from_bytes(&ans.public_key(&a_secret)).expect("peer");
        let addr = EndpointAddr::new(peer).with_ip_addr(fwd.addr);
        let _ = tokio::time::timeout(Duration::from_millis(400), raw.connect(addr, b"wrong/alpn"))
            .await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            fwd.forwarded.load(Ordering::SeqCst) > 0,
            "wrong-ALPN packets never reached the answerer"
        );
        assert_eq!(
            fwd.returned.load(Ordering::SeqCst),
            0,
            "bytes returned for wrong ALPN"
        );
        drop(raw);
        // The same answerer run must still accept the real asker.
        let ask = loopback_runner(Some(port), false, short_limits());
        let ask_fut = ask.dial(req(&ask, raw_secret, a_secret));
        let (a, b) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(ans_fut, ask_fut)
        })
        .await
        .expect("pair timed out");
        assert_direct(&a);
        assert_direct(&b);
    }

    async fn raw_client_conn(
        ans_port: std::net::SocketAddr,
        a_secret: [u8; 32],
        raw_secret: [u8; 32],
    ) -> (Endpoint, Connection) {
        let raw = raw_endpoint(raw_secret, vec![ALPN.to_vec()], true).await;
        let peer = EndpointId::from_bytes(SecretKey::from_bytes(&a_secret).public().as_bytes())
            .expect("peer");
        let addr = EndpointAddr::new(peer).with_ip_addr(ans_port);
        let conn = tokio::time::timeout(Duration::from_secs(3), raw.connect(addr, ALPN))
            .await
            .expect("connect timed out")
            .expect("connect");
        (raw, conn)
    }

    fn close_code(err: &iroh::endpoint::ConnectionError) -> Option<u64> {
        match err {
            iroh::endpoint::ConnectionError::ApplicationClosed(c) => {
                Some(c.error_code.into_inner())
            }
            _ => None,
        }
    }

    // Test 5: protocol abuse from a hand-written client.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t05_protocol_abuse() {
        let run_bytes = run_bytes_of(RUN);
        // 5a wrong run number, 5b 35th frame.
        for case in 0..2u8 {
            let mut lim = short_limits();
            lim.wait_caller = Duration::from_secs(5);
            let ans = loopback_runner(None, true, lim);
            let bound_rx = ans.bound_receiver();
            let a_secret = secret(61 + case);
            let raw_secret = secret(70 + case);
            let (sig, mut rx) = ready_signal();
            let ans_fut = ans.answer(req(&ans, a_secret, raw_secret), sig);
            wait_ready(&mut rx).await;
            let port = recv_bound(bound_rx).await;
            let (_raw, conn) = raw_client_conn(port, a_secret, raw_secret).await;
            let (mut send, _recv) = conn.open_bi().await.expect("open_bi");
            if case == 0 {
                let f = frame(KIND_ECHO, 0, &[9u8; 16], 0);
                send.write_all(&f).await.expect("write");
            } else {
                for seq in 0..35u32 {
                    let f = frame(KIND_ECHO, seq, &run_bytes, 0);
                    send.write_all(&f).await.expect("write");
                }
            }
            let closed = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
            let outcome = tokio::time::timeout(Duration::from_secs(5), ans_fut)
                .await
                .expect("answerer stuck");
            assert_eq!(outcome, DirectRunnerOutcome::Error, "case {case}");
            if let Ok(err) = closed {
                assert_eq!(
                    close_code(&err),
                    Some(u64::from(CODE_PROTOCOL)),
                    "case {case}"
                );
            }
        }
        // 5c second stream refused by limits; 5d datagram refused by limits.
        {
            let mut lim = short_limits();
            lim.wait_caller = Duration::from_millis(900);
            let ans = loopback_runner(None, true, lim);
            let bound_rx = ans.bound_receiver();
            let a_secret = secret(65);
            let raw_secret = secret(66);
            let (sig, mut rx) = ready_signal();
            let ans_fut = ans.answer(req(&ans, a_secret, raw_secret), sig);
            wait_ready(&mut rx).await;
            let port = recv_bound(bound_rx).await;
            let (_raw, conn) = raw_client_conn(port, a_secret, raw_secret).await;
            let (send1, recv1) = conn.open_bi().await.expect("open_bi 1");
            let second = tokio::time::timeout(Duration::from_millis(400), conn.open_bi()).await;
            assert!(
                !matches!(second, Ok(Ok(_))),
                "second stream must be refused by limits"
            );
            let dg = conn.send_datagram(bytes::Bytes::from_static(b"ping"));
            assert!(dg.is_err(), "datagram must be refused by limits");
            // Silence after admission is not DialFailed: drop the client
            // connection and the answerer records a lost measured run.
            drop(send1);
            drop(recv1);
            drop(conn);
            let outcome = tokio::time::timeout(Duration::from_secs(3), ans_fut)
                .await
                .expect("answerer stuck");
            match outcome {
                DirectRunnerOutcome::Measured(m) => {
                    assert_eq!(m.verdict, DirectVerdict::Relay);
                    assert_eq!(m.peer_verdict, None);
                }
                other => panic!("expected Measured relay, got {}", word(&other)),
            }
        }
        // 5e oversized garbage: writes block on the small window, then the
        // framed garbage is a protocol error on the answerer.
        {
            let ans = loopback_runner(None, true, short_limits());
            let bound_rx = ans.bound_receiver();
            let a_secret = secret(67);
            let raw_secret = secret(68);
            let (sig, mut rx) = ready_signal();
            let ans_fut = ans.answer(req(&ans, a_secret, raw_secret), sig);
            wait_ready(&mut rx).await;
            let port = recv_bound(bound_rx).await;
            let (_raw, conn) = raw_client_conn(port, a_secret, raw_secret).await;
            let (mut send, _recv) = conn.open_bi().await.expect("open_bi");
            send.write_all(&[0u8; 64]).await.expect("write garbage");
            let outcome = tokio::time::timeout(Duration::from_secs(5), ans_fut)
                .await
                .expect("answerer stuck");
            assert_eq!(outcome, DirectRunnerOutcome::Error);
        }
    }

    fn fault_runner(fault: Fault, limits: Limits) -> IrohRunner {
        IrohRunner::with_test_net(TestNet {
            limits,
            fault: Some(fault),
            ..TestNet::default()
        })
    }

    // Test 6: panic in run -> Error, while a second runtime keeps
    // ticking (a pair in flight completes direct during the panic).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t06_panic_in_run() {
        let mut lim = short_limits();
        lim.measure = Duration::from_secs(3);
        lim.echo = Duration::from_millis(100);
        let ans = Arc::new(loopback_runner(None, true, lim));
        let bound_rx = ans.bound_receiver();
        let (sig, mut rx) = ready_signal();
        let af = {
            let a2 = ans.clone();
            tokio::spawn(async move { a2.answer(req(&a2, secret(11), secret(22)), sig).await })
        };
        wait_ready(&mut rx).await;
        let port = recv_bound(bound_rx).await;
        let ask = Arc::new(loopback_runner(Some(port), false, lim));
        let bf = {
            let b2 = ask.clone();
            tokio::spawn(async move { b2.dial(req(&b2, secret(22), secret(11))).await })
        };
        let pair = (af, bf);
        // The pair is measuring now; panic a different runner meanwhile.
        let r = fault_runner(Fault::PanicInRun, short_limits());
        let out = tokio::time::timeout(
            Duration::from_secs(3),
            r.dial(req(&r, secret(81), secret(82))),
        )
        .await
        .expect("stuck");
        assert_eq!(out, DirectRunnerOutcome::Error);
        assert!(
            !pair.0.is_finished() && !pair.1.is_finished(),
            "pair finished before the panic ran"
        );
        let (ja, jb) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(pair.0, pair.1)
        })
        .await
        .expect("pair timed out");
        let (a, b) = (ja.expect("answerer join"), jb.expect("asker join"));
        assert_direct(&a);
        assert_direct(&b);
    }

    // Test 7: panic in a spawned task while nobody calls -> Error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t07_panic_in_task() {
        let mut lim = short_limits();
        lim.wait_caller = Duration::from_millis(700);
        let r = fault_runner(Fault::PanicInTask, lim);
        let (sig, _rx) = ready_signal();
        let out = tokio::time::timeout(
            Duration::from_secs(5),
            r.answer(req(&r, secret(83), secret(84)), sig),
        )
        .await
        .expect("stuck");
        assert_eq!(out, DirectRunnerOutcome::Error, "{}", word(&out));
    }

    // Test 8: a task that never yields -> Error at hard limit; next run
    // refused; works again after the fault is released.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t08_spin_task() {
        let flag = Arc::new(AtomicBool::new(true));
        let mut lim = short_limits();
        lim.hard_answer = Duration::from_millis(200);
        lim.slot_wait = Duration::from_millis(200);
        lim.shutdown = Duration::from_millis(750);
        // The reuse answerer starts first (long wait: the spin phases
        // run while it waits); r learns its bound address from the hook.
        let mut ans_lim = short_limits();
        ans_lim.wait_caller = Duration::from_secs(20);
        let ans = Arc::new(loopback_runner(None, true, ans_lim));
        let bound_rx = ans.bound_receiver();
        let (sig, mut rx) = ready_signal();
        let af = {
            let a2 = ans.clone();
            tokio::spawn(async move { a2.answer(req(&a2, secret(86), secret(85)), sig).await })
        };
        wait_ready(&mut rx).await;
        let ans_port = recv_bound(bound_rx).await;
        let r = IrohRunner::with_test_net(TestNet {
            allow_ip_caller: true,
            // For the reuse run below r dials (hard_ask is the generous
            // default); the spin phase answers (hard_answer 200 ms).
            // Finding F: the reuse run must not squeeze inside 200 ms.
            peer_ip: Some(ans_port),
            fault: Some(Fault::Spin(flag.clone())),
            limits: lim,
            ..TestNet::default()
        });
        let (sig, _rx) = ready_signal();
        let t0 = std::time::Instant::now();
        let out = tokio::time::timeout(
            Duration::from_secs(5),
            r.answer(req(&r, secret(85), secret(86)), sig),
        )
        .await
        .expect("stuck");
        assert_eq!(out, DirectRunnerOutcome::Error);
        assert!(
            t0.elapsed() < Duration::from_secs(4),
            "spin run took too long"
        );
        // Next run refused while the stuck thread lives.
        let (sig, _rx) = ready_signal();
        let out2 = tokio::time::timeout(
            Duration::from_secs(5),
            r.answer(req(&r, secret(85), secret(86)), sig),
        )
        .await
        .expect("stuck2");
        assert_eq!(out2, DirectRunnerOutcome::Error, "{}", word(&out2));
        flag.store(false, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while r.alive() > 0 && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(r.alive(), 0, "stuck thread did not end after release");
        // The same runner instance works again (the released spin fault
        // now exits at once), dialling the answerer started above.
        let bf = r.dial(req(&r, secret(85), secret(86)));
        let (ja, b) = tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(af, bf) })
            .await
            .expect("reuse pair timed out");
        let a = ja.expect("answerer join");
        assert_direct(&a);
        assert_direct(&b);
        assert_eq!(r.alive(), 0);
    }

    // Test 9: stop() and dropping the future end a run promptly; the peer
    // reports PeerStopped; the port can be bound again; alive is 0.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t09_stop_and_drop() {
        let mut lim = short_limits();
        lim.measure = Duration::from_secs(20);
        lim.wait_caller = Duration::from_secs(20);
        let ans = Arc::new(loopback_runner(None, true, lim));
        let bound_rx = ans.bound_receiver();
        let (sig, mut rx) = ready_signal();
        let mut ans_fut = {
            let r = ans.clone();
            tokio::spawn(async move { r.answer(req(&r, secret(87), secret(88)), sig).await })
        };
        wait_ready(&mut rx).await;
        let port = recv_bound(bound_rx).await;
        let fwd = start_forwarder(port).await;
        let ask = Arc::new(loopback_runner(Some(fwd.addr), false, lim));
        let mut ask_fut = {
            let r = ask.clone();
            tokio::spawn(async move { r.dial(req(&r, secret(88), secret(87))).await })
        };
        // Condition instead of a fixed sleep: packets (handshake, then
        // echoes) are flowing both ways through the forwarder.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if fwd.forwarded.load(Ordering::SeqCst) > 0
                && fwd.returned.load(Ordering::SeqCst) > 4096
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "measure never started"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let t0 = std::time::Instant::now();
        ask.stop();
        let a = tokio::time::timeout(Duration::from_secs(2), &mut ans_fut)
            .await
            .expect("answerer stuck after stop")
            .expect("answerer join");
        let b = tokio::time::timeout(Duration::from_secs(2), &mut ask_fut)
            .await
            .expect("asker stuck after stop")
            .expect("asker join");
        assert!(t0.elapsed() < Duration::from_secs(1), "stop took too long");
        assert_eq!(b, DirectRunnerOutcome::PeerStopped, "asker {}", word(&b));
        assert_eq!(a, DirectRunnerOutcome::PeerStopped, "answerer {}", word(&a));
        assert_eq!(ans.alive(), 0);
        assert_eq!(ask.alive(), 0);
        // Port can be bound again.
        let s = rebind_when_free(port);
        drop(s);
        // Dropping the future cancels too (abort drops the task future).
        let ans2 = Arc::new(loopback_runner(None, true, lim));
        let bound2 = ans2.bound_receiver();
        let fut = {
            let r = ans2.clone();
            tokio::spawn(async move {
                r.answer(req(&r, secret(89), secret(90)), ready_signal().0)
                    .await
            })
        };
        let port2 = recv_bound(bound2).await;
        fut.abort();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while ans2.alive() > 0 && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(ans2.alive(), 0, "dropped-future run left threads");
        let s = rebind_when_free(port2);
        drop(s);
    }

    // Test 9b (finding A): cancelling like the node does — abort the
    // task *and* call stop() — must not short-circuit the flush that
    // sends STOPPED. The other side records PeerStopped. Repeated 20
    // times: on the old code the second Stop ended the flush at once
    // and the close was usually lost (Measured relay instead).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn t09b_abort_and_stop() {
        let mut lim = short_limits();
        lim.measure = Duration::from_secs(20);
        lim.wait_caller = Duration::from_secs(20);
        lim.echo = Duration::from_millis(50);
        for attempt in 0..20 {
            let ans = Arc::new(loopback_runner(None, true, lim));
            let bound_rx = ans.bound_receiver();
            let (sig, mut rx) = ready_signal();
            let af = {
                let r = ans.clone();
                tokio::spawn(async move { r.answer(req(&r, secret(87), secret(88)), sig).await })
            };
            wait_ready(&mut rx).await;
            let port = recv_bound(bound_rx).await;
            let fwd = start_forwarder(port).await;
            let ask = Arc::new(loopback_runner(Some(fwd.addr), false, lim));
            let bf = {
                let r = ask.clone();
                tokio::spawn(async move { r.dial(req(&r, secret(88), secret(87))).await })
            };
            // Measuring: bytes flowing both ways through the forwarder.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                if fwd.forwarded.load(Ordering::SeqCst) > 0
                    && fwd.returned.load(Ordering::SeqCst) > 4096
                {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "attempt {attempt}: measure never started"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // Exactly what the node does on switch-off (direct_check.rs:
            // abort the task, then runner.stop()).
            bf.abort();
            ask.stop();
            let a = tokio::time::timeout(Duration::from_secs(5), af)
                .await
                .expect("answerer stuck")
                .expect("answerer join");
            assert_eq!(
                a,
                DirectRunnerOutcome::PeerStopped,
                "attempt {attempt}: answerer {}",
                word(&a)
            );
        }
    }

    // Test 10: stop() with no run does nothing, does not stop the next
    // run on the *same* runner, and neither does a stop during a run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t10_stop_without_run() {
        let r = loopback_runner(None, true, short_limits());
        r.stop();
        r.stop();
        // Next run on this same instance completes direct.
        let bound_rx = r.bound_receiver();
        let (sig, mut rx) = ready_signal();
        let af = r.answer(req(&r, secret(11), secret(22)), sig);
        wait_ready(&mut rx).await;
        let port = recv_bound(bound_rx).await;
        let ask = loopback_runner(Some(port), false, short_limits());
        let bf = ask.dial(req(&ask, secret(22), secret(11)));
        let (a, b) = tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(af, bf) })
            .await
            .expect("pair timed out");
        assert_direct(&a);
        assert_direct(&b);
        // A stop during a run on r does not affect the run after it.
        let mut lim = short_limits();
        lim.wait_caller = Duration::from_secs(10);
        let r2 = loopback_runner(None, true, lim);
        let (sig, mut rx) = ready_signal();
        let f1 = r2.answer(req(&r2, secret(11), secret(22)), sig);
        wait_ready(&mut rx).await;
        r2.stop();
        let out1 = tokio::time::timeout(Duration::from_secs(3), f1)
            .await
            .expect("stopped run stuck");
        assert_eq!(out1, DirectRunnerOutcome::PeerStopped, "{}", word(&out1));
        drop(rx);
        // Same runner again: fresh bound receiver for the new run's port.
        let bound_rx = r2.bound_receiver();
        let (sig, mut rx) = ready_signal();
        let af = r2.answer(req(&r2, secret(11), secret(22)), sig);
        wait_ready(&mut rx).await;
        let port2 = recv_bound(bound_rx).await;
        let ask2 = loopback_runner(Some(port2), false, short_limits());
        let bf = ask2.dial(req(&ask2, secret(22), secret(11)));
        let (a, b) = tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(af, bf) })
            .await
            .expect("second pair timed out");
        assert_direct(&a);
        assert_direct(&b);
    }

    // Test 11: two calls at once: the second gets Error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t11_two_calls_at_once() {
        let mut lim = short_limits();
        lim.wait_caller = Duration::from_secs(10);
        lim.slot_wait = Duration::from_millis(300);
        let r = loopback_runner(None, true, lim);
        let (sig, mut rx) = ready_signal();
        let r = Arc::new(r);
        let first = {
            let rr = r.clone();
            tokio::spawn(async move { rr.answer(req(&rr, secret(91), secret(92)), sig).await })
        };
        wait_ready(&mut rx).await;
        let (sig, _rx) = ready_signal();
        let second = tokio::time::timeout(
            Duration::from_secs(3),
            r.answer(req(&r, secret(91), secret(92)), sig),
        )
        .await
        .expect("second stuck");
        assert_eq!(second, DirectRunnerOutcome::Error);
        r.stop();
        let _ = tokio::time::timeout(Duration::from_secs(3), first).await;
    }

    // Test 20 (finding C): worst-case sums from the shipped constants
    // must fit the hard limits and the node's caps (80 s dial phase,
    // 250 s answering: direct_check.rs DIAL_HARD_MS / ANSWER_TOTAL_MS).
    // If a limit constant changes, this test breaks instead of the
    // trial silently recording Error/RelayDown at the boundary.
    //
    // NOT covered by the answerer sum below: a caller accepted near
    // the end of the 180 s wait who then vanishes. The answerer then
    // waits out QUIC's 30 s idle timeout (and the asker its 2 s echo
    // wait) on top of the full wait, which can pass `hard_answer`;
    // the result is Error on the answerer's row only. Accepted,
    // because the node's answering cap is 250 s and covering this
    // case would mean giving up the 4 s relay probe.
    #[test]
    fn t20_worst_case_sums() {
        let l = Limits::default();
        // Asker worst: online total (covers dns+bind) + dial + measure +
        // last-echo wait + verdict-fix grace (0.5 s, grace_sample) +
        // verdict exchange + relay probe (4 s) + endpoint close.
        let grace = Duration::from_millis(500);
        let probe = Duration::from_secs(4);
        let ask_run = l.online_total
            + l.dial
            + l.measure
            + l.last_echo_wait
            + grace
            + l.verdicts
            + probe
            + l.ep_close;
        // Answerer worst: online + caller wait + handshake + measure +
        // grace + close wait + probe (4 s) + close-reason poll (0.2 s)
        // + endpoint close. (The vanished-caller case in the header
        // comment is deliberately excluded from this sum.)
        let ans_run = l.online_total
            + l.wait_caller
            + l.handshake
            + l.measure
            + grace
            + l.close_wait
            + probe
            + Duration::from_millis(200)
            + l.ep_close;
        assert!(
            ask_run <= l.hard_ask,
            "asker worst {ask_run:?} over hard_ask {:?}",
            l.hard_ask
        );
        assert!(
            ans_run <= l.hard_answer,
            "answerer worst {ans_run:?} over hard_answer {:?}",
            l.hard_answer
        );
        // Plus runtime shutdown and one slot wait, still under node caps.
        assert!(ask_run + l.shutdown + l.slot_wait <= Duration::from_secs(80));
        assert!(ans_run + l.shutdown + l.slot_wait <= Duration::from_secs(250));
        // And the hard limits themselves sit under the caps with the
        // same allowances.
        assert!(l.hard_ask + l.shutdown + l.slot_wait <= Duration::from_secs(80));
        assert!(l.hard_answer + l.shutdown + l.slot_wait <= Duration::from_secs(250));
    }

    // Test 12: verdict / outcome tables on plain values.
    #[test]
    fn t12_verdict_tables() {
        let ip = Sample::Ip {
            v6: false,
            lan: false,
        };
        let ip6 = Sample::Ip {
            v6: true,
            lan: true,
        };
        assert_eq!(fix_verdict(Some(ip), true), DirectVerdict::Direct);
        assert_eq!(fix_verdict(Some(ip), false), DirectVerdict::Relay);
        assert_eq!(fix_verdict(Some(ip6), true), DirectVerdict::Direct);
        assert_eq!(fix_verdict(Some(Sample::Relay), true), DirectVerdict::Relay);
        assert_eq!(fix_verdict(None, true), DirectVerdict::Relay);
        assert_eq!(fix_verdict(None, false), DirectVerdict::Relay);
        // Before-connect table (4.1).
        assert_eq!(
            classify_before_connect(DialKind::Stopped, true),
            DirectRunnerOutcome::PeerStopped
        );
        assert_eq!(
            classify_before_connect(DialKind::Stopped, false),
            DirectRunnerOutcome::PeerStopped
        );
        assert_eq!(
            classify_before_connect(DialKind::TimedOut, true),
            DirectRunnerOutcome::DialFailed
        );
        assert_eq!(
            classify_before_connect(DialKind::TimedOut, false),
            DirectRunnerOutcome::RelayDown
        );
        assert_eq!(
            classify_before_connect(DialKind::Reset, true),
            DirectRunnerOutcome::DialFailed
        );
        assert_eq!(
            classify_before_connect(DialKind::Reset, false),
            DirectRunnerOutcome::RelayDown
        );
        assert_eq!(
            classify_before_connect(DialKind::Other, true),
            DirectRunnerOutcome::Error
        );
        assert_eq!(
            classify_before_connect(DialKind::Other, false),
            DirectRunnerOutcome::Error
        );
        // Connection-lost table (4.3), with the echo-done gate: RelayDown
        // only when the last echo is missing (`echo_done == false`).
        assert_eq!(
            classify_closed(DialKind::Stopped, false, false, false, false),
            ClosedAction::PeerStopped
        );
        assert_eq!(
            classify_closed(DialKind::Stopped, false, false, false, true),
            ClosedAction::PeerStopped
        );
        assert_eq!(
            classify_closed(DialKind::TimedOut, false, false, false, false),
            ClosedAction::RelayDown
        );
        assert_eq!(
            classify_closed(DialKind::TimedOut, false, false, false, true),
            ClosedAction::MeasuredRelay
        );
        assert_eq!(
            classify_closed(DialKind::TimedOut, false, true, false, false),
            ClosedAction::MeasuredRelay
        );
        assert_eq!(
            classify_closed(DialKind::TimedOut, true, false, false, false),
            ClosedAction::MeasuredRelay
        );
        assert_eq!(
            classify_closed(DialKind::Other, false, false, true, false),
            ClosedAction::MeasuredRelay
        );
        assert_eq!(
            classify_closed(DialKind::Reset, false, false, false, false),
            ClosedAction::RelayDown
        );
        assert_eq!(
            classify_closed(DialKind::Reset, false, false, false, true),
            ClosedAction::MeasuredRelay
        );
        // Panic adjustment (section 3).
        let measured_none = DirectRunnerOutcome::Measured(DirectMeasured {
            verdict: DirectVerdict::Relay,
            connect_ms: None,
            direct_ms: None,
            path: None,
            same_lan: false,
            rtt_relay_ms: None,
            rtt_direct_ms: None,
            dropped_back: false,
            peer_verdict: None,
        });
        assert_eq!(
            panic_adjust(DirectRunnerOutcome::DialFailed, true),
            DirectRunnerOutcome::Error
        );
        assert_eq!(
            panic_adjust(DirectRunnerOutcome::RelayDown, true),
            DirectRunnerOutcome::Error
        );
        let base = match measured_none {
            DirectRunnerOutcome::Measured(m) => m,
            _ => unreachable!(),
        };
        assert_eq!(
            panic_adjust(measured_none, true),
            DirectRunnerOutcome::Error
        );
        let measured_some = DirectRunnerOutcome::Measured(DirectMeasured {
            peer_verdict: Some(DirectVerdict::Direct),
            ..base
        });
        assert_eq!(panic_adjust(measured_some, true), measured_some);
        assert_eq!(
            panic_adjust(DirectRunnerOutcome::PeerStopped, true),
            DirectRunnerOutcome::PeerStopped
        );
        // Relay-up decision table (finding 2): up only if both hold.
        // Excuse predicate (findings 5/D): only no-peer-verdict, no IP
        // path ever, echo never completed, non-loopback may be excused.
        let rv = Some(DirectVerdict::Relay);
        assert!(excusable(None, false, false, false));
        assert!(!excusable(rv, false, false, false));
        assert!(!excusable(None, true, false, false));
        assert!(!excusable(None, false, true, false));
        assert!(!excusable(None, false, false, true));
        assert!(relay_decision(true, Some(true)));
        assert!(!relay_decision(true, Some(false)));
        assert!(!relay_decision(true, None));
        assert!(!relay_decision(false, Some(true)));
        assert!(!relay_decision(false, Some(false)));
        assert!(!relay_decision(false, None));
        // Wake computation (finding 4): with deadlines cleared (the fix),
        // wake is a full sample interval out, never in the past; a stale
        // passed deadline would pin it in the past (the old busy loop).
        let now = std::time::Instant::now();
        let w = loop_wake(
            Duration::from_millis(100),
            None,
            None,
            Some(now + Duration::from_secs(3)),
            None,
        );
        assert!(w > now + Duration::from_millis(50), "wake must be future");
        assert!(w <= now + Duration::from_millis(200));
        let stale = loop_wake(
            Duration::from_millis(100),
            None,
            Some(now - Duration::from_secs(1)),
            None,
            None,
        );
        assert!(stale <= now, "stale deadline pins wake (old bug shape)");
        // Slot guard (finding 7): drop clears only its own token.
        let inner = Arc::new(Inner {
            slot: Mutex::new(Some(Active {
                stop_tx: mpsc::channel().0,
                token: 7,
            })),
            alive: Arc::new(AtomicUsize::new(0)),
            panicked: Arc::new(AtomicBool::new(false)),
            progress: Default::default(),
            net: NetCfg::Shipped,
        });
        drop(SlotGuard {
            inner: inner.clone(),
            token: 8,
        });
        assert!(inner.slot.lock().expect("slot").is_some());
        drop(SlotGuard {
            inner: inner.clone(),
            token: 7,
        });
        assert!(inner.slot.lock().expect("slot").is_none());
    }

    // Test 13: connection dies while measuring (forwarder drops, short idle).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t13_connection_dies() {
        let mut lim = short_limits();
        lim.measure = Duration::from_secs(20);
        lim.last_echo_wait = Duration::from_secs(3);
        let mut lim2 = lim;
        lim2.wait_caller = Duration::from_secs(20);
        let ans = IrohRunner::with_test_net(TestNet {
            idle_timeout: Some(Duration::from_millis(300)),
            allow_ip_caller: true,
            limits: lim2,
            ..TestNet::default()
        });
        let bound_rx = ans.bound_receiver();
        let (sig, mut rx) = ready_signal();
        let ans_fut = ans.answer(req(&ans, secret(93), secret(94)), sig);
        wait_ready(&mut rx).await;
        let port = recv_bound(bound_rx).await;
        let fwd = start_forwarder(port).await;
        let ask = IrohRunner::with_test_net(TestNet {
            peer_ip: Some(fwd.addr),
            idle_timeout: Some(Duration::from_millis(300)),
            limits: lim,
            ..TestNet::default()
        });
        let ask_fut = ask.dial(req(&ask, secret(94), secret(93)));
        // Condition: echoes are flowing (returned bytes well past a
        // handshake), then cut the forwarder.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if fwd.forwarded.load(Ordering::SeqCst) > 0
                && fwd.returned.load(Ordering::SeqCst) > 4096
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "measure never started"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        *fwd.drop_at.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::time::Instant::now());
        let (a, b) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(ans_fut, ask_fut)
        })
        .await
        .expect("pair stuck after drop");
        for (label, o) in [("answerer", &a), ("asker", &b)] {
            match o {
                DirectRunnerOutcome::Measured(m) => {
                    assert_eq!(m.verdict, DirectVerdict::Relay, "{label}");
                    assert_eq!(m.peer_verdict, None, "{label}");
                }
                other => panic!("{label}: expected Measured relay, got {}", word(other)),
            }
        }
    }

    // Test 14: shipped settings without binding.
    #[test]
    fn t14_shipped_settings() {
        let (map, url) = shipped_relay();
        let urls: Vec<RelayUrl> = map.urls();
        assert_eq!(urls.len(), 1);
        assert_eq!(
            urls[0].host_str(),
            Some(iroh::defaults::prod::AP_RELAY_HOSTNAME)
        );
        assert_eq!(
            url.host_str(),
            Some(iroh::defaults::prod::AP_RELAY_HOSTNAME)
        );
        let cfg = map.get(&url).expect("relay config");
        assert_eq!(cfg.quic.as_ref().map(|q| q.port), Some(7842));
        let net = net_report_config();
        assert!(!net.captive_portal_check);
        assert!(net.https_probes);
    }

    // Test 15: no lookup service on a loopback-bound endpoint.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t15_no_lookup_service() {
        let cfg = RunCfg {
            role: Role::Ask,
            run_bytes: run_bytes_of(RUN),
            peer_key: secret(95),
            secret: secret(96),
            facts_wifi: false,
            ready: None,
            progress: Arc::default(),
        };
        let net = NetCfg::Test(Arc::new(TestNet::default()));
        let ep = build_endpoint(&cfg, &net, &Prepared::Loopback, None)
            .await
            .expect("bind loopback");
        let lookup = ep.address_lookup().expect("lookup services");
        assert!(lookup.is_empty(), "lookup service must be empty");
        let other_pub = SecretKey::from_bytes(&secret(97)).public();
        let other = EndpointId::from_bytes(other_pub.as_bytes()).expect("other");
        let err = tokio::time::timeout(
            Duration::from_secs(2),
            ep.connect(EndpointAddr::new(other), ALPN),
        )
        .await;
        assert!(matches!(err, Ok(Err(_))), "bare-key dial must fail at once");
        let _ = tokio::time::timeout(Duration::from_secs(1), ep.close()).await;
    }

    // Test 16: FixedHost answers through DnsResolver.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t16_fixed_host() {
        let fh = FixedHost::new(
            "aps1-1.relay.n0.iroh.link.",
            vec!["203.0.113.7".parse().expect("v4")],
            vec![],
        );
        let r = DnsResolver::custom(fh);
        let a = r
            .lookup_ipv4("aps1-1.relay.n0.iroh.link.", Duration::from_secs(1))
            .await
            .expect("with dot");
        assert_eq!(
            a.collect::<Vec<_>>(),
            vec!["203.0.113.7".parse::<Ipv4Addr>().expect("v4")]
        );
        let b = r
            .lookup_ipv4("APS1-1.RELAY.N0.IROH.LINK", Duration::from_secs(1))
            .await
            .expect("no dot, upper");
        assert_eq!(b.count(), 1);
        assert!(
            r.lookup_ipv4("other.example.", Duration::from_secs(1))
                .await
                .is_err()
        );
        assert!(
            r.lookup_ipv6("aps1-1.relay.n0.iroh.link.", Duration::from_secs(1))
                .await
                .is_err()
        );
        assert!(
            r.lookup_txt("aps1-1.relay.n0.iroh.link.", Duration::from_secs(1))
                .await
                .is_err()
        );
    }

    // Test 17: the system lookup resolves localhost offline.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t17_system_lookup() {
        let addrs: Vec<_> = tokio::net::lookup_host(("localhost", 0u16))
            .await
            .expect("localhost")
            .collect();
        assert!(
            addrs
                .iter()
                .any(|a| a.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST)),
            "localhost must resolve to 127.0.0.1"
        );
    }

    // Test 18: public_key purity; outcomes carry no address or key text.
    #[test]
    fn t18_public_key_and_outcome_text() {
        let r = IrohRunner::new();
        let s = secret(99);
        let expect = *SecretKey::from_bytes(&s).public().as_bytes();
        assert_eq!(r.public_key(&s), expect);
        assert_eq!(r.public_key(&s), r.public_key(&s));
        let outcomes = [
            DirectRunnerOutcome::DialFailed,
            DirectRunnerOutcome::PeerStopped,
            DirectRunnerOutcome::RelayDown,
            DirectRunnerOutcome::Error,
            DirectRunnerOutcome::Measured(DirectMeasured {
                verdict: DirectVerdict::Direct,
                connect_ms: Some(12),
                direct_ms: Some(34),
                path: Some(DirectPath::V4),
                same_lan: false,
                rtt_relay_ms: None,
                rtt_direct_ms: Some(3),
                dropped_back: false,
                peer_verdict: Some(DirectVerdict::Direct),
            }),
        ];
        for o in outcomes {
            let text = format!("{o:?}");
            assert!(
                !text.contains("127.0.0.1"),
                "outcome text leaks address: {text}"
            );
            let hex_secret: String = s.iter().map(|b| format!("{b:02x}")).collect();
            assert!(
                !text.contains(&hex_secret),
                "outcome text leaks key material"
            );
            let hex_peer: String = expect.iter().map(|b| format!("{b:02x}")).collect();
            assert!(
                !text.contains(hex_peer.trim_start_matches('0')),
                "outcome leaks key"
            );
        }
    }

    // Test 1b (finding 1): a LAST echo delayed past the asker's timeout
    // must not thaw the Relay verdict or produce a second verdict frame.
    // A hand-written answerer echoes ECHO at once, delays the LAST echo
    // by 2.5 s, answers VERDICT direct, and counts verdict frames.
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn t01b_delayed_last_echo() {
        let run_bytes = run_bytes_of(RUN);
        let hand = raw_endpoint_role(secret(21), vec![ALPN.to_vec()], true, Role::Answer).await;
        let hand_addr = hand
            .addr()
            .addrs
            .iter()
            .find_map(|a| match a {
                TransportAddr::Ip(s) => Some(*s),
                _ => None,
            })
            .expect("hand ip addr");
        let verdict_frames = Arc::new(AtomicUsize::new(0));
        {
            let vf = verdict_frames.clone();
            tokio::spawn(async move {
                if let Some(inc) = hand.accept().await
                    && let Ok(acc) = inc.accept()
                    && let Ok(conn) = acc.await
                    && let Ok((mut send, mut recv)) = conn.accept_bi().await
                {
                    loop {
                        let mut buf = [0u8; FRAME_LEN];
                        if recv.read_exact(&mut buf).await.is_err() {
                            break;
                        }
                        match buf[0] {
                            KIND_ECHO => {
                                let _ = send.write_all(&buf).await;
                            }
                            KIND_LAST => {
                                tokio::time::sleep(Duration::from_millis(2500)).await;
                                let _ = send.write_all(&buf).await;
                            }
                            KIND_VERDICT => {
                                vf.fetch_add(1, Ordering::SeqCst);
                                let f = frame(KIND_VERDICT, 0, &run_bytes, 1);
                                let _ = send.write_all(&f).await;
                            }
                            _ => {}
                        }
                    }
                }
            });
        }
        let mut lim = short_limits();
        lim.measure = Duration::from_millis(300);
        lim.last_echo_wait = Duration::from_millis(600);
        lim.verdicts = Duration::from_secs(5);
        let ask = loopback_runner(Some(hand_addr), false, lim);
        let out = tokio::time::timeout(
            Duration::from_secs(15),
            ask.dial(req(&ask, secret(22), secret(21))),
        )
        .await
        .expect("asker stuck");
        match &out {
            DirectRunnerOutcome::Measured(m) => {
                assert_eq!(
                    m.verdict,
                    DirectVerdict::Relay,
                    "verdict thawed by late echo"
                );
                assert_eq!(m.peer_verdict, Some(DirectVerdict::Direct));
            }
            other => panic!("expected Measured relay, got {}", word(other)),
        }
        assert_eq!(
            verdict_frames.load(Ordering::SeqCst),
            1,
            "exactly one verdict frame may be sent"
        );
        // Other end: runner answerer, hand asker sends VERDICT relay after
        // LAST. The answerer honestly reports its own Direct verdict with
        // peer Relay, so the module records relay, never direct.
        let ans = loopback_runner(None, true, short_limits());
        let bound_rx = ans.bound_receiver();
        let (sig, mut rx) = ready_signal();
        let af = ans.answer(req(&ans, secret(23), secret(24)), sig);
        wait_ready(&mut rx).await;
        let port = recv_bound(bound_rx).await;
        let (_raw, conn) = raw_client_conn(port, secret(23), secret(24)).await;
        let (mut send, mut recv) = conn.open_bi().await.expect("open_bi");
        let mut buf = [0u8; FRAME_LEN];
        send.write_all(&frame(KIND_ECHO, 0, &run_bytes, 0))
            .await
            .expect("echo write");
        recv.read_exact(&mut buf).await.expect("echo read");
        send.write_all(&frame(KIND_LAST, 1, &run_bytes, 0))
            .await
            .expect("last write");
        recv.read_exact(&mut buf).await.expect("last echo read");
        send.write_all(&frame(KIND_VERDICT, 0, &run_bytes, 0))
            .await
            .expect("verdict write");
        recv.read_exact(&mut buf).await.expect("verdict read");
        assert_eq!(buf[0], KIND_VERDICT);
        let out = tokio::time::timeout(Duration::from_secs(5), af)
            .await
            .expect("answerer stuck");
        match &out {
            DirectRunnerOutcome::Measured(m) => {
                assert_eq!(m.peer_verdict, Some(DirectVerdict::Relay));
                assert!(
                    !(m.verdict == DirectVerdict::Direct
                        && m.peer_verdict == Some(DirectVerdict::Direct)),
                    "answerer recorded direct"
                );
            }
            other => panic!("expected Measured, got {}", word(other)),
        }
    }

    // Test 19 (finding 3): dial_kind on real iroh errors, plus a real
    // STOPPED close during the dial (findings 3 and 6).
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn t19_real_dial_errors() {
        // NoAddress: bare key, no addresses at all.
        let ep = raw_endpoint(secret(71), vec![ALPN.to_vec()], true).await;
        let other = SecretKey::from_bytes(&secret(72)).public();
        let other = EndpointId::from_bytes(other.as_bytes()).expect("other");
        let err = tokio::time::timeout(
            Duration::from_secs(3),
            ep.connect(EndpointAddr::new(other), ALPN),
        )
        .await
        .expect("bare dial hung");
        let err = err.expect_err("bare dial must fail");
        assert_eq!(dial_kind(&err), DialKind::Other, "NoAddress kind");
        // SelfConnect: dialling our own key. Any address works: iroh
        // rejects by node id before dialling. Use this endpoint's own
        // bound loopback address (no probe-and-release port).
        let own = ep.id();
        let own_addr = bound_ip_addr(&ep, false).expect("own bound addr");
        let err = ep
            .connect(EndpointAddr::new(own).with_ip_addr(own_addr), ALPN)
            .await;
        let err = err.expect_err("self dial must fail");
        assert_eq!(dial_kind(&err), DialKind::Other, "SelfConnect kind");
        drop(ep);
        // TimedOut (nested Connecting form): silent UDP sink, short idle.
        let sink = StdUdp::bind("127.0.0.1:0").expect("sink");
        let sink_addr = sink.local_addr().expect("sink addr");
        let peer = SecretKey::from_bytes(&secret(73)).public();
        let peer = EndpointId::from_bytes(peer.as_bytes()).expect("peer");
        let ep2 = {
            let mut b = Endpoint::builder(presets::Minimal)
                .secret_key(SecretKey::from_bytes(&secret(74)))
                .alpns(vec![ALPN.to_vec()])
                .relay_mode(RelayMode::Disabled)
                .transport_config(transport_idle(Role::Ask, Some(Duration::from_millis(300))));
            b = b.bind_addr("127.0.0.1:0").expect("bind addr");
            b.bind().await.expect("bind2")
        };
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            ep2.connect(EndpointAddr::new(peer).with_ip_addr(sink_addr), ALPN),
        )
        .await
        .expect("silent dial hung");
        let err = err.expect_err("silent dial must fail");
        assert_eq!(dial_kind(&err), DialKind::TimedOut, "silent-peer kind");
        drop(ep2);
        drop(sink);
        // STOPPED during dial: hand answerer closes with our STOPPED code
        // as soon as the handshake completes on its side.
        let hand = {
            let b = Endpoint::builder(presets::Minimal)
                .secret_key(SecretKey::from_bytes(&secret(75)))
                .alpns(vec![ALPN.to_vec()])
                .relay_mode(RelayMode::Disabled)
                .bind_addr("127.0.0.1:0")
                .expect("bind addr");
            b.bind().await.expect("hand bind")
        };
        let port = bound_ip_addr(&hand, false).expect("hand bound addr");
        tokio::spawn(async move {
            if let Some(inc) = hand.accept().await
                && let Ok(acc) = inc.accept()
                && let Ok(conn) = acc.await
            {
                conn.close(iroh::endpoint::VarInt::from_u32(CODE_STOPPED), b"");
                // Keep the endpoint alive briefly so the close frame
                // actually leaves (dropping it here would abort it).
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        let ask = loopback_runner(Some(port), false, short_limits());
        let out = tokio::time::timeout(
            Duration::from_secs(10),
            ask.dial(req(&ask, secret(76), secret(75))),
        )
        .await
        .expect("stopped dial stuck");
        assert_eq!(out, DirectRunnerOutcome::PeerStopped, "{}", word(&out));
    }
}
