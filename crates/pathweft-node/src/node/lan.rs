//! E-18 step 1: neighbours on one local network ([discovery spec](../../../../docs/discovery-spec.md),
//! "Neighbours on the local network").
//!
//! The host names its Wi-Fi or Ethernet network: this device's IPv4 address there and the prefix.
//! While discovery is on, the node then sends a small anonymous announcement
//! to an IPv4 multicast group on that network every 20 seconds: "a Pathweft node listens on this
//! port". It carries no name, key or ID. A node that hears one from its own subnet lists the sender
//! as a `lan` discovery link, so the Protected Links handshake and the discovery protocol's link
//! codes do the rest, as for Bluetooth links. The decisions are a pure state machine with explicit
//! time ([`Peers`]); the socket and the task are at the end of the file.

use super::{
    DiscoveryLinkEntry, DiscoveryLinkKind, DiscoveryRuntime, DiscoveryTarget, MAX_DISCOVERY_LINKS,
    State, Summary,
};
use crate::protected::{HandshakeError, LinkPool, OutboundHandle, PoolKey};
use anyhow::{Context, Result, bail, ensure};
use pathweft_core::discovery::{Input, LinkId, LinkKind, Random, SodiumRandom};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

pub(super) type Lifetime = watch::Receiver<()>;
type Incoming = tokio::sync::mpsc::Sender<(TcpStream, SocketAddr, Lifetime)>;

/// The only sender belongs to serve_lan. Dropping it cancels queued, handshaking
/// and established streams even if the next network uses the very same address.
pub(super) async fn ended(mut lifetime: Option<Lifetime>) {
    match &mut lifetime {
        Some(rx) => {
            let _ = rx.changed().await;
        }
        None => std::future::pending().await,
    }
}

/// The announcement port, the same on every device.
pub(crate) const DEFAULT_PORT: u16 = 47180;
/// An organisation-local multicast group (RFC 2365); TTL 1 keeps it on the subnet.
pub(crate) const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 80, 87);
const MAGIC: [u8; 5] = *b"PWLAN";
const VERSION: u8 = 1;
/// Magic, version, flags, port, nonce.
pub(crate) const ANNOUNCEMENT_BYTES: usize = 5 + 1 + 1 + 2 + 8;
/// Flag: the sender stops announcing on this network and drops its links there.
const LEAVING: u8 = 1;
/// One announcement every 20 to 22 seconds while the network is up.
pub(crate) const ANNOUNCE_EVERY: Duration = Duration::from_secs(20);
const ANNOUNCE_JITTER_MS: u64 = 2_000;
/// Never two announcements closer than this, also when new neighbours ask for an early one.
pub(crate) const MIN_GAP: Duration = Duration::from_secs(2);
/// Extra announcements so long after joining a network. Wi-Fi drops many multicast datagrams, and a
/// lost first one must not cost a returning phone a whole [`ANNOUNCE_EVERY`].
const EARLY: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
/// Neighbours of earlier networks that are greeted by unicast after joining.
const MAX_REMEMBERED: usize = MAX_LAN_LINKS;
/// A known neighbour that is not bound yet gets a unicast answer at most this often.
const ANSWER_GAP: Duration = Duration::from_secs(5);
/// A neighbour not heard for three announcements is gone.
pub(crate) const PEER_TTL: Duration = Duration::from_secs(65);
/// Give an unbound link with a failed dial or handshake this long before freeing its place.
pub(crate) const BIND_WITHIN: Duration = Duration::from_secs(30);
/// Such an address is not listed again for this long.
pub(crate) const COOLDOWN: Duration = Duration::from_secs(300);
const COOLDOWN_ADDRESSES: usize = 256;
/// Avoid dialing local services on well-known ports.
const MIN_PEER_PORT: u16 = 1024;
/// Extra greetings may reuse an open connection. A new dial to an unbound link must wait.
const UNBOUND_DIAL_GAP: Duration = Duration::from_secs(10);
/// At most this many neighbours on the local network at once (Bluetooth: 4). A link over Wi-Fi
/// costs one TCP connection each way and a greeting every 30 seconds, so a home with a few phones,
/// a laptop and a relay fits. With up to four Bluetooth links this stays under the node's 16.
pub(crate) const MAX_LAN_LINKS: usize = 8;
/// Reserve places for other devices even when one address advertises several listening ports.
const MAX_LAN_LINKS_PER_IP: usize = 2;
/// Newcomers held pending while older listings on their address are checked: at most one per
/// address (the newest wins), and this many in total.
const MAX_PENDING_NEWCOMERS: usize = 4;
/// Datagrams looked at: 20 a second, burst 40. More are read and dropped unparsed.
const RECEIVE_RATE: (f64, f64) = (20.0, 40.0);
/// New neighbours taken: one every 2 seconds, burst 4.
const NEW_PEER_RATE: (f64, f64) = (0.5, 4.0);
/// Our own last announcements, recognised by their random nonce and ignored.
const OWN_NONCES: usize = 16;
/// New protected connections from one address that is not loopback, while the node is announced
/// on a local network: 1 a second, burst 8.
const INBOUND_RATE: (f64, f64) = (1.0, 8.0);
/// Addresses remembered by the inbound limit.
const INBOUND_ADDRESSES: usize = 256;
/// After the socket failed, try again this much later unless the host names the network again.
const RETRY_AFTER: Duration = Duration::from_secs(10);
/// A quick check of an older listing on the same address when a new port appears there.
const CHECK_TIMEOUT: Duration = Duration::from_millis(1500);
/// TCP_USER_TIMEOUT on LAN protected connections (Linux and Android only): 15 seconds.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) const LAN_USER_TIMEOUT_MS: u32 = 15_000;
/// So many announcements in a row that could not be sent end the run: the network has gone.
const SEND_FAILURES: u32 = 3;

/// One announcement on the wire: 17 bytes, see the spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Announcement {
    pub(crate) port: u16,
    pub(crate) nonce: [u8; 8],
    pub(crate) leaving: bool,
}

impl Announcement {
    pub(crate) fn to_bytes(self) -> [u8; ANNOUNCEMENT_BYTES] {
        let mut bytes = [0_u8; ANNOUNCEMENT_BYTES];
        bytes[..5].copy_from_slice(&MAGIC);
        bytes[5] = VERSION;
        bytes[6] = if self.leaving { LEAVING } else { 0 };
        bytes[7..9].copy_from_slice(&self.port.to_be_bytes());
        bytes[9..].copy_from_slice(&self.nonce);
        bytes
    }

    /// Exactly one version-1 announcement, or nothing. Other versions and unknown flags are
    /// ignored, so a later version can say more under a new version number.
    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != ANNOUNCEMENT_BYTES || bytes[..5] != MAGIC || bytes[5] != VERSION {
            return None;
        }
        let flags = bytes[6];
        let port = u16::from_be_bytes([bytes[7], bytes[8]]);
        if flags & !LEAVING != 0 || port < MIN_PEER_PORT {
            return None;
        }
        let mut nonce = [0_u8; 8];
        nonce.copy_from_slice(&bytes[9..]);
        Some(Self {
            port,
            nonce,
            leaving: flags & LEAVING != 0,
        })
    }
}

/// The host's local network: this device's IPv4 address on it and the prefix length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Interface {
    pub(crate) address: Ipv4Addr,
    pub(crate) prefix: u8,
}

impl Interface {
    /// `192.168.1.20/24`. Only private, link-local and loopback addresses, and prefixes 8 to 30:
    /// a local network, never a whole provider's range.
    pub(crate) fn parse(text: &str) -> Result<Self> {
        let (address, prefix) = text
            .split_once('/')
            .context("the interface is an IPv4 address with its prefix, such as 192.168.1.20/24")?;
        let address: Ipv4Addr = address.parse().context("invalid interface address")?;
        let prefix: u8 = prefix.parse().context("invalid interface prefix")?;
        ensure!(
            (8..=30).contains(&prefix),
            "interface prefix must be 8 to 30"
        );
        ensure!(
            local(address),
            "only a private, link-local or loopback address can be a local network"
        );
        let interface = Self { address, prefix };
        ensure!(
            interface.host(address),
            "the interface address must be a device address of its network"
        );
        Ok(interface)
    }

    fn mask(&self) -> u32 {
        u32::MAX << (32 - u32::from(self.prefix))
    }

    pub(crate) fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & self.mask() == u32::from(self.address) & self.mask()
    }

    /// In the subnet, and neither its network address nor its broadcast address.
    fn host(&self, ip: Ipv4Addr) -> bool {
        let host_bits = u32::from(ip) & !self.mask();
        self.contains(ip) && host_bits != 0 && host_bits != !self.mask()
    }
}

impl std::fmt::Display for Interface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.address, self.prefix)
    }
}

/// Addresses of a home or office network. Carrier-grade NAT (100.64/10) is left out: VPNs such
/// as Tailscale use it.
fn local(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local() || ip.is_loopback()
}

/// A token bucket with explicit time.
#[derive(Clone, Copy, Debug)]
struct Bucket {
    tokens: f64,
    at: Instant,
    rate: f64,
    burst: f64,
}

impl Bucket {
    fn new((rate, burst): (f64, f64), now: Instant) -> Self {
        Self {
            tokens: burst,
            at: now,
            rate,
            burst,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.rate).min(self.burst);
        self.at = self.at.max(now);
    }

    fn take(&mut self, now: Instant) -> bool {
        self.refill(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    fn full(&mut self, now: Instant) -> bool {
        self.refill(now);
        self.tokens >= self.burst
    }
}

/// What an incoming datagram means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    /// Nothing to do: why, for tests and the status.
    Ignored(&'static str),
    /// A neighbour we know is still there.
    Known,
    /// A neighbour we know keeps announcing without a binding: it may have missed our answer.
    Unanswered(SocketAddr),
    /// A new neighbour: list it as a link.
    New(SocketAddr),
    /// A new neighbour with older listings on its address: answer it once, but list it only
    /// after the liveness checks of those listings finish.
    Pending(SocketAddr),
    /// A neighbour whose link we listed said that it leaves: drop that link.
    Left(SocketAddr, LinkId),
}

struct Peer {
    heard: Instant,
    added: Instant,
    /// The discovery link listed for this neighbour. `None` while the address is listed by
    /// somebody else (the owner's settings, a `link_up`): that link is never dropped from here.
    link: Option<LinkId>,
    /// The neighbour answered on the link at least once.
    bound: bool,
    /// Our last unicast answer to it.
    answered: Instant,
}

/// A newcomer held while older listings on its address are checked.
struct Pending {
    address: SocketAddr,
    heard: Instant,
    added: Instant,
}

/// The most recent actual connection result for a LAN discovery link.
#[derive(Default)]
pub(super) struct Dial {
    failed: AtomicBool,
    last_attempt: Mutex<Option<Instant>>,
    /// A started connection ended by error; the next redial is watched for a refusal.
    ended_by_error: AtomicBool,
    /// The listing is to be dropped because its redial after an error was refused.
    pub(super) drop_now: AtomicBool,
}

impl Dial {
    pub(super) async fn open(
        self: &Arc<Self>,
        pool: &Arc<LinkPool>,
        key: PoolKey,
        bound: bool,
    ) -> Result<OutboundHandle, HandshakeError> {
        let dial = Arc::clone(self);
        let ended = Box::new(move || dial.note_error_end()) as Box<dyn FnOnce() + Send>;
        pool.ensure_lan(
            key,
            &|| self.try_start(Instant::now(), bound),
            |result| self.record_attempt(result),
            Some(ended),
        )
        .await
    }

    pub(crate) fn note_error_end(&self) {
        self.ended_by_error.store(true, Ordering::SeqCst);
    }

    fn record_attempt(&self, result: crate::protected::DialReport) {
        match result {
            crate::protected::DialReport::Completed => {
                self.failed.store(false, Ordering::Relaxed);
                self.ended_by_error.store(false, Ordering::SeqCst);
            }
            crate::protected::DialReport::Refused => {
                self.failed.store(true, Ordering::Relaxed);
                if self.ended_by_error.swap(false, Ordering::SeqCst) {
                    self.drop_now.store(true, Ordering::SeqCst);
                }
            }
            crate::protected::DialReport::Failed => {
                self.failed.store(true, Ordering::Relaxed);
                // A timeout keeps today's rules instead of dropping the listing at once.
                self.ended_by_error.store(false, Ordering::SeqCst);
            }
        }
    }

    fn try_start(&self, now: Instant, bound: bool) -> bool {
        let mut last = self.last_attempt.lock().unwrap();
        if !bound && last.is_some_and(|at| now.saturating_duration_since(at) < UNBOUND_DIAL_GAP) {
            return false;
        }
        *last = Some(now);
        true
    }
}

/// The neighbours heard on one network, and the bounds.
pub(crate) struct Peers {
    interface: Interface,
    own_port: u16,
    peers: HashMap<SocketAddr, Peer>,
    /// Addresses whose link never worked, until when they are not listed again.
    cooldown: HashMap<SocketAddr, Instant>,
    /// Cooldown addresses still announcing recently, never reported individually.
    unreachable: HashMap<SocketAddr, Instant>,
    own: VecDeque<[u8; 8]>,
    receive: Bucket,
    new_peers: Bucket,
    /// The last announcement: when by the running clock, and by the wall clock in milliseconds.
    last_sent: Option<(Instant, u64)>,
    /// Older listings on an address to check with a short fresh TCP connection.
    checks: Vec<(SocketAddr, LinkId)>,
    /// Newcomers waiting for those checks, at most one per address (the newest wins).
    pending: HashMap<Ipv4Addr, Pending>,
}

impl Peers {
    pub(crate) fn new(interface: Interface, own_port: u16, now: Instant) -> Self {
        Self {
            interface,
            own_port,
            peers: HashMap::new(),
            cooldown: HashMap::new(),
            unreachable: HashMap::new(),
            own: VecDeque::new(),
            receive: Bucket::new(RECEIVE_RATE, now),
            new_peers: Bucket::new(NEW_PEER_RATE, now),
            last_sent: None,
            checks: Vec::new(),
            pending: HashMap::new(),
        }
    }

    /// An announcement went out now, with this nonce.
    pub(crate) fn sent(&mut self, nonce: [u8; 8], now: Instant, wall_ms: u64) {
        self.remember_own(nonce);
        self.last_sent = Some((now, wall_ms));
    }

    /// Remember a unicast announcement without changing the multicast schedule.
    pub(crate) fn sent_unicast(&mut self, nonce: [u8; 8]) {
        self.remember_own(nonce);
    }

    fn remember_own(&mut self, nonce: [u8; 8]) {
        if self.own.len() >= OWN_NONCES {
            self.own.pop_front();
        }
        self.own.push_back(nonce);
    }

    /// The earliest time the next announcement may go out.
    pub(crate) fn may_send_at(&self) -> Option<Instant> {
        self.last_sent.map(|(at, _)| at + MIN_GAP)
    }

    /// The last announcement is older than [`ANNOUNCE_EVERY`] by the wall clock. A phone's timers
    /// stand still while its processor sleeps, but the clock goes on (E-53), so what it hears then
    /// is also the moment to announce itself again. A clock that went back is not overdue.
    pub(crate) fn overdue(&self, wall_ms: u64) -> bool {
        let every = ANNOUNCE_EVERY.as_millis() as u64;
        self.last_sent
            .is_some_and(|(_, at)| wall_ms >= at.saturating_add(every))
    }

    pub(crate) fn heard(&mut self, now: Instant, from: SocketAddr, bytes: &[u8]) -> Heard {
        if !self.receive.take(now) {
            return Heard::Ignored("rate");
        }
        let Some(announcement) = Announcement::parse(bytes) else {
            return Heard::Ignored("malformed");
        };
        if self.own.contains(&announcement.nonce) {
            return Heard::Ignored("own");
        }
        let IpAddr::V4(ip) = from.ip() else {
            return Heard::Ignored("outside");
        };
        if !self.interface.host(ip) || !local(ip) {
            return Heard::Ignored("outside");
        }
        if ip == self.interface.address && announcement.port == self.own_port {
            return Heard::Ignored("own");
        }
        let address = SocketAddr::V4(SocketAddrV4::new(ip, announcement.port));
        if announcement.leaving {
            self.unreachable.remove(&address);
            let pending_removed = self
                .pending
                .get(&ip)
                .is_some_and(|pending| pending.address == address)
                && self.pending.remove(&ip).is_some();
            return match self.peers.remove(&address) {
                Some(Peer {
                    link: Some(link), ..
                }) => Heard::Left(address, link),
                Some(peer) => {
                    // Somebody else's link: keep hearing it.
                    self.peers.insert(address, peer);
                    Heard::Ignored("not ours")
                }
                None if pending_removed => Heard::Ignored("pending"),
                None => Heard::Ignored("unknown"),
            };
        }
        if let Some(heard) = self.unreachable.get_mut(&address) {
            *heard = now;
        }
        if let Some(peer) = self.peers.get_mut(&address) {
            peer.heard = now;
            if !peer.bound && now.saturating_duration_since(peer.answered) >= ANSWER_GAP {
                peer.answered = now;
                return Heard::Unanswered(address);
            }
            return Heard::Known;
        }
        let was_pending = self
            .pending
            .get(&ip)
            .is_some_and(|pending| pending.address == address);
        if was_pending {
            if let Some(pending) = self.pending.get_mut(&ip) {
                pending.heard = now;
            }
            self.check_older_on_ip(address);
            return Heard::Known;
        }
        if self
            .cooldown
            .get(&address)
            .is_some_and(|until| now < *until)
        {
            return Heard::Ignored("cooldown");
        }
        let older_on_ip = self.peers.keys().any(|peer| peer.ip() == address.ip());
        if !older_on_ip {
            if self.peers.len() >= MAX_LAN_LINKS {
                return Heard::Ignored("full");
            }
            if !self.new_peers.take(now) {
                return Heard::Ignored("rate");
            }
            self.check_older_on_ip(address);
            self.pending.remove(&ip);
            self.cooldown.remove(&address);
            self.peers.insert(
                address,
                Peer {
                    heard: now,
                    added: now,
                    link: None,
                    bound: false,
                    answered: now,
                },
            );
            return Heard::New(address);
        }
        // Older listings on this address: hold the newcomer while they are checked, and let
        // the checks decide whether its place is free.
        if !self.pending.contains_key(&ip) && self.pending.len() >= MAX_PENDING_NEWCOMERS {
            return Heard::Ignored("pending full");
        }
        if !self.new_peers.take(now) {
            return Heard::Ignored("rate");
        }
        self.check_older_on_ip(address);
        self.cooldown.remove(&address);
        self.pending.insert(
            ip,
            Pending {
                address,
                heard: now,
                added: now,
            },
        );
        Heard::Pending(address)
    }

    /// List the older listed ports on this address for a quick liveness check.
    fn check_older_on_ip(&mut self, newcomer: SocketAddr) {
        for (address, peer) in &self.peers {
            if address.ip() != newcomer.ip() || *address == newcomer {
                continue;
            }
            let Some(link) = peer.link else {
                continue;
            };
            if !self
                .checks
                .iter()
                .any(|(seen, seen_link)| *seen == *address && *seen_link == link)
            {
                self.checks.push((*address, link));
            }
        }
        self.checks.sort();
    }

    /// Hand out the checks queued so far.
    pub(crate) fn take_checks(&mut self) -> Vec<(SocketAddr, LinkId)> {
        std::mem::take(&mut self.checks)
    }

    /// A quick check found this listing dead: remove only that same listing.
    pub(crate) fn check_dead(&mut self, address: SocketAddr, link: LinkId) -> bool {
        if self
            .peers
            .get(&address)
            .is_some_and(|peer| peer.link == Some(link))
        {
            self.peers.remove(&address);
            true
        } else {
            false
        }
    }

    /// Addresses that have a pending newcomer.
    pub(crate) fn pending_ips(&self) -> Vec<Ipv4Addr> {
        self.pending.keys().copied().collect()
    }

    /// List a pending newcomer on `ip` if a place is free now. Otherwise forget it: its next
    /// announcement can try again.
    pub(crate) fn list_pending(&mut self, ip: Ipv4Addr, now: Instant) -> Option<SocketAddr> {
        let pending = self.pending.get(&ip)?;
        let address = pending.address;
        let full = self.peers.len() >= MAX_LAN_LINKS
            || self.peers.keys().filter(|peer| peer.ip() == ip).count() >= MAX_LAN_LINKS_PER_IP;
        if full
            || self.peers.contains_key(&address)
            || self
                .cooldown
                .get(&address)
                .is_some_and(|until| now < *until)
        {
            self.pending.remove(&ip);
            return None;
        }
        let pending = self.pending.remove(&ip).unwrap();
        self.cooldown.remove(&address);
        self.peers.insert(
            address,
            Peer {
                heard: pending.heard,
                added: pending.added,
                link: None,
                bound: false,
                answered: pending.added,
            },
        );
        Some(address)
    }

    /// The neighbour's link was listed.
    pub(crate) fn listed(&mut self, address: SocketAddr, link: LinkId) {
        if let Some(peer) = self.peers.get_mut(&address) {
            peer.link = Some(link);
        } else if let IpAddr::V4(ip) = address.ip()
            && self
                .pending
                .get(&ip)
                .is_some_and(|pending| pending.address == address)
        {
            let pending = self.pending.remove(&ip).unwrap();
            self.cooldown.remove(&address);
            self.peers.insert(
                address,
                Peer {
                    heard: pending.heard,
                    added: pending.added,
                    link: Some(link),
                    bound: false,
                    answered: pending.added,
                },
            );
        }
    }

    /// The link could not be listed: forget the neighbour, so its next announcement tries again.
    pub(crate) fn failed(&mut self, address: SocketAddr) {
        self.peers.remove(&address);
        if let IpAddr::V4(ip) = address.ip()
            && self
                .pending
                .get(&ip)
                .is_some_and(|pending| pending.address == address)
        {
            self.pending.remove(&ip);
        }
    }

    /// The address was listed by somebody else already: keep hearing it, never drop that link.
    pub(crate) fn not_owned(&mut self, address: SocketAddr) {
        if let Some(peer) = self.peers.get_mut(&address) {
            peer.link = None;
        }
    }

    /// Notes which of our links have a neighbour that answers (`bound` from discovery), and
    /// returns the links that go: neighbours not heard for [`PEER_TTL`], and those that never
    /// bound within [`BIND_WITHIN`] whose last dial failed. Only those addresses enter [`COOLDOWN`].
    pub(crate) fn expire(
        &mut self,
        now: Instant,
        bound: &[LinkId],
        dial_failed: &[LinkId],
    ) -> Vec<(SocketAddr, LinkId)> {
        let mut gone = Vec::new();
        let mut cool = Vec::new();
        let mut dead_heard = Vec::new();
        self.peers.retain(|address, peer| {
            if peer.link.is_some_and(|link| bound.contains(&link)) {
                peer.bound = true;
                self.unreachable.remove(address);
            }
            // A current binding requires recent discovery traffic on the protected link.
            // A historical binding alone must never keep a silent peer alive.
            let quiet = now.saturating_duration_since(peer.heard) >= PEER_TTL
                && !peer
                    .link
                    .is_some_and(|id| bound.contains(&id) && !dial_failed.contains(&id));
            let dead = peer.link.is_some_and(|link| dial_failed.contains(&link))
                && !peer.bound
                && now.saturating_duration_since(peer.added) >= BIND_WITHIN;
            if dead {
                cool.push(*address);
                dead_heard.push((*address, peer.heard));
            }
            // Repeated announcements alone cannot reserve a slot indefinitely.
            // A successful dial with no reply gets another chance without cooldown.
            let unconfirmed = !peer.bound && now.saturating_duration_since(peer.added) >= PEER_TTL;
            if (quiet || dead || unconfirmed)
                && let Some(link) = peer.link
            {
                gone.push((*address, link));
            }
            !(quiet || dead || unconfirmed)
        });
        self.cooldown.retain(|_, until| now < *until);
        self.unreachable
            .retain(|_, heard| now.saturating_duration_since(*heard) < PEER_TTL);
        for address in cool {
            if self.cooldown.len() >= COOLDOWN_ADDRESSES
                && let Some(oldest) = self
                    .cooldown
                    .iter()
                    .min_by_key(|(_, until)| **until)
                    .map(|(address, _)| *address)
            {
                self.cooldown.remove(&oldest);
            }
            self.cooldown.insert(address, now + COOLDOWN);
        }
        for (address, heard) in dead_heard {
            if now.saturating_duration_since(heard) >= PEER_TTL {
                continue;
            }
            if self.unreachable.len() >= COOLDOWN_ADDRESSES
                && !self.unreachable.contains_key(&address)
                && let Some(oldest) = self
                    .unreachable
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(addr, _)| *addr)
            {
                self.unreachable.remove(&oldest);
            }
            self.unreachable.insert(address, heard);
        }
        gone.sort();
        gone
    }

    /// The addresses heard on this network, for a unicast greeting after the next join: the
    /// neighbours of now first, then earlier ones, at most [`MAX_REMEMBERED`].
    pub(crate) fn remember(&self, remembered: &mut Vec<Ipv4Addr>) {
        let mut now: Vec<_> = self
            .peers
            .keys()
            .filter_map(|address| match address.ip() {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            })
            .chain(self.pending.keys().copied())
            .collect();
        now.sort();
        let earlier = std::mem::take(remembered);
        for ip in now.into_iter().chain(earlier) {
            if !remembered.contains(&ip) && remembered.len() < MAX_REMEMBERED {
                remembered.push(ip);
            }
        }
    }

    /// Those of `remembered` that are on this network and have not been heard on it yet.
    pub(crate) fn missing(&self, remembered: &[Ipv4Addr]) -> Vec<Ipv4Addr> {
        remembered
            .iter()
            .copied()
            .filter(|ip| {
                *ip != self.interface.address
                    && self.interface.host(*ip)
                    && !self.pending.contains_key(ip)
                    && !self.peers.keys().any(|peer| peer.ip() == IpAddr::V4(*ip))
            })
            .collect()
    }

    /// The network goes: every link listed from here.
    pub(crate) fn take_all(&mut self) -> Vec<(SocketAddr, LinkId)> {
        self.unreachable.clear();
        self.pending.clear();
        let mut all: Vec<_> = self
            .peers
            .drain()
            .filter_map(|(address, peer)| Some((address, peer.link?)))
            .collect();
        all.sort();
        all
    }

    /// How many newcomers are held pending.
    #[cfg(test)]
    fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub(crate) fn unreachable_count(&self) -> usize {
        self.unreachable.len()
    }

    #[cfg(test)]
    fn owned_count(&self) -> usize {
        self.peers
            .values()
            .filter(|peer| peer.link.is_some())
            .count()
    }
}

/// New protected TCP connections per address while the node is announced on a local network.
/// Loopback is not limited: Bluetooth adapters, local apps and tests use it.
pub(crate) struct InboundRate {
    addresses: HashMap<IpAddr, Bucket>,
}

impl InboundRate {
    pub(crate) fn new() -> Self {
        Self {
            addresses: HashMap::new(),
        }
    }

    pub(crate) fn allow(&mut self, ip: Option<IpAddr>, now: Instant) -> bool {
        let Some(ip) = ip else {
            return true;
        };
        if ip.is_loopback() {
            return true;
        }
        if !self.addresses.contains_key(&ip) && self.addresses.len() >= INBOUND_ADDRESSES {
            // Forget addresses that are back to a full bucket; they lose nothing.
            self.addresses.retain(|_, bucket| !bucket.full(now));
            if self.addresses.len() >= INBOUND_ADDRESSES {
                return false;
            }
        }
        self.addresses
            .entry(ip)
            .or_insert_with(|| Bucket::new(INBOUND_RATE, now))
            .take(now)
    }
}

/// What the host set: the network and the announcement port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Setting {
    pub(crate) interface: Interface,
    pub(crate) port: u16,
}

#[derive(Default)]
struct Shown {
    on: bool,
    unreachable: usize,
    error: Option<String>,
}

/// The node's side: what the host set, the counters and what the status shows.
pub(crate) struct Lan {
    setting: watch::Sender<Option<Setting>>,
    shown: Mutex<Shown>,
    inbound: Mutex<InboundRate>,
    announced: AtomicU64,
    heard: AtomicU64,
    inbound_refused: AtomicU64,
    /// Tests only: end the network without the leaving announcement (a phone whose Wi-Fi is gone).
    #[cfg(test)]
    silent_leaving: AtomicBool,
    /// Tests only: make the next unicast receive fail once.
    #[cfg(test)]
    fail_unicast: AtomicBool,
    /// Tests only: lose every multicast datagram on the way in.
    #[cfg(test)]
    multicast_lost: AtomicBool,
}

impl Lan {
    pub(crate) fn new() -> Self {
        Self {
            setting: watch::Sender::new(None),
            shown: Mutex::default(),
            inbound: Mutex::new(InboundRate::new()),
            announced: AtomicU64::new(0),
            heard: AtomicU64::new(0),
            inbound_refused: AtomicU64::new(0),
            #[cfg(test)]
            silent_leaving: AtomicBool::new(false),
            #[cfg(test)]
            fail_unicast: AtomicBool::new(false),
            #[cfg(test)]
            multicast_lost: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(super) fn silence_leaving(&self) {
        self.silent_leaving.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn lose_multicast(&self, lost: bool) {
        self.multicast_lost.store(lost, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn fail_unicast_once(&self) {
        self.fail_unicast.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn take_fail_unicast(&self) -> bool {
        self.fail_unicast.swap(false, Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn fail_unicast_pending(&self) -> bool {
        self.fail_unicast.load(Ordering::Relaxed)
    }

    fn says_leaving(&self) -> bool {
        #[cfg(test)]
        {
            !self.silent_leaving.load(Ordering::Relaxed)
        }
        #[cfg(not(test))]
        {
            true
        }
    }

    /// For `status`: counts and the network, never a neighbour's address.
    pub(crate) fn status(&self, bound_links: usize) -> Value {
        let setting = *self.setting.borrow();
        let shown = self.shown.lock().unwrap();
        let mut status = json!({"on": shown.on, "links": bound_links,
            "max_links": MAX_LAN_LINKS,
            "announced": self.announced.load(Ordering::Relaxed),
            "heard": self.heard.load(Ordering::Relaxed),
            "unreachable": shown.unreachable,
            "inbound_refused": self.inbound_refused.load(Ordering::Relaxed)});
        if let Some(setting) = setting {
            status["interface"] = json!(setting.interface.to_string());
            status["port"] = json!(setting.port);
        }
        if let Some(error) = &shown.error {
            status["error"] = json!(error);
        }
        status
    }

    fn show(&self, change: impl FnOnce(&mut Shown)) {
        change(&mut self.shown.lock().unwrap());
    }

    /// Whether a new protected TCP connection from `ip` may be taken now. Only while the node is
    /// announced on a local network, where strangers learn its port.
    pub(crate) fn allows_inbound(&self, ip: Option<IpAddr>) -> bool {
        if !self.shown.lock().unwrap().on {
            return true;
        }
        let allowed = self.inbound.lock().unwrap().allow(ip, Instant::now());
        if !allowed {
            self.inbound_refused.fetch_add(1, Ordering::Relaxed);
        }
        allowed
    }
}

/// What listing a neighbour's address gave.
enum Listed {
    Link(LinkId),
    /// The address is listed already, by somebody else.
    Taken,
    /// The node has no room for another discovery link.
    Full,
}

struct CheckResult {
    address: SocketAddr,
    link: LinkId,
    alive: bool,
}

/// Background liveness checks of older listings on one address. One at a time per address, and
/// every result dies with the network generation it started in.
struct Checks {
    active: HashMap<SocketAddr, LinkId>,
    results: tokio::sync::mpsc::UnboundedSender<CheckResult>,
    lifetime: Lifetime,
}

impl Checks {
    fn new(lifetime: Lifetime) -> (Self, tokio::sync::mpsc::UnboundedReceiver<CheckResult>) {
        let (results, receiver) = tokio::sync::mpsc::unbounded_channel();
        (
            Self {
                active: HashMap::new(),
                results,
                lifetime,
            },
            receiver,
        )
    }

    fn schedule(&mut self, peers: &mut Peers) {
        for (address, link) in peers.take_checks() {
            if self.active.get(&address) == Some(&link) {
                continue;
            }
            self.active.insert(address, link);
            let lifetime = self.lifetime.clone();
            let results = self.results.clone();
            tokio::spawn(async move {
                let check = tokio::time::timeout(CHECK_TIMEOUT, TcpStream::connect(address));
                tokio::pin!(check);
                let alive = tokio::select! {
                    _ = ended(Some(lifetime.clone())) => return,
                    result = &mut check => matches!(result, Ok(Ok(_))),
                };
                if lifetime.has_changed().unwrap_or(true) {
                    return;
                }
                let _ = results.send(CheckResult {
                    address,
                    link,
                    alive,
                });
            });
        }
    }

    fn finish(&mut self, result: &CheckResult) {
        if self.active.get(&result.address) == Some(&result.link) {
            self.active.remove(&result.address);
        }
    }

    /// Whether a check of some listing on `ip` is still running.
    fn active_on(&self, ip: Ipv4Addr) -> bool {
        self.active
            .keys()
            .any(|address| address.ip() == IpAddr::V4(ip))
    }
}

impl State {
    /// The `lan` request: start, change or stop finding neighbours on a local network.
    pub(super) fn lan_request(
        &self,
        interface: Option<String>,
        port: Option<u16>,
    ) -> Result<Value> {
        let rt = self
            .discovery
            .as_ref()
            .context("discovery is not enabled on this node")?;
        let setting = match interface {
            None => None,
            Some(text) => {
                let interface = Interface::parse(&text)?;
                let port = port.unwrap_or(DEFAULT_PORT);
                ensure!(port != 0, "the announcement port must not be zero");
                ensure!(
                    self.listen.port() >= MIN_PEER_PORT,
                    "local discovery requires a TCP listening port of at least {MIN_PEER_PORT}"
                );
                let listen = self.listen.ip();
                let reachable = listen.is_unspecified()
                    || listen == IpAddr::V4(interface.address)
                    || (listen.is_loopback() && interface.address.is_loopback());
                ensure!(
                    reachable,
                    "this node does not listen on that network; listen on 0.0.0.0 or on its address"
                );
                Some(Setting { interface, port })
            }
        };
        // Android reports each network change once. Two different networks can
        // assign the same private address, even with a coalesced off/on update.
        rt.lan.setting.send_if_modified(|current| {
            let changed = *current != setting || (cfg!(target_os = "android") && setting.is_some());
            *current = setting;
            changed
        });
        let mut reply = json!({"on": setting.is_some()});
        if let Some(setting) = setting {
            reply["interface"] = json!(setting.interface.to_string());
            reply["port"] = json!(setting.port);
        }
        Ok(reply)
    }

    /// Whether a new protected TCP connection from `ip` may be taken now (see [`Lan`]).
    pub(super) fn lan_allows_inbound(&self, ip: Option<IpAddr>) -> bool {
        self.discovery
            .as_ref()
            .is_none_or(|rt| rt.lan.allows_inbound(ip))
    }

    /// List a neighbour heard on the network as a `lan` link, unless its address is listed already.
    /// Discovery knows the link at once; its first greeting goes out in the background, so a
    /// neighbour that does not answer cannot hold up the announcements.
    fn lan_link_up(self: &Arc<Self>, rt: &DiscoveryRuntime, address: SocketAddr) -> Listed {
        let link = {
            let mut links = rt.links.lock().unwrap();
            let listed = links.iter().any(|entry| {
                matches!(&entry.target, DiscoveryTarget::Tcp { address: existing, .. } if *existing == address)
            });
            if listed {
                return Listed::Taken;
            }
            if links.len() >= MAX_DISCOVERY_LINKS {
                return Listed::Full;
            }
            let id = LinkId(rt.next_link.fetch_add(1, Ordering::Relaxed));
            links.push(DiscoveryLinkEntry {
                id,
                kind: DiscoveryLinkKind::Lan,
                transport: None,
                target: DiscoveryTarget::Tcp {
                    address,
                    expected_peer: None,
                },
                lan_dial: Some(Arc::new(Dial::default())),
            });
            id
        };
        self.lan_step(Input::LinkUp {
            link,
            kind: LinkKind::Lan,
            handshake: None,
        });
        self.emit("lan_link", json!({"up": true, "address": address}));
        Listed::Link(link)
    }

    /// Drop a link listed from here, if it is still ours, and close the connection to it.
    fn lan_link_down(self: &Arc<Self>, rt: &DiscoveryRuntime, address: SocketAddr, link: LinkId) {
        let removed = {
            let mut links = rt.links.lock().unwrap();
            let at = links
                .iter()
                .position(|entry| entry.id == link && entry.lan_dial.is_some());
            at.map(|at| links.remove(at)).is_some()
        };
        if removed {
            self.lan_step(Input::LinkDown { link });
            self.links.close_tcp(address);
            self.emit("lan_link", json!({"up": false, "address": address}));
        }
    }

    /// Run one input now and send what it asks for in the background.
    fn lan_step(self: &Arc<Self>, input: Input) {
        let stepped = self.step(input);
        let state = self.clone();
        tokio::spawn(async move {
            let (mut queue, mut summary) = (VecDeque::new(), Summary::default());
            state
                .carry_out(stepped, false, &mut queue, &mut summary)
                .await;
            state.discover_queue(&mut queue, &mut summary).await;
        });
    }

    /// The task that announces this node and listens for others, for as long as the node runs.
    /// Only started with discovery on.
    pub(super) async fn run_lan(self: Arc<Self>, incoming: Incoming) {
        let Some(rt) = &self.discovery else {
            return std::future::pending().await;
        };
        let mut setting = rt.lan.setting.subscribe();
        let mut remembered = Vec::new();
        loop {
            let current = *setting.borrow_and_update();
            let mut retry = false;
            if let Some(current) = current {
                match Socket::open(current, self.listen.port(), rt.lan.says_leaving()) {
                    Ok(socket) => {
                        rt.lan.show(|shown| {
                            shown.on = true;
                            shown.unreachable = 0;
                            shown.error = None;
                        });
                        self.emit(
                            "lan_on",
                            json!({"interface": current.interface.to_string()}),
                        );
                        let result = self
                            .serve_lan(
                                rt,
                                &mut setting,
                                socket,
                                current,
                                &incoming,
                                &mut remembered,
                            )
                            .await;
                        rt.lan.show(|shown| {
                            shown.on = false;
                            shown.unreachable = 0;
                        });
                        self.emit("lan_off", json!({}));
                        match result {
                            // The host named another network, or none: take it now.
                            Ok(()) => continue,
                            Err(error) => {
                                retry = true;
                                let error = format!("{error:#}");
                                self.emit("lan_error", json!({"error": error}));
                                rt.lan.show(|shown| shown.error = Some(error));
                            }
                        }
                    }
                    Err(error) => {
                        retry = true;
                        let error = format!("{error:#}");
                        self.emit("lan_error", json!({"error": error}));
                        rt.lan.show(|shown| shown.error = Some(error));
                    }
                }
            } else {
                rt.lan.show(|shown| {
                    shown.unreachable = 0;
                    shown.error = None;
                });
            }
            if retry {
                tokio::select! {
                    changed = setting.changed() => if changed.is_err() {
                        return std::future::pending().await;
                    },
                    _ = tokio::time::sleep(RETRY_AFTER) => {},
                }
            } else if setting.changed().await.is_err() {
                return std::future::pending().await;
            }
        }
    }

    async fn serve_lan(
        self: &Arc<Self>,
        rt: &DiscoveryRuntime,
        setting: &mut watch::Receiver<Option<Setting>>,
        mut socket: Socket,
        current: Setting,
        incoming: &Incoming,
        remembered: &mut Vec<Ipv4Addr>,
    ) -> Result<()> {
        let (generation, lifetime) = watch::channel(());
        let (mut checks, mut check_results) = Checks::new(lifetime.clone());
        let mut peers = Peers::new(current.interface, socket.port, Instant::now());
        let joined = tokio::time::Instant::now();
        let mut next = joined;
        let mut ticks = tokio::time::interval(Duration::from_secs(1));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut multicast = [0_u8; 64];
        let mut unicast = [0_u8; 64];
        let mut failures = 0_u32;
        let result = loop {
            tokio::select! {
                _ = tokio::time::sleep_until(next) => {
                    let sent = self.lan_announce(rt, &socket, &mut peers).await;
                    let now = tokio::time::Instant::now();
                    let early = EARLY.iter().map(|after| joined + *after).find(|at| *at > now);
                    if joined + EARLY[EARLY.len() - 1] + MIN_GAP > now {
                        // Unicast is repeated by the radio and passes a closed multicast window.
                        for ip in peers.missing(remembered) {
                            self.lan_answer(rt, &socket, &mut peers, ip).await;
                        }
                    }
                    if sent {
                        failures = 0;
                    } else if early.is_none() {
                        failures += 1;
                        if failures >= SEND_FAILURES {
                            break Err(anyhow::anyhow!("announcements could not be sent"));
                        }
                    }
                    next = early.unwrap_or_else(|| now + ANNOUNCE_EVERY + jitter());
                }
                // Use the ordinary protected TCP handler and its global limits.
                accepted = async { socket.listener.as_ref().unwrap().accept().await }, if socket.listener.is_some() => {
                    match accepted {
                        Ok((stream, addr)) => {
                            set_lan_user_timeout(&stream);
                            let _ = incoming.try_send((stream, addr, lifetime.clone()));
                        }
                        Err(error) => break Err(error).context("local TCP accept failed"),
                    }
                }
                received = socket.udp.recv_from(&mut multicast) => {
                    let (length, from) = match received {
                        Ok(received) => received,
                        Err(error) => break Err(error).context("the local network socket failed"),
                    };
                    #[cfg(test)]
                    if rt.lan.multicast_lost.load(Ordering::Relaxed) {
                        continue;
                    }
                    self.lan_datagram(
                        rt,
                        &socket,
                        &mut peers,
                        &mut next,
                        &mut checks,
                        from,
                        &multicast[..length],
                    )
                    .await;
                }
                received = async {
                    match socket.unicast.as_ref() {
                        Some(unicast_socket) => {
                            #[cfg(test)]
                            if rt.lan.take_fail_unicast() {
                                return Err(std::io::Error::other("test unicast receive error"));
                            }
                            unicast_socket.recv_from(&mut unicast).await
                        }
                        None => std::future::pending().await,
                    }
                } => {
                    match received {
                        Ok((length, from)) => {
                            self.lan_datagram(
                                rt,
                                &socket,
                                &mut peers,
                                &mut next,
                                &mut checks,
                                from,
                                &unicast[..length],
                            )
                            .await;
                        }
                        Err(_) => {
                            // The unicast socket is optional: close only it and go on with multicast.
                            socket.unicast = None;
                        }
                    }
                }
                Some(done) = check_results.recv() => {
                    checks.finish(&done);
                    if !done.alive && peers.check_dead(done.address, done.link) {
                        self.lan_link_down(rt, done.address, done.link);
                    }
                    if let IpAddr::V4(ip) = done.address.ip() {
                        self.resolve_pending(
                            rt,
                            &mut peers,
                            &checks,
                            &mut next,
                            ip,
                            Instant::now(),
                        );
                    }
                }
                _ = ticks.tick() => {
                    let drop_now: Vec<(SocketAddr, LinkId)> = {
                        let links = rt.links.lock().unwrap();
                        links
                            .iter()
                            .filter_map(|entry| {
                                let dial = entry.lan_dial.as_ref()?;
                                if !dial.drop_now.swap(false, Ordering::SeqCst) {
                                    return None;
                                }
                                match &entry.target {
                                    DiscoveryTarget::Tcp { address, .. } => Some((*address, entry.id)),
                                    _ => None,
                                }
                            })
                            .collect()
                    };
                    for (address, link) in drop_now {
                        if peers.check_dead(address, link) {
                            self.lan_link_down(rt, address, link);
                        }
                    }
                    let now = Instant::now();
                    let bound = rt.engine.lock().unwrap().bound_links(rt.now());
                    let failed: Vec<_> = rt.links.lock().unwrap().iter()
                        .filter(|entry| entry.lan_dial.as_ref().is_some_and(|dial| dial.failed.load(Ordering::Relaxed)))
                        .map(|entry| entry.id)
                        .collect();
                    let unreachable_before = peers.unreachable_count(); // testing telemetry (D-118)
                    for (address, link) in peers.expire(now, &bound, &failed) {
                        self.lan_link_down(rt, address, link);
                    }
                    for ip in peers.pending_ips() {
                        self.resolve_pending(rt, &mut peers, &checks, &mut next, ip, now);
                    }
                    let unreachable_after = peers.unreachable_count();
                    if unreachable_after > unreachable_before {
                        self.check
                            .telemetry
                            .record_lan_unreachable(unreachable_after - unreachable_before);
                    }
                    rt.lan.show(|shown| shown.unreachable = unreachable_after);
                }
                _ = setting.changed() => break Ok(()),
            }
        };
        drop(generation);
        peers.remember(remembered);
        // The network changed or went: say so once, and drop every link found on it.
        if socket.leaving_enabled && socket.announce(true).await.is_some() {
            socket.said_leaving();
        }
        for (address, link) in peers.take_all() {
            self.lan_link_down(rt, address, link);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn lan_datagram(
        self: &Arc<Self>,
        rt: &DiscoveryRuntime,
        socket: &Socket,
        peers: &mut Peers,
        next: &mut tokio::time::Instant,
        checks: &mut Checks,
        from: SocketAddr,
        bytes: &[u8],
    ) {
        let now = Instant::now();
        let heard = peers.heard(now, from, bytes);
        if matches!(
            heard,
            Heard::Known
                | Heard::Unanswered(_)
                | Heard::New(_)
                | Heard::Pending(_)
                | Heard::Left(..)
        ) {
            rt.lan.heard.fetch_add(1, Ordering::Relaxed);
        }
        match heard {
            Heard::New(address) | Heard::Pending(address) | Heard::Unanswered(address) => {
                // One unicast answer for a new neighbour at once. A known one gets another only
                // while unbound and after ANSWER_GAP, so two nodes cannot ping-pong.
                if let IpAddr::V4(ip) = address.ip() {
                    self.lan_answer(rt, socket, peers, ip).await;
                }
                if matches!(heard, Heard::New(_)) {
                    self.list_newcomer(rt, peers, next, address, now);
                }
            }
            Heard::Left(address, link) => self.lan_link_down(rt, address, link),
            Heard::Known | Heard::Ignored(_) => {}
        }
        checks.schedule(peers);
        for ip in peers.pending_ips() {
            self.resolve_pending(rt, peers, checks, next, ip, now);
        }
        if heard != Heard::Ignored("rate") {
            rt.lan
                .show(|shown| shown.unreachable = peers.unreachable_count());
            if peers.overdue(crate::outbox::now_ms().unwrap_or(0)) {
                // Awake for a moment after a sleep: announce now (E-53).
                *next = tokio::time::Instant::now();
            }
        }
    }

    /// List a pending newcomer on `ip` once its checks finished, if a place is free now.
    fn resolve_pending(
        self: &Arc<Self>,
        rt: &DiscoveryRuntime,
        peers: &mut Peers,
        checks: &Checks,
        next: &mut tokio::time::Instant,
        ip: Ipv4Addr,
        now: Instant,
    ) {
        if checks.active_on(ip) {
            return;
        }
        if let Some(address) = peers.list_pending(ip, now) {
            self.list_newcomer(rt, peers, next, address, now);
        }
    }

    /// A newcomer's place is free: list it as a LAN link and tell it about us soon.
    fn list_newcomer(
        self: &Arc<Self>,
        rt: &DiscoveryRuntime,
        peers: &mut Peers,
        next: &mut tokio::time::Instant,
        address: SocketAddr,
        now: Instant,
    ) {
        match self.lan_link_up(rt, address) {
            Listed::Link(link) => {
                peers.listed(address, link);
                // Tell the newcomer about us soon, so its link to us comes up without waiting
                // for our next regular announcement.
                let soon = peers.may_send_at().map_or(now, |at| at.max(now));
                *next = (*next).min(tokio::time::Instant::from_std(soon));
            }
            Listed::Taken => peers.not_owned(address),
            Listed::Full => peers.failed(address),
        }
    }

    /// Our announcement by unicast to one neighbour.
    async fn lan_answer(
        &self,
        rt: &DiscoveryRuntime,
        socket: &Socket,
        peers: &mut Peers,
        ip: Ipv4Addr,
    ) {
        if let Some(nonce) = socket.announce_unicast(ip).await {
            peers.sent_unicast(nonce);
            rt.lan.announced.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One regular announcement. Whether it went out.
    async fn lan_announce(
        &self,
        rt: &DiscoveryRuntime,
        socket: &Socket,
        peers: &mut Peers,
    ) -> bool {
        let Some(nonce) = socket.announce(false).await else {
            return false;
        };
        let wall = crate::outbox::now_ms().unwrap_or(0);
        peers.sent(nonce, Instant::now(), wall);
        rt.lan.announced.fetch_add(1, Ordering::Relaxed);
        true
    }
}

fn jitter() -> Duration {
    let mut bytes = [0_u8; 2];
    SodiumRandom.fill(&mut bytes);
    Duration::from_millis(u64::from(u16::from_le_bytes(bytes)) % ANNOUNCE_JITTER_MS)
}

fn nonce() -> [u8; 8] {
    let mut nonce = [0_u8; 8];
    SodiumRandom.fill(&mut nonce);
    nonce
}

/// The multicast socket of one network.
struct Socket {
    listener: Option<TcpListener>,
    udp: tokio::net::UdpSocket,
    /// A second socket bound to the interface address and announcement port, for unicast.
    unicast: Option<tokio::net::UdpSocket>,
    to: SocketAddr,
    announce_port: u16,
    /// The node's own TCP port, which the announcements carry.
    port: u16,
    /// A second handle of the same socket, for one "leaving" announcement when the task ends
    /// without having said it (the node stops). `None` once it was said.
    leave: Option<std::net::UdpSocket>,
    /// False only in a test that models a network disappearing without a goodbye.
    leaving_enabled: bool,
}

impl Socket {
    /// A UDP socket bound to the group and port, member of the group on the interface only,
    /// sending there with TTL 1. Several nodes on one machine can share the port.
    fn open(setting: Setting, port: u16, leaving_enabled: bool) -> Result<Self> {
        let listener = if cfg!(target_os = "android") {
            Some(Self::private_listener(setting.interface.address)?)
        } else {
            None
        };
        let announce_port = setting.port;
        let port = match &listener {
            Some(tcp) => tcp.local_addr()?.port(),
            None => port,
        };
        let std = open_multicast(setting).context("open the local network socket")?;
        let leave = std.try_clone().context("open the local network socket")?;
        std.set_nonblocking(true)?;
        let udp = tokio::net::UdpSocket::from_std(std)?;
        // A second socket is optional: without it announcements stay multicast only.
        let unicast = open_unicast(setting).ok().and_then(|socket| {
            socket.set_nonblocking(true).ok()?;
            tokio::net::UdpSocket::from_std(socket).ok()
        });
        Ok(Self {
            udp,
            unicast,
            listener,
            to: SocketAddr::V4(SocketAddrV4::new(GROUP, announce_port)),
            announce_port,
            port,
            leave: Some(leave),
            leaving_enabled,
        })
    }

    // Keep the regular node endpoint for configured routes. Advertise only
    // this network-specific, OS-assigned port and close it with the UDP socket.
    fn private_listener(ip: Ipv4Addr) -> Result<TcpListener> {
        let socket = std::net::TcpListener::bind((ip, 0))?;
        socket.set_nonblocking(true)?;
        Ok(TcpListener::from_std(socket)?)
    }

    fn announcement(&self, leaving: bool) -> Announcement {
        Announcement {
            port: self.port,
            nonce: nonce(),
            leaving,
        }
    }

    /// Sends one announcement; returns its nonce if it went out.
    async fn announce(&self, leaving: bool) -> Option<[u8; 8]> {
        let announcement = self.announcement(leaving);
        let sent = self.udp.send_to(&announcement.to_bytes(), self.to).await;
        sent.ok().map(|_| announcement.nonce)
    }

    /// Sends our announcement by unicast to a neighbour on the announcement port.
    async fn announce_unicast(&self, to: Ipv4Addr) -> Option<[u8; 8]> {
        let unicast = self.unicast.as_ref()?;
        let announcement = self.announcement(false);
        let target = SocketAddr::V4(SocketAddrV4::new(to, self.announce_port));
        unicast
            .send_to(&announcement.to_bytes(), target)
            .await
            .ok()
            .map(|_| announcement.nonce)
    }

    fn said_leaving(&mut self) {
        self.leave = None;
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        if self.leaving_enabled
            && let Some(socket) = self.leave.take()
        {
            let announcement = self.announcement(true);
            let _ = socket.set_nonblocking(true);
            let _ = socket.send_to(&announcement.to_bytes(), self.to);
        }
    }
}

pub(super) fn open_multicast(setting: Setting) -> Result<std::net::UdpSocket> {
    use std::os::fd::FromRawFd;
    // SAFETY: plain socket(2); the descriptor is owned by `socket` right after.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        bail!(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh, valid descriptor that nothing else owns.
    let socket = unsafe { std::net::UdpSocket::from_raw_fd(fd) };
    // SAFETY: valid descriptor; FD_CLOEXEC so a host's child process never inherits it.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        bail!(std::io::Error::last_os_error());
    }
    set_int(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, 1)?;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    set_int(fd, libc::SOL_SOCKET, libc::SO_REUSEPORT, 1)?;
    // Only the groups this socket joined, not every group another program joined.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    set_int(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_ALL, 0)?;
    let address = libc::sockaddr_in {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        sin_len: std::mem::size_of::<libc::sockaddr_in>() as u8,
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: setting.port.to_be(),
        sin_addr: in_addr(GROUP),
        sin_zero: [0; 8],
    };
    // SAFETY: `address` is a valid sockaddr_in of the given size.
    let bound = unsafe {
        libc::bind(
            fd,
            (&address as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if bound != 0 {
        bail!(std::io::Error::last_os_error());
    }
    let interface = setting.interface.address;
    socket.join_multicast_v4(&GROUP, &interface)?;
    socket.set_multicast_ttl_v4(1)?;
    // Other nodes on this machine hear us; our own announcements are recognised and ignored.
    socket.set_multicast_loop_v4(true)?;
    let out = in_addr(interface);
    // SAFETY: valid descriptor and a valid in_addr of the given size.
    let set = unsafe {
        libc::setsockopt(
            fd,
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_IF,
            (&out as *const libc::in_addr).cast(),
            std::mem::size_of::<libc::in_addr>() as libc::socklen_t,
        )
    };
    if set != 0 {
        bail!(std::io::Error::last_os_error());
    }
    Ok(socket)
}

/// A second UDP socket on the interface address and announcement port for unicast
/// announcements, sharing the port with other nodes as the multicast socket does.
pub(super) fn open_unicast(setting: Setting) -> Result<std::net::UdpSocket> {
    use std::os::fd::FromRawFd;
    // SAFETY: plain socket(2); the descriptor is owned by `socket` right after.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        bail!(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh, valid descriptor that nothing else owns.
    let socket = unsafe { std::net::UdpSocket::from_raw_fd(fd) };
    // SAFETY: valid descriptor; FD_CLOEXEC so a host's child process never inherits it.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        bail!(std::io::Error::last_os_error());
    }
    set_int(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, 1)?;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    set_int(fd, libc::SOL_SOCKET, libc::SO_REUSEPORT, 1)?;
    let address = libc::sockaddr_in {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        sin_len: std::mem::size_of::<libc::sockaddr_in>() as u8,
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: setting.port.to_be(),
        sin_addr: in_addr(setting.interface.address),
        sin_zero: [0; 8],
    };
    // SAFETY: `address` is a valid sockaddr_in of the given size.
    let bound = unsafe {
        libc::bind(
            fd,
            (&address as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if bound != 0 {
        bail!(std::io::Error::last_os_error());
    }
    Ok(socket)
}

/// Set TCP_USER_TIMEOUT on a LAN protected connection (Linux and Android only).
pub(crate) fn set_lan_user_timeout(stream: &TcpStream) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        let value: libc::c_uint = LAN_USER_TIMEOUT_MS;
        // SAFETY: valid descriptor and a valid unsigned int of the given size.
        let set = unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::IPPROTO_TCP,
                libc::TCP_USER_TIMEOUT,
                (&value as *const libc::c_uint).cast(),
                std::mem::size_of::<libc::c_uint>() as libc::socklen_t,
            )
        };
        let _ = set;
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = stream;
}

fn in_addr(ip: Ipv4Addr) -> libc::in_addr {
    libc::in_addr {
        s_addr: u32::from_ne_bytes(ip.octets()),
    }
}

fn set_int(
    fd: libc::c_int,
    level: libc::c_int,
    name: libc::c_int,
    value: libc::c_int,
) -> Result<()> {
    // SAFETY: valid descriptor and a valid int of the given size.
    let set = unsafe {
        libc::setsockopt(
            fd,
            level,
            name,
            (&value as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if set != 0 {
        bail!(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface(text: &str) -> Interface {
        Interface::parse(text).unwrap()
    }

    fn bytes(port: u16, nonce: u8, leaving: bool) -> [u8; ANNOUNCEMENT_BYTES] {
        Announcement {
            port,
            nonce: [nonce; 8],
            leaving,
        }
        .to_bytes()
    }

    fn from(ip: &str) -> SocketAddr {
        SocketAddr::new(ip.parse().unwrap(), 50_000)
    }

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[tokio::test]
    async fn dedicated_ports_accept_only_while_open() {
        let a = Socket::private_listener(Ipv4Addr::LOCALHOST).unwrap();
        let b = Socket::private_listener(Ipv4Addr::LOCALHOST).unwrap();
        let old = a.local_addr().unwrap();
        assert_ne!(old, b.local_addr().unwrap());
        drop(a);
        assert!(TcpStream::connect(old).await.is_err());
        let client = TcpStream::connect(b.local_addr().unwrap()).await.unwrap();
        assert_eq!(b.accept().await.unwrap().1, client.local_addr().unwrap());
    }

    #[test]
    fn fresh_binding_survives_closed_multicast_windows() {
        let start = Instant::now();
        let mut peers = Peers::new(interface("192.168.1.20/24"), 39000, start);
        let a = addr("192.168.1.31:4000");
        let id = LinkId(7);
        assert_eq!(
            peers.heard(start, from("192.168.1.31"), &bytes(4000, 1, false)),
            Heard::New(a)
        );
        peers.listed(a, id);
        let later = start + PEER_TTL * 4;
        assert!(peers.expire(later, &[id], &[]).is_empty());
        assert_eq!(peers.expire(later, &[], &[]), vec![(a, id)]);
    }

    #[test]
    fn announcement_round_trips_and_carries_no_identity() {
        let announcement = Announcement {
            port: 39_000,
            nonce: [7; 8],
            leaving: false,
        };
        let wire = announcement.to_bytes();
        assert_eq!(wire.len(), 17);
        assert_eq!(&wire[..6], b"PWLAN\x01");
        // Magic, version, flags, port, nonce: nothing else fits.
        assert_eq!(&wire[6..9], &[0, 0x98, 0x58]);
        assert_eq!(&wire[9..], &[7; 8]);
        assert_eq!(Announcement::parse(&wire), Some(announcement));
        let leaving = Announcement {
            leaving: true,
            ..announcement
        };
        assert_eq!(Announcement::parse(&leaving.to_bytes()), Some(leaving));
        // Other versions, unknown flags, port 0 and other lengths are ignored.
        let changed = |at: usize, value: u8| {
            let mut changed = wire;
            changed[at] = value;
            changed.to_vec()
        };
        for broken in [
            changed(5, 2),
            changed(6, 2),
            {
                let mut zero = wire;
                zero[7] = 0;
                zero[8] = 0;
                zero.to_vec()
            },
            wire[..16].to_vec(),
            [&wire[..], &[0]].concat(),
            changed(4, b'X'),
            Vec::new(),
        ] {
            assert_eq!(Announcement::parse(&broken), None, "{broken:?}");
        }
    }

    #[test]
    fn announcements_require_an_unprivileged_tcp_port() {
        for port in [0, 1, 443, 1023] {
            assert!(Announcement::parse(&bytes(port, 1, false)).is_none());
        }
        assert!(Announcement::parse(&bytes(1024, 1, false)).is_some());
    }

    #[test]
    fn unbound_lan_dials_are_paced() {
        let start = Instant::now();
        let dial = Dial::default();
        assert!(dial.try_start(start, false));
        for seconds in 1..10 {
            assert!(!dial.try_start(start + Duration::from_secs(seconds), false));
        }
        let later = start + UNBOUND_DIAL_GAP;
        assert!(dial.try_start(later, false));
        assert!(
            dial.try_start(later, true),
            "a bound link can reconnect immediately"
        );
        assert!(!dial.try_start(later, false));
    }

    #[test]
    fn only_local_networks_can_be_named() {
        assert_eq!(
            interface("192.168.1.20/24"),
            Interface {
                address: Ipv4Addr::new(192, 168, 1, 20),
                prefix: 24
            }
        );
        for ok in [
            "10.0.0.5/8",
            "172.16.3.4/12",
            "169.254.9.9/16",
            "127.0.0.1/8",
        ] {
            Interface::parse(ok).unwrap();
        }
        for bad in [
            "8.8.8.8/24",
            "100.100.1.2/10",
            "192.168.1.20",
            "192.168.1.20/7",
            "192.168.1.20/31",
            "192.168.1.0/24",
            "192.168.1.255/24",
            "fe80::1/64",
            "",
        ] {
            assert!(Interface::parse(bad).is_err(), "{bad}");
        }
        let home = interface("192.168.1.20/24");
        assert!(home.contains("192.168.1.200".parse().unwrap()));
        assert!(!home.contains("192.168.2.1".parse().unwrap()));
        assert!(!home.host("192.168.1.255".parse().unwrap()));
        assert!(!home.host("192.168.1.0".parse().unwrap()));
    }

    #[test]
    fn a_new_neighbour_becomes_a_link_and_strangers_off_the_subnet_do_not() {
        let now = Instant::now();
        let mut peers = Peers::new(interface("192.168.1.20/24"), 39_000, now);
        let heard = peers.heard(now, from("192.168.1.30"), &bytes(41_000, 1, false));
        assert_eq!(heard, Heard::New(addr("192.168.1.30:41000")));
        peers.listed(addr("192.168.1.30:41000"), LinkId(7));
        assert_eq!(
            peers.heard(now, from("192.168.1.30"), &bytes(41_000, 2, false)),
            Heard::Known
        );
        // Another subnet, a public address, the broadcast address, IPv6, garbage.
        for ip in ["192.168.2.30", "8.8.8.8", "192.168.1.255", "::1"] {
            assert_eq!(
                peers.heard(now, from(ip), &bytes(41_000, 3, false)),
                Heard::Ignored("outside"),
                "{ip}"
            );
        }
        assert_eq!(
            peers.heard(now, from("192.168.1.31"), b"hello"),
            Heard::Ignored("malformed")
        );
        assert_eq!(peers.owned_count(), 1);
    }

    #[test]
    fn own_announcements_are_ignored() {
        let now = Instant::now();
        let mut peers = Peers::new(interface("127.0.0.1/8"), 39_000, now);
        peers.sent([9; 8], now, 0);
        // Our own nonce, also with another port.
        assert_eq!(
            peers.heard(now, from("127.0.0.1"), &bytes(39_123, 9, false)),
            Heard::Ignored("own")
        );
        // Our own address and port with a nonce we no longer remember.
        assert_eq!(
            peers.heard(now, from("127.0.0.1"), &bytes(39_000, 1, false)),
            Heard::Ignored("own")
        );
        // Another node on the same machine.
        assert_eq!(
            peers.heard(now, from("127.0.0.1"), &bytes(39_001, 1, false)),
            Heard::New(addr("127.0.0.1:39001"))
        );
        // Only the last 16 are remembered.
        for n in 20..36 {
            peers.sent([n; 8], now, 0);
        }
        assert!(!peers.own.contains(&[9; 8]));
    }

    #[test]
    fn caps_and_rates_hold() {
        let start = Instant::now();
        let mut peers = Peers::new(interface("10.0.0.1/8"), 39_000, start);
        // Four new neighbours at once, then one every 2 seconds.
        let mut new = 0;
        for i in 0..20_u8 {
            let ip = format!("10.0.0.{}", 10 + i);
            if let Heard::New(address) = peers.heard(start, from(&ip), &bytes(41_000, i, false)) {
                peers.listed(address, LinkId(u32::from(i)));
                new += 1;
            }
        }
        assert_eq!(new, 4);
        let at = start + Duration::from_millis(1_900);
        let heard = peers.heard(at, from("10.0.0.99"), &bytes(41_000, 99, false));
        assert_eq!(heard, Heard::Ignored("rate"));
        let at = start + Duration::from_millis(2_000);
        let heard = peers.heard(at, from("10.0.0.99"), &bytes(41_000, 99, false));
        assert_eq!(heard, Heard::New(addr("10.0.0.99:41000")));
        // Never more than eight, however long it goes on.
        let mut now = start;
        for i in 0..200_u8 {
            now += Duration::from_millis(500);
            let ip = format!("10.0.1.{i}");
            if let Heard::New(address) = peers.heard(now, from(&ip), &bytes(41_000, i, false)) {
                peers.listed(address, LinkId(1000 + u32::from(i)));
            }
        }
        assert_eq!(peers.peers.len(), MAX_LAN_LINKS);
        assert_eq!(
            peers.heard(now, from("10.0.2.1"), &bytes(41_000, 1, false)),
            Heard::Ignored("full")
        );
        // A flood: 40 at once, then 20 a second, are looked at; the rest is dropped unparsed.
        let flood = now + Duration::from_secs(10);
        let looked = (0..1000)
            .filter(|_| peers.heard(flood, from("10.0.0.10"), b"x") != Heard::Ignored("rate"))
            .count();
        assert_eq!(looked, 40);
        let later = flood + Duration::from_secs(1);
        let looked = (0..1000)
            .filter(|_| peers.heard(later, from("10.0.0.10"), b"x") != Heard::Ignored("rate"))
            .count();
        assert_eq!(looked, 20);
    }

    #[test]
    fn one_ip_can_use_only_two_lan_places() {
        let now = Instant::now();
        let mut peers = Peers::new(interface("10.0.0.1/8"), 39000, now);
        let sender = from("10.0.0.2");
        let ip: Ipv4Addr = "10.0.0.2".parse().unwrap();
        let first = SocketAddr::new(sender.ip(), 41000);
        assert_eq!(
            peers.heard(now, sender, &bytes(41000, 1, false)),
            Heard::New(first)
        );
        peers.listed(first, LinkId(41000));
        // A second port on the same address waits for the check of the first.
        let second = SocketAddr::new(sender.ip(), 41001);
        assert_eq!(
            peers.heard(now, sender, &bytes(41001, 1, false)),
            Heard::Pending(second)
        );
        assert_eq!(peers.take_checks(), vec![(first, LinkId(41000))]);
        assert_eq!(peers.list_pending(ip, now), Some(second));
        peers.listed(second, LinkId(41001));
        // A third port on a full address is held pending, then dropped when no place is free.
        let third = SocketAddr::new(sender.ip(), 41002);
        assert_eq!(
            peers.heard(now, sender, &bytes(41002, 2, false)),
            Heard::Pending(third)
        );
        assert_eq!(peers.list_pending(ip, now), None);
        assert_eq!(peers.pending_count(), 0);
        assert!(matches!(
            peers.heard(now, from("10.0.0.3"), &bytes(41002, 3, false)),
            Heard::New(_)
        ));
        assert!(matches!(
            peers.heard(now, sender, &bytes(41000, 4, true)),
            Heard::Left(..)
        ));
        let later = now + Duration::from_secs(2);
        assert_eq!(
            peers.heard(later, sender, &bytes(41002, 5, false)),
            Heard::Pending(third)
        );
        assert_eq!(peers.list_pending(ip, later), Some(third));
    }

    #[test]
    fn neighbours_go_when_quiet_or_leaving_and_all_go_with_the_network() {
        let start = Instant::now();
        let mut peers = Peers::new(interface("192.168.1.20/24"), 39_000, start);
        let (a, b, c) = (
            addr("192.168.1.31:4000"),
            addr("192.168.1.32:4000"),
            addr("192.168.1.33:4000"),
        );
        for (i, address) in [a, b, c].into_iter().enumerate() {
            let ip = address.ip().to_string();
            let heard = peers.heard(start, from(&ip), &bytes(4000, i as u8, false));
            assert_eq!(heard, Heard::New(address));
            peers.listed(address, LinkId(i as u32));
        }
        // All three answered on their links.
        assert!(
            peers
                .expire(start, &[LinkId(0), LinkId(1), LinkId(2)], &[])
                .is_empty()
        );
        // b is somebody else's link: it is never dropped from here.
        peers.not_owned(b);
        // a keeps announcing, c leaves, b falls quiet.
        let later = start + PEER_TTL - Duration::from_secs(1);
        assert_eq!(
            peers.heard(later, from("192.168.1.31"), &bytes(4000, 10, false)),
            Heard::Known
        );
        assert_eq!(
            peers.heard(later, from("192.168.1.33"), &bytes(4000, 11, true)),
            Heard::Left(c, LinkId(2))
        );
        // A leaving announcement for somebody unknown does nothing.
        assert_eq!(
            peers.heard(later, from("192.168.1.34"), &bytes(4000, 12, true)),
            Heard::Ignored("unknown")
        );
        assert_eq!(peers.expire(start + PEER_TTL, &[], &[]), Vec::new());
        assert_eq!(peers.owned_count(), 1);
        // Quiet for the whole time: gone.
        assert_eq!(
            peers.expire(later + PEER_TTL, &[], &[]),
            vec![(a, LinkId(0))]
        );
        assert_eq!(peers.owned_count(), 0);
        // The network goes: every link listed from here goes with it.
        let mut peers = Peers::new(interface("192.168.1.20/24"), 39_000, start);
        for (i, address) in [a, b].into_iter().enumerate() {
            let ip = address.ip().to_string();
            assert_eq!(
                peers.heard(start, from(&ip), &bytes(4000, i as u8, false)),
                Heard::New(address)
            );
            peers.listed(address, LinkId(10 + i as u32));
        }
        assert_eq!(peers.take_all(), vec![(a, LinkId(10)), (b, LinkId(11))]);
        assert_eq!(peers.owned_count(), 0);
        // A link that could not be listed is tried again at the next announcement.
        let heard = peers.heard(start, from("192.168.1.31"), &bytes(4000, 1, false));
        assert_eq!(heard, Heard::New(a));
        peers.failed(a);
        let heard = peers.heard(start, from("192.168.1.31"), &bytes(4000, 2, false));
        assert_eq!(heard, Heard::New(a));
    }

    #[test]
    fn announcements_alone_do_not_renew_a_slot() {
        let start = Instant::now();
        let mut peers = Peers::new(interface("192.168.1.20/24"), 39000, start);
        let a = addr("192.168.1.31:4000");
        let announce = |peers: &mut Peers, at, n| peers.heard(at, a, &bytes(4000, n, false));
        assert_eq!(announce(&mut peers, start, 1), Heard::New(a));
        peers.listed(a, LinkId(7));
        let end = start + PEER_TTL;
        assert_eq!(announce(&mut peers, end, 2), Heard::Unanswered(a));
        assert_eq!(peers.expire(end, &[], &[]), vec![(a, LinkId(7))]);
        assert_eq!(announce(&mut peers, end, 3), Heard::New(a));
    }

    #[test]
    fn asymmetric_announcements_do_not_enter_cooldown() {
        let start = Instant::now();
        let mut a = Peers::new(interface("192.168.1.20/24"), 39000, start);
        let mut b = Peers::new(interface("192.168.1.21/24"), 39001, start);
        let a_address = addr("192.168.1.20:39000");
        let b_address = addr("192.168.1.21:39001");
        assert_eq!(
            a.heard(start, b_address, &bytes(39001, 1, false)),
            Heard::New(b_address)
        );
        a.listed(b_address, LinkId(0));

        // B can already complete a handshake, but missed A's announcement and has no link back.
        let later = start + BIND_WITHIN;
        assert!(a.expire(later, &[], &[]).is_empty());
        assert_eq!(
            b.heard(later, a_address, &bytes(39000, 2, false)),
            Heard::New(a_address)
        );
        b.listed(a_address, LinkId(0));
        assert_eq!(
            a.heard(later, b_address, &bytes(39001, 3, false)),
            Heard::Unanswered(b_address)
        );
        assert!(a.expire(later, &[LinkId(0)], &[]).is_empty());
        assert!(b.expire(later, &[LinkId(0)], &[]).is_empty());
    }

    #[test]
    fn a_link_whose_dial_fails_is_given_up_and_its_address_waits() {
        let start = Instant::now();
        let mut peers = Peers::new(interface("192.168.1.20/24"), 39_000, start);
        let (real, made_up) = (addr("192.168.1.31:4000"), addr("192.168.1.66:4000"));
        for (i, address) in [real, made_up].into_iter().enumerate() {
            let ip = address.ip().to_string();
            assert_eq!(
                peers.heard(start, from(&ip), &bytes(4000, i as u8, false)),
                Heard::New(address)
            );
            peers.listed(address, LinkId(i as u32));
        }
        // The real neighbour answers; the made-up one keeps announcing but fails to connect.
        let mut now = start;
        let mut gone = Vec::new();
        while now < start + BIND_WITHIN {
            now += Duration::from_secs(1);
            for ip in ["192.168.1.31", "192.168.1.66"] {
                peers.heard(now, from(ip), &bytes(4000, 7, false));
            }
            gone.extend(peers.expire(now, &[LinkId(0)], &[LinkId(1)]));
        }
        assert_eq!(gone, vec![(made_up, LinkId(1))]);
        assert_eq!(peers.owned_count(), 1);
        // Its address is not listed again for the cooldown, then it is.
        let heard = peers.heard(
            now + COOLDOWN / 2,
            from("192.168.1.66"),
            &bytes(4000, 8, false),
        );
        assert_eq!(heard, Heard::Ignored("cooldown"));
        let after = now + COOLDOWN;
        let heard = peers.heard(after, from("192.168.1.66"), &bytes(4000, 9, false));
        assert_eq!(heard, Heard::New(made_up));
        peers.heard(after, from("192.168.1.31"), &bytes(4000, 9, false));
        // An answer once is enough: a neighbour whose greetings pause later stays while it is heard.
        let mut now = after;
        peers.listed(made_up, LinkId(2));
        assert!(peers.expire(now, &[LinkId(0), LinkId(2)], &[]).is_empty());
        for _ in 0..60 {
            now += Duration::from_secs(1);
            peers.heard(now, from("192.168.1.66"), &bytes(4000, 10, false));
            peers.heard(now, from("192.168.1.31"), &bytes(4000, 10, false));
            assert!(peers.expire(now, &[], &[]).is_empty());
        }
    }

    #[test]
    fn an_announcement_is_overdue_by_the_wall_clock() {
        let now = Instant::now();
        let mut peers = Peers::new(interface("192.168.1.20/24"), 39_000, now);
        assert!(!peers.overdue(1_000_000));
        assert_eq!(peers.may_send_at(), None);
        peers.sent([1; 8], now, 1_000_000);
        assert_eq!(peers.may_send_at(), Some(now + MIN_GAP));
        assert!(!peers.overdue(1_000_000 + 19_999));
        assert!(peers.overdue(1_000_000 + 20_000));
        // A clock that went back is not overdue.
        assert!(!peers.overdue(5));
    }

    #[test]
    fn inbound_connections_are_limited_per_address_but_not_on_loopback() {
        let now = Instant::now();
        let mut rate = InboundRate::new();
        let stranger = Some("192.168.1.66".parse().unwrap());
        let allowed = (0..100).filter(|_| rate.allow(stranger, now)).count();
        assert_eq!(allowed, 8);
        assert!(rate.allow(Some("192.168.1.67".parse().unwrap()), now));
        assert!(rate.allow(stranger, now + Duration::from_secs(1)));
        let local = Some("127.0.0.1".parse().unwrap());
        assert_eq!((0..100).filter(|_| rate.allow(local, now)).count(), 100);
        // Many addresses: those that are quiet again make room.
        let mut rate = InboundRate::new();
        for i in 0..INBOUND_ADDRESSES {
            let ip = Ipv4Addr::from(0x0a00_0000 + i as u32);
            assert!(rate.allow(Some(IpAddr::V4(ip)), now));
        }
        assert!(!rate.allow(Some("192.168.9.9".parse().unwrap()), now));
        assert!(rate.allow(
            Some("192.168.9.9".parse().unwrap()),
            now + Duration::from_secs(10)
        ));
    }

    #[test]
    fn unreachable_tracks_announcing_peers_whose_dial_failed_and_clears() {
        let start = Instant::now();
        let mut peers = Peers::new(interface("192.168.1.20/24"), 39_000, start);
        let blocked = addr("192.168.1.66:4000");
        assert_eq!(peers.unreachable_count(), 0);
        assert_eq!(
            peers.heard(start, from("192.168.1.66"), &bytes(4000, 1, false)),
            Heard::New(blocked)
        );
        peers.listed(blocked, LinkId(1));

        // Fail for BIND_WITHIN while continuing to announce -> counted as unreachable.
        let mut now = start;
        while now < start + BIND_WITHIN {
            now += Duration::from_secs(1);
            let heard = peers.heard(now, from("192.168.1.66"), &bytes(4000, 2, false));
            let seconds = now.duration_since(start).as_secs();
            let expected = if seconds.is_multiple_of(ANSWER_GAP.as_secs()) {
                Heard::Unanswered(blocked)
            } else {
                Heard::Known
            };
            assert_eq!(heard, expected);
            peers.expire(now, &[], &[LinkId(1)]);
        }
        assert_eq!(peers.unreachable_count(), 1);

        // Announcements while in cooldown refresh its TTL so it keeps counting.
        now += PEER_TTL - Duration::from_secs(5);
        assert_eq!(
            peers.heard(now, from("192.168.1.66"), &bytes(4000, 3, false)),
            Heard::Ignored("cooldown")
        );
        assert!(
            peers
                .expire(now + Duration::from_secs(4), &[], &[])
                .is_empty()
        );
        assert_eq!(peers.unreachable_count(), 1);

        // A leaving announcement while in cooldown clears unreachable at once.
        assert_eq!(
            peers.heard(
                now + Duration::from_secs(5),
                from("192.168.1.66"),
                &bytes(4000, 4, true)
            ),
            Heard::Ignored("unknown")
        );
        assert_eq!(peers.unreachable_count(), 0);

        // Quiet for PEER_TTL drops unreachable.
        let start2 = now + COOLDOWN + Duration::from_secs(10);
        assert_eq!(
            peers.heard(start2, from("192.168.1.66"), &bytes(4000, 5, false)),
            Heard::New(blocked)
        );
        peers.listed(blocked, LinkId(2));
        peers.heard(
            start2 + BIND_WITHIN - Duration::from_secs(1),
            from("192.168.1.66"),
            &bytes(4000, 6, false),
        );
        peers.expire(start2 + BIND_WITHIN, &[], &[LinkId(2)]);
        assert_eq!(peers.unreachable_count(), 1);
        peers.expire(
            start2 + BIND_WITHIN - Duration::from_secs(1) + PEER_TTL,
            &[],
            &[],
        );
        assert_eq!(peers.unreachable_count(), 0);

        // Later successful bind removes it, and take_all clears on network change.
        let start3 = start2 + COOLDOWN + PEER_TTL + Duration::from_secs(10);
        let b2 = addr("192.168.1.67:4000");
        assert_eq!(
            peers.heard(start3, from("192.168.1.66"), &bytes(4000, 7, false)),
            Heard::New(blocked)
        );
        peers.listed(blocked, LinkId(3));
        assert_eq!(
            peers.heard(start3, from("192.168.1.67"), &bytes(4000, 8, false)),
            Heard::New(b2)
        );
        peers.listed(b2, LinkId(4));
        peers.heard(
            start3 + BIND_WITHIN - Duration::from_secs(1),
            from("192.168.1.66"),
            &bytes(4000, 8, false),
        );
        peers.heard(
            start3 + BIND_WITHIN - Duration::from_secs(1),
            from("192.168.1.67"),
            &bytes(4000, 8, false),
        );
        peers.expire(start3 + BIND_WITHIN, &[], &[LinkId(3), LinkId(4)]);
        assert_eq!(peers.unreachable_count(), 2);

        // Keep both alive with periodic announcements across COOLDOWN.
        let mut t = start3 + BIND_WITHIN;
        for _ in 0..7 {
            t += Duration::from_secs(40);
            assert_eq!(
                peers.heard(t, from("192.168.1.66"), &bytes(4000, 9, false)),
                Heard::Ignored("cooldown")
            );
            assert_eq!(
                peers.heard(t, from("192.168.1.67"), &bytes(4000, 9, false)),
                Heard::Ignored("cooldown")
            );
            peers.expire(t, &[], &[]);
        }
        assert_eq!(peers.unreachable_count(), 2);

        // Cooldown ended: blocked answers cleanly so only b2 stays unreachable.
        let after_cool = start3 + BIND_WITHIN + COOLDOWN + Duration::from_secs(1);
        assert_eq!(
            peers.heard(after_cool, from("192.168.1.66"), &bytes(4000, 10, false)),
            Heard::New(blocked)
        );
        peers.listed(blocked, LinkId(5));
        assert_eq!(
            peers.heard(after_cool, from("192.168.1.67"), &bytes(4000, 10, false)),
            Heard::New(b2)
        );
        peers.expire(after_cool, &[LinkId(5)], &[]);
        assert_eq!(peers.unreachable_count(), 1);

        peers.take_all();
        assert_eq!(peers.unreachable_count(), 0);
    }

    #[test]
    fn unreachable_is_bounded_and_evicts_oldest() {
        let mut now = Instant::now();
        let mut peers = Peers::new(interface("10.0.0.1/8"), 39_000, now);
        let mut unreachable_addrs: Vec<SocketAddr> = Vec::new();
        let mut next_n = 0_usize;
        while unreachable_addrs.len() < COOLDOWN_ADDRESSES + 4 {
            let mut batch = Vec::new();
            for _ in 0..MAX_LAN_LINKS {
                let ip = format!("10.0.{}.{}", next_n / 250 + 1, (next_n % 250) + 1);
                let address = addr(&format!("{ip}:4000"));
                now += Duration::from_secs(2);
                assert_eq!(
                    peers.heard(now, from(&ip), &bytes(4000, 1, false)),
                    Heard::New(address)
                );
                let link = LinkId(next_n as u32);
                peers.listed(address, link);
                batch.push((address, ip, link));
                next_n += 1;
            }
            // Wait long enough for the newest batch entry to reach BIND_WITHIN, while pacing
            // refresh announcements inside RECEIVE_RATE and well under PEER_TTL.
            now += Duration::from_secs(15);
            for address in &unreachable_addrs {
                now += Duration::from_millis(60);
                let ip = address.ip().to_string();
                let heard = peers.heard(now, from(&ip), &bytes(4000, 2, false));
                assert_ne!(heard, Heard::Ignored("rate"));
            }
            now += Duration::from_secs(15);
            for (_, ip, _) in &batch {
                now += Duration::from_millis(60);
                assert_eq!(
                    peers.heard(now, from(ip), &bytes(4000, 2, false)),
                    Heard::Unanswered(addr(&format!("{ip}:4000")))
                );
            }
            peers.expire(
                now,
                &[],
                &batch.iter().map(|(_, _, id)| *id).collect::<Vec<_>>(),
            );
            for (address, _, _) in batch {
                unreachable_addrs.push(address);
            }
        }
        let excess = unreachable_addrs.len() - COOLDOWN_ADDRESSES;
        assert_eq!(peers.unreachable_count(), COOLDOWN_ADDRESSES);
        for old in &unreachable_addrs[..excess] {
            assert!(
                !peers.unreachable.contains_key(old),
                "expected {old} evicted"
            );
        }
        for recent in &unreachable_addrs[excess..] {
            assert!(
                peers.unreachable.contains_key(recent),
                "expected {recent} kept"
            );
        }
    }
    #[test]
    fn a_new_port_checks_older_ports_on_the_same_ip_and_only_removes_the_same_listing() {
        let now = Instant::now();
        let mut peers = Peers::new(interface("192.168.1.20/24"), 39_000, now);
        let ip: Ipv4Addr = "192.168.1.31".parse().unwrap();
        let (old, second) = (addr("192.168.1.31:4000"), addr("192.168.1.31:4001"));
        assert_eq!(
            peers.heard(now, from("192.168.1.31"), &bytes(4000, 0, false)),
            Heard::New(old)
        );
        peers.listed(old, LinkId(10));
        assert!(peers.take_checks().is_empty());
        // A second port on the same address is held pending and asks for the older one.
        assert_eq!(
            peers.heard(now, from("192.168.1.31"), &bytes(4001, 1, false)),
            Heard::Pending(second)
        );
        assert_eq!(peers.take_checks(), vec![(old, LinkId(10))]);
        assert_eq!(peers.list_pending(ip, now), Some(second));
        peers.listed(second, LinkId(11));
        // A third port on the full address is held pending and checks both older ones.
        let third = addr("192.168.1.31:4002");
        assert_eq!(
            peers.heard(now, from("192.168.1.31"), &bytes(4002, 3, false)),
            Heard::Pending(third)
        );
        assert_eq!(
            peers.take_checks(),
            vec![(old, LinkId(10)), (second, LinkId(11))]
        );
        // The first is dead: its place is free and the pending third is listed.
        assert!(peers.check_dead(old, LinkId(10)));
        assert_eq!(peers.list_pending(ip, now), Some(third));
        peers.listed(third, LinkId(12));
        assert!(peers.take_checks().is_empty());
        // A late result for the old listing never removes the newer one (or another link).
        assert!(!peers.check_dead(old, LinkId(10)));
        assert!(!peers.check_dead(old, LinkId(99)));
        assert!(!peers.check_dead(third, LinkId(10)));
        assert_eq!(
            peers.peers.get(&third).and_then(|p| p.link),
            Some(LinkId(12))
        );
        // A new port on another IP never checks this address.
        assert_eq!(
            peers.heard(now, from("192.168.1.32"), &bytes(4000, 5, false)),
            Heard::New(addr("192.168.1.32:4000"))
        );
        assert!(peers.take_checks().is_empty());
    }

    #[test]
    fn quick_returns_do_not_stay_full_on_one_address() {
        let start = Instant::now();
        let mut peers = Peers::new(interface("10.0.0.1/8"), 39_000, start);
        let sender = from("10.0.0.2");
        let ip: Ipv4Addr = "10.0.0.2".parse().unwrap();
        let mut now = start;
        // First return: port2 waits for the check of port1, which is found dead.
        let first = SocketAddr::new(sender.ip(), 41000);
        assert_eq!(
            peers.heard(now, sender, &bytes(41000, 0, false)),
            Heard::New(first)
        );
        peers.listed(first, LinkId(0));
        let second = SocketAddr::new(sender.ip(), 41001);
        assert_eq!(
            peers.heard(now, sender, &bytes(41001, 1, false)),
            Heard::Pending(second)
        );
        let checks = peers.take_checks();
        assert_eq!(checks, vec![(first, LinkId(0))]);
        assert!(peers.check_dead(checks[0].0, checks[0].1));
        assert_eq!(peers.list_pending(ip, now), Some(second));
        peers.listed(second, LinkId(1));
        // Second return right away: port2 is the only one left, so port3 becomes the pending
        // newcomer after port2's check, and is listed when port2 is dead.
        now += MIN_GAP;
        let third = SocketAddr::new(sender.ip(), 41002);
        assert_eq!(
            peers.heard(now, sender, &bytes(41002, 3, false)),
            Heard::Pending(third)
        );
        let checks = peers.take_checks();
        assert_eq!(checks, vec![(second, LinkId(1))]);
        assert!(peers.check_dead(checks[0].0, checks[0].1));
        assert_eq!(peers.list_pending(ip, now), Some(third));
        peers.listed(third, LinkId(3));
        assert_eq!(peers.peers.len(), 1);
        assert!(peers.peers.contains_key(&third));
        assert_eq!(peers.pending_count(), 0);
    }

    #[test]
    fn pending_newcomers_keep_the_newest_obey_the_cap_and_drop_on_leaving() {
        let start = Instant::now();
        let mut peers = Peers::new(interface("10.0.0.1/8"), 39000, start);
        let mut now = start;
        let mut olds = Vec::new();
        for i in 0..=MAX_PENDING_NEWCOMERS {
            now += Duration::from_secs(4);
            let ip = Ipv4Addr::new(10, 0, 1, (i + 1) as u8);
            let sender = from(&ip.to_string());
            let old = SocketAddr::new(IpAddr::V4(ip), 42000);
            assert_eq!(
                peers.heard(now, sender, &bytes(42000, i as u8, false)),
                Heard::New(old)
            );
            peers.listed(old, LinkId(i as u32 * 2));
            olds.push((ip, old));
            let newcomer = SocketAddr::new(IpAddr::V4(ip), 42001);
            let heard = peers.heard(now, sender, &bytes(42001, i as u8, false));
            if i < MAX_PENDING_NEWCOMERS {
                assert_eq!(heard, Heard::Pending(newcomer));
            } else {
                assert_eq!(heard, Heard::Ignored("pending full"));
            }
        }
        assert_eq!(peers.pending_count(), MAX_PENDING_NEWCOMERS);
        // The newest port on an address replaces its older pending newcomer.
        let (ip, _old) = olds[0];
        let sender = from(&ip.to_string());
        now += Duration::from_secs(4);
        let newest = SocketAddr::new(IpAddr::V4(ip), 42002);
        assert_eq!(
            peers.heard(now, sender, &bytes(42002, 9, false)),
            Heard::Pending(newest)
        );
        assert_eq!(peers.pending_count(), MAX_PENDING_NEWCOMERS);
        assert_eq!(peers.pending.get(&ip).unwrap().address, newest);
        // A leaving announcement for the pending address removes it.
        assert_eq!(
            peers.heard(now, sender, &bytes(42002, 10, true)),
            Heard::Ignored("pending")
        );
        assert_eq!(peers.pending_count(), MAX_PENDING_NEWCOMERS - 1);
        assert!(!peers.pending.contains_key(&ip));
        // The network generation clears every pending newcomer and listed link.
        let _ = peers.take_all();
        assert_eq!(peers.pending_count(), 0);
        assert_eq!(peers.peers.len(), 0);
        assert!(peers.list_pending(ip, now).is_none());
    }

    #[test]
    fn an_unbound_neighbour_is_answered_again_after_the_gap_and_a_bound_one_never() {
        let now = Instant::now();
        let mut peers = Peers::new(interface("192.168.1.10/24"), 9000, now);
        let b = from("192.168.1.11");
        let address = addr("192.168.1.11:9001");
        assert_eq!(
            peers.heard(now, b, &bytes(9001, 1, false)),
            Heard::New(address)
        );
        peers.listed(address, LinkId(1));
        let soon = now + Duration::from_secs(4);
        assert_eq!(peers.heard(soon, b, &bytes(9001, 2, false)), Heard::Known);
        let later = now + ANSWER_GAP;
        assert_eq!(
            peers.heard(later, b, &bytes(9001, 3, false)),
            Heard::Unanswered(address)
        );
        assert_eq!(peers.heard(later, b, &bytes(9001, 4, false)), Heard::Known);
        peers.expire(later, &[LinkId(1)], &[]);
        let bound = later + ANSWER_GAP;
        assert_eq!(peers.heard(bound, b, &bytes(9001, 5, false)), Heard::Known);
    }

    #[test]
    fn remembered_neighbours_are_bounded_local_and_only_greeted_while_missing() {
        let now = Instant::now();
        let mut peers = Peers::new(interface("192.168.1.10/24"), 9000, now);
        peers.heard(now, from("192.168.1.11"), &bytes(9001, 1, false));
        let mut remembered: Vec<Ipv4Addr> =
            (20..30).map(|i| Ipv4Addr::new(192, 168, 1, i)).collect();
        peers.remember(&mut remembered);
        assert_eq!(remembered.len(), MAX_REMEMBERED);
        assert_eq!(remembered[0], Ipv4Addr::new(192, 168, 1, 11));

        let known = [
            Ipv4Addr::new(192, 168, 1, 10), // this phone's own address now
            Ipv4Addr::new(192, 168, 1, 11), // heard already
            Ipv4Addr::new(192, 168, 1, 12),
            Ipv4Addr::new(10, 0, 0, 5), // another network
        ];
        assert_eq!(peers.missing(&known), [Ipv4Addr::new(192, 168, 1, 12)]);
    }

    #[test]
    fn a_late_check_result_only_finishes_its_own_listing() {
        let (_tx, rx) = watch::channel(());
        let (mut checks, _results) = Checks::new(rx);
        let address = addr("192.168.1.31:4000");
        checks.active.insert(address, LinkId(1));
        // A result for an older link of the same address is ignored while a newer link is checked.
        checks.finish(&CheckResult {
            address,
            link: LinkId(0),
            alive: false,
        });
        assert_eq!(checks.active.get(&address), Some(&LinkId(1)));
        assert!(checks.active_on(Ipv4Addr::new(192, 168, 1, 31)));
        checks.finish(&CheckResult {
            address,
            link: LinkId(1),
            alive: true,
        });
        assert!(!checks.active_on(Ipv4Addr::new(192, 168, 1, 31)));
    }

    #[test]
    fn a_refused_redial_after_an_error_drops_the_listing_at_once() {
        let dial = Dial::default();
        dial.record_attempt(crate::protected::DialReport::Completed);
        assert!(!dial.failed.load(Ordering::Relaxed));
        dial.ended_by_error.store(true, Ordering::SeqCst);
        dial.record_attempt(crate::protected::DialReport::Refused);
        assert!(dial.failed.load(Ordering::Relaxed));
        assert!(dial.drop_now.load(Ordering::SeqCst));
        assert!(!dial.ended_by_error.load(Ordering::SeqCst));
        // A timeout instead of a refusal keeps today's rules.
        let timed_out = Dial::default();
        timed_out.record_attempt(crate::protected::DialReport::Completed);
        timed_out.ended_by_error.store(true, Ordering::SeqCst);
        timed_out.record_attempt(crate::protected::DialReport::Failed);
        assert!(timed_out.failed.load(Ordering::Relaxed));
        assert!(!timed_out.drop_now.load(Ordering::SeqCst));
        assert!(!timed_out.ended_by_error.load(Ordering::SeqCst));
        // An initial refusal without an earlier error also keeps today's rules.
        let initial = Dial::default();
        initial.record_attempt(crate::protected::DialReport::Refused);
        assert!(initial.failed.load(Ordering::Relaxed));
        assert!(!initial.drop_now.load(Ordering::SeqCst));
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[tokio::test]
    async fn lan_connections_get_the_fifteen_second_user_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        set_lan_user_timeout(&client);
        use std::os::fd::AsRawFd;
        let mut value: libc::c_uint = 0;
        let mut length = std::mem::size_of::<libc::c_uint>() as libc::socklen_t;
        // SAFETY: valid descriptor and valid output buffer of the given size.
        let got = unsafe {
            libc::getsockopt(
                client.as_raw_fd(),
                libc::IPPROTO_TCP,
                libc::TCP_USER_TIMEOUT,
                (&mut value as *mut libc::c_uint).cast(),
                &mut length,
            )
        };
        assert_eq!(got, 0);
        assert_eq!(value, LAN_USER_TIMEOUT_MS);
        assert_eq!(value, 15_000);
    }
}
