//! Async Protected Links v1 transport, outbound TCP link pooling, and local
//! raw-pipe Unix adapter attachment for `pathweft-node` (`docs/protected-links-spec.md`).

use crate::EventSink;
use crate::node::{DiscoveryLinkKind, State};
use anyhow::{Context, Result, anyhow, bail, ensure};
use pathweft_core::{
    Identity, NodeId, PublicKey,
    discovery::LinkId,
    link::{
        InitiatorHandshake, LINK_VERSION, LinkAuthConfig, LinkBinding, LinkError, LinkEvent,
        LinkSession, MSG1_BYTES, MSG2_BYTES, MSG3_BYTES, RECORD_HEADER_BYTES, ResponderHandshake,
        check_msg1_prefix, validate_record_len,
    },
    random_secret,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    future::Future,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch},
    task::JoinHandle,
    time::timeout,
};

/// Pending-handshake and established-link budgets, kept separate per link class so that
/// unauthenticated inbound TCP peers can never use up the node's own outbound or local
/// Bluetooth adapter links (security review SR-2/SR-3, 22 Nov 2026).
pub(crate) const MAX_PENDING_INBOUND_HANDSHAKES: usize = 16;
pub(crate) const MAX_PENDING_OUTBOUND_HANDSHAKES: usize = 16;
pub(crate) const MAX_PENDING_ADAPTER_HANDSHAKES: usize = 8;
pub(crate) const MAX_INBOUND_LINKS: usize = 32;
pub(crate) const MAX_OUTBOUND_LINKS: usize = 32;
pub(crate) const MAX_ADAPTER_LINKS: usize = 16;
/// Held inbound protected TCP links per remote IP address, so one stranger cannot fill the
/// whole inbound budget (security review, inbound gap after SR-2/SR-3, 22 Nov 2026). Loopback
/// peers are local processes (adapters, tests, demos sharing 127.0.0.1) and are exempt.
pub(crate) const MAX_INBOUND_LINKS_PER_IP: usize = 4;
pub(crate) const LINK_SEND_QUEUE: usize = 32;
/// Places in the bulk queue of a link (large-items design section 4.6, step P2): room for one
/// frame only, so bulk traffic (item pieces) can never fill a link behind private messages.
/// The writer takes the normal queue first (biased) and, after a bulk frame took `t` to write,
/// waits another `t` before the next bulk frame, so bulk uses at most half a link's time.
pub(crate) const LINK_BULK_SEND_QUEUE: usize = 1;
/// Places in the low-priority queue of a link (Nearby part 3, design A7). The writer takes
/// from it only when the normal queue is empty, so a public frame never delays a private one
/// beyond the frame already being written, and a full low queue never fails a private send.
pub(crate) const LINK_LOW_SEND_QUEUE: usize = 2;
/// An envelope (or, for a discovery hop frame, its sealed box) longer than this
/// (14 KiB) goes through the bulk lane even on a relaying phone that cannot see
/// inside envelopes (review of step P2, design section 4.6). 14 KiB sits above
/// every text and group message (12,659 bytes at most) and below a full piece
/// envelope (16,288 bytes typical).
pub(crate) const RELAY_BULK_THRESHOLD_BYTES: usize = 14 * 1024;
pub(crate) const TCP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const BLE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const MAX_ATTACH_HEADER_BYTES: usize = 1024;
pub(crate) const ATTACH_VERSION: u8 = 1;
const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);

/// What one LAN dial attempt did, for the link's failure bookkeeping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialReport {
    Completed,
    Refused,
    Failed,
}

#[derive(Debug)]
pub(crate) enum HandshakeError {
    Io(std::io::Error),
    Protocol(LinkError),
}

impl HandshakeError {
    pub(crate) fn is_auth_failure(&self) -> bool {
        matches!(
            self,
            Self::Protocol(LinkError::AuthFailed | LinkError::PeerMismatch)
        )
    }
}

impl fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "protected-link I/O error: {err}"),
            Self::Protocol(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for HandshakeError {}

impl From<std::io::Error> for HandshakeError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<LinkError> for HandshakeError {
    fn from(err: LinkError) -> Self {
        Self::Protocol(err)
    }
}

/// Which budget a protected link draws on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkClass {
    /// Accepted on the TCP `listen` socket (anyone who can reach it).
    InboundTcp,
    /// Dialed by this node (routes, discovery, outbox).
    OutboundTcp,
    /// A local raw-pipe adapter on the private `adapter_socket`.
    Adapter,
}

struct Budget {
    handshakes: Arc<Semaphore>,
    established: Arc<Semaphore>,
}

impl Budget {
    fn new(handshakes: usize, established: usize) -> Self {
        Self {
            handshakes: Arc::new(Semaphore::new(handshakes)),
            established: Arc::new(Semaphore::new(established)),
        }
    }
}

/// Counts one held inbound link against its remote address until dropped.
pub(crate) struct InboundIpSlot {
    counts: Arc<Mutex<HashMap<IpAddr, usize>>>,
    ip: IpAddr,
}

impl Drop for InboundIpSlot {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap();
        if let Some(count) = counts.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.ip);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PoolKey {
    pub addr: SocketAddr,
    pub expected_peer: Option<PublicKey>,
}

/// Role assumed by a local raw-pipe adapter over its L2CAP/stream channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AdapterRole {
    Initiator,
    Responder,
}

/// Specific Android/desktop transport feeding a `direct_wifi` raw-pipe adapter link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterTransport {
    WifiAware,
    WifiDirect,
}

/// Single JSON control header written once by a local raw-pipe adapter upon
/// connecting to `adapter_socket`, before raw stream bytes flow.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterAttach {
    pub adapter: u8,
    pub role: AdapterRole,
    pub kind: DiscoveryLinkKind,
    pub slot: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_peer: Option<PublicKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<AdapterTransport>,
}

/// The other thing that an adapter may say first (E-40): its link on slot `ended` is over. Is its
/// neighbour still connected through another link? The node answers with [`AdapterNeighbour`], in
/// the same form, and closes the connection.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdapterEnded {
    pub(crate) adapter: u8,
    pub(crate) ended: String,
}

/// The slot of the other link, or none. An adapter that dialled does not dial that neighbour
/// again while the link on this slot lasts.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdapterNeighbour {
    pub(crate) also_on: Option<String>,
}

impl AdapterNeighbour {
    pub(crate) async fn write_to<W: AsyncWrite + Unpin>(&self, stream: &mut W) -> Result<()> {
        let body = serde_json::to_vec(self)?;
        stream.write_u32(u32::try_from(body.len())?).await?;
        stream.write_all(&body).await?;
        stream.shutdown().await?;
        Ok(())
    }
}

pub(crate) enum AdapterHello {
    Attach(AdapterAttach),
    Ended(AdapterEnded),
}

impl AdapterHello {
    pub(crate) async fn read_from<R: AsyncRead + Unpin>(
        stream: &mut R,
        own_id: NodeId,
    ) -> Result<Self> {
        let len = stream
            .read_u32()
            .await
            .context("read adapter attach length")? as usize;
        ensure!(
            (1..=MAX_ATTACH_HEADER_BYTES).contains(&len),
            "adapter attach header length {len} outside 1..={MAX_ATTACH_HEADER_BYTES}"
        );
        let mut buf = vec![0_u8; len];
        stream
            .read_exact(&mut buf)
            .await
            .context("read adapter attach header")?;
        if let Ok(ended) = serde_json::from_slice::<AdapterEnded>(&buf)
            && ended.adapter == ATTACH_VERSION
        {
            return Ok(Self::Ended(ended));
        }
        let attach: AdapterAttach =
            serde_json::from_slice(&buf).context("invalid adapter attach header JSON")?;
        ensure!(
            attach.adapter == ATTACH_VERSION,
            "unsupported adapter protocol version {}",
            attach.adapter
        );
        ensure!(
            matches!(
                attach.kind,
                DiscoveryLinkKind::Ble | DiscoveryLinkKind::DirectWifi | DiscoveryLinkKind::Other
            ),
            "unsupported adapter link kind {:?}",
            attach.kind
        );
        ensure!(
            attach.transport.is_none() || attach.kind == DiscoveryLinkKind::DirectWifi,
            "adapter transport {:?} is only valid for direct_wifi links",
            attach.transport
        );
        ensure!(
            (1..=64).contains(&attach.slot.len())
                && attach.slot.bytes().all(|b| (0x21..=0x7e).contains(&b)),
            "adapter slot must be 1..=64 printable ASCII non-whitespace characters"
        );
        ensure!(
            attach
                .expected_peer
                .is_none_or(|peer| peer.node_id() != own_id),
            "adapter expected_peer must not match this node's own identity"
        );
        Ok(Self::Attach(attach))
    }
}

/// Authenticated and encrypted Protected Links v1 byte stream.
pub(crate) struct ProtectedStream<S: AsyncRead + AsyncWrite + Unpin> {
    stream: S,
    session: LinkSession,
}

impl<S: AsyncRead + AsyncWrite + Unpin> ProtectedStream<S> {
    pub(crate) async fn connect_initiator(
        mut stream: S,
        config: LinkAuthConfig<'_>,
    ) -> std::result::Result<Self, HandshakeError> {
        let (hs, msg1) = InitiatorHandshake::start(config, *random_secret())?;
        stream.write_all(&msg1).await?;
        stream.flush().await?;

        let mut msg2 = [0_u8; MSG2_BYTES];
        stream.read_exact(&mut msg2).await?;
        // Verifies auth_R and expected_peer BEFORE constructing Msg 3.
        let (session, msg3, _peer) = hs.finish(&msg2)?;
        stream.write_all(&msg3).await?;
        stream.flush().await?;

        Ok(Self { stream, session })
    }

    pub(crate) async fn accept_responder(
        mut stream: S,
        config: LinkAuthConfig<'_>,
    ) -> std::result::Result<Self, HandshakeError> {
        let mut msg1 = [0_u8; MSG1_BYTES];
        // Read byte 0 first so legacy 0x00 streams reject at once without waiting for 34 bytes.
        stream.read_exact(&mut msg1[..1]).await?;
        check_msg1_prefix(msg1[0])?;
        if LINK_VERSION != msg1[0] {
            return Err(HandshakeError::Protocol(LinkError::UnsupportedVersion(
                msg1[0],
            )));
        }
        stream.read_exact(&mut msg1[1..]).await?;

        let (hs, msg2) = ResponderHandshake::accept(config, &msg1, *random_secret())?;
        stream.write_all(&msg2).await?;
        stream.flush().await?;

        let mut msg3 = [0_u8; MSG3_BYTES];
        stream.read_exact(&mut msg3).await?;
        let (session, _peer) = hs.finish(&msg3)?;

        Ok(Self { stream, session })
    }

    pub(crate) async fn handshake_as(
        stream: S,
        role: AdapterRole,
        config: LinkAuthConfig<'_>,
    ) -> std::result::Result<Self, HandshakeError> {
        match role {
            AdapterRole::Initiator => Self::connect_initiator(stream, config).await,
            AdapterRole::Responder => Self::accept_responder(stream, config).await,
        }
    }

    pub(crate) async fn send_data(&mut self, frame: &[u8]) -> Result<()> {
        let records = self.session.seal_data(frame)?;
        for wire in records {
            if let Err(err) = self.stream.write_all(&wire).await {
                self.session.abort();
                return Err(err).context("write protected link record");
            }
        }
        if let Err(err) = self.stream.flush().await {
            self.session.abort();
            return Err(err).context("flush protected link record");
        }
        Ok(())
    }

    pub(crate) async fn recv_data(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            let mut hdr = [0_u8; RECORD_HEADER_BYTES];
            if let Err(err) = self.stream.read_exact(&mut hdr).await {
                self.session.abort();
                return Err(err).context("read protected link record header");
            }
            let ct_len = match validate_record_len(hdr) {
                Ok(len) => len,
                Err(err) => {
                    self.session.abort();
                    return Err(err.into());
                }
            };
            let mut ct = vec![0_u8; ct_len];
            if let Err(err) = self.stream.read_exact(&mut ct).await {
                self.session.abort();
                return Err(err).context("read protected link record body");
            }
            match self.session.open_record(&ct)? {
                LinkEvent::Data(bytes) => return Ok(Some(bytes)),
                LinkEvent::Rekeyed => continue,
                LinkEvent::Closed => return Ok(None),
            }
        }
    }

    pub(crate) async fn close_gracefully(&mut self) {
        if let Ok(close_wire) = self.session.seal_close() {
            let _ = timeout(CLOSE_FLUSH_TIMEOUT, async {
                self.stream.write_all(&close_wire).await?;
                self.stream.flush().await?;
                self.stream.shutdown().await
            })
            .await;
        }
    }

    pub(crate) fn peer_identity(&self) -> Option<PublicKey> {
        self.session.peer_identity()
    }

    pub(crate) fn context(&self) -> LinkContext {
        LinkContext::new_with_peer(self.session.binding(), self.session.peer_identity())
    }

    pub(crate) fn into_parts(self) -> (S, LinkSession) {
        (self.stream, self.session)
    }
}

/// What one completed Protected Link knows about the group scope (E-7 part 2c, D-31). The link
/// itself stays anonymous. A peer that shares an eligible group with this node sends a signed
/// capability over the link, signed over this link's `binding`, and the node records here which
/// peer proved which group on this one connection. The record is memory only and dies with the
/// link, so a later link has to prove itself again. It holds at most one row per group, and a
/// node has at most 16 groups, so it cannot grow. The node keeps weak references to the live
/// contexts (`State::register_link`), so the sweep can clear a proof whose scope has ended.
#[derive(Clone)]
pub(crate) struct LinkContext {
    inner: Arc<LinkInner>,
}

/// What runs when a link is gone, with the (group, peer) pairs it had proven.
pub(crate) type CloseHook = Arc<dyn Fn(Vec<(NodeId, NodeId)>) + Send + Sync>;

struct ContactCheck {
    next: tokio::time::Instant,
    step: usize,
}

/// Gaps between anonymous contact checks on one link (E-143): early repeats with a growing
/// gap, then one every ten seconds while an invitation is open.
const CONTACT_CHECK_GAPS_MS: [u64; 5] = [1_000, 2_000, 4_000, 8_000, 10_000];

struct LinkInner {
    binding: LinkBinding,
    /// The peer's permanent identity key when the link handshake authenticated it (a public
    /// relay link); personal Protected Links stay anonymous and leave this None.
    peer_identity: Option<PublicKey>,
    /// What path discovery calls this link, if it is one of its links (an adapter's link).
    discovery_link: OnceLock<LinkId>,
    /// A pinned contact confirmed on this adapter, never a group-only identity. Dies with
    /// this exact link, including when a new device reuses the same local slot.
    direct_contact: OnceLock<PublicKey>,
    contact_checks: Mutex<HashMap<NodeId, ContactCheck>>,
    contact_answered: Mutex<Option<tokio::time::Instant>>,
    /// For each group: the peer that proved it on this link, with the exact key it proved with.
    proven: Mutex<BTreeMap<NodeId, (NodeId, PublicKey)>>,
    /// Called once with the (group, peer) pairs this link had proven when it was dropped, so the
    /// node can see that a proof went away with its link. Set by `State::register_link`.
    on_close: Mutex<Option<CloseHook>>,
}

impl Drop for LinkInner {
    fn drop(&mut self) {
        let hook = self.on_close.get_mut().ok().and_then(Option::take);
        if let Some(hook) = hook {
            let pairs: Vec<(NodeId, NodeId)> = self
                .proven
                .get_mut()
                .map(|proven| {
                    proven
                        .iter()
                        .map(|(group, (peer, _))| (*group, *peer))
                        .collect()
                })
                .unwrap_or_default();
            if !pairs.is_empty() {
                hook(pairs);
            }
        }
    }
}

/// A reference to a live link's context that does not keep the link alive.
#[derive(Clone)]
pub(crate) struct WeakLinkContext(std::sync::Weak<LinkInner>);

impl WeakLinkContext {
    pub(crate) fn upgrade(&self) -> Option<LinkContext> {
        self.0.upgrade().map(|inner| LinkContext { inner })
    }
}

/// The result of recording a proof that checked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Proof {
    /// First proof of this group by this peer on this link.
    New,
    /// The same peer already proved this group with the same key. Nothing changes.
    Repeat,
    /// Another peer holds the group on this link, or the 16-group room is full.
    Conflict,
}

impl LinkContext {
    #[cfg(test)]
    pub(crate) fn new(binding: LinkBinding) -> Self {
        Self::new_with_peer(binding, None)
    }

    pub(crate) fn new_with_peer(binding: LinkBinding, peer_identity: Option<PublicKey>) -> Self {
        Self {
            inner: Arc::new(LinkInner {
                binding,
                peer_identity,
                discovery_link: OnceLock::new(),
                direct_contact: OnceLock::new(),
                contact_checks: Mutex::default(),
                contact_answered: Mutex::new(None),
                proven: Mutex::new(BTreeMap::new()),
                on_close: Mutex::new(None),
            }),
        }
    }

    /// The peer identity the link itself authenticated, if any.
    pub(crate) fn peer_identity(&self) -> Option<PublicKey> {
        self.inner.peer_identity
    }

    /// The authenticated peer key for a group on this link: the handshake identity when the
    /// link carried one, the pinned contact confirmed on this very adapter link, or the exact
    /// key the peer proved for this group on this very link. Each of the three is bound to
    /// this link, so a relay's link never yields the key of the node it forwards for.
    pub(crate) fn authenticated_peer(&self, group: NodeId) -> Option<PublicKey> {
        self.peer_identity()
            .or_else(|| self.direct_contact())
            .or_else(|| self.proven(group))
    }

    /// Call `hook` with the proven (group, peer) pairs when the link is gone (its last handle
    /// dropped). Replaces an earlier hook.
    pub(crate) fn on_close(&self, hook: CloseHook) {
        *self.inner.on_close.lock().unwrap() = Some(hook);
    }

    pub(crate) fn downgrade(&self) -> WeakLinkContext {
        WeakLinkContext(Arc::downgrade(&self.inner))
    }

    pub(crate) fn binding(&self) -> &LinkBinding {
        &self.inner.binding
    }

    pub(crate) fn set_discovery_link(&self, link: LinkId) {
        let _ = self.inner.discovery_link.set(link);
    }

    pub(crate) fn discovery_link(&self) -> Option<LinkId> {
        self.inner.discovery_link.get().copied()
    }

    pub(crate) fn direct_contact(&self) -> Option<PublicKey> {
        self.inner.direct_contact.get().copied()
    }

    /// Link-up, discovery and invitation work can all ask for the same check. Each contact
    /// gets early repeats with a growing gap on this link (1, 2, 4, 8, then 10 s), bounded by
    /// the contact limit.
    pub(crate) fn contact_check_due(&self, peer: NodeId) -> bool {
        let mut checks = self.inner.contact_checks.lock().unwrap();
        let now = tokio::time::Instant::now();
        if checks.len() >= crate::node::MAX_CONTACTS && !checks.contains_key(&peer) {
            return false;
        }
        let check = checks
            .entry(peer)
            .or_insert_with(|| ContactCheck { next: now, step: 0 });
        if check.next > now {
            return false;
        }
        let gap = CONTACT_CHECK_GAPS_MS[check.step.min(CONTACT_CHECK_GAPS_MS.len() - 1)];
        check.step = (check.step + 1).min(CONTACT_CHECK_GAPS_MS.len() - 1);
        check.next = now + Duration::from_millis(gap);
        true
    }

    /// How long until the next check for `peer` may be sent on this link; zero when it is due
    /// now and was never scheduled.
    pub(crate) fn contact_check_wait(&self, peer: NodeId) -> Duration {
        let checks = self.inner.contact_checks.lock().unwrap();
        checks
            .get(&peer)
            .map(|check| {
                check
                    .next
                    .saturating_duration_since(tokio::time::Instant::now())
            })
            .unwrap_or_default()
    }

    pub(crate) fn confirm_contact(&self, peer: PublicKey) -> Result<bool> {
        let first = self.inner.direct_contact.set(peer).is_ok();
        ensure!(
            self.direct_contact() == Some(peer),
            "adapter contact changed"
        );
        if first {
            self.inner
                .contact_checks
                .lock()
                .unwrap()
                .remove(&peer.node_id());
        }
        Ok(first)
    }

    /// Answer a repeated check from the same contact at most once per small gap on this link.
    /// A lost answer must not silence this side for the rest of the link (E-143).
    pub(crate) fn contact_answer_due(&self) -> bool {
        const ANSWER_GAP: Duration = Duration::from_millis(500);
        let mut answered = self.inner.contact_answered.lock().unwrap();
        let now = tokio::time::Instant::now();
        if answered.is_some_and(|last| now.duration_since(last) < ANSWER_GAP) {
            return false;
        }
        *answered = Some(now);
        true
    }

    /// The answer could not be written: the next check from the peer may be answered.
    pub(crate) fn contact_answer_failed(&self) {
        *self.inner.contact_answered.lock().unwrap() = None;
    }

    /// The peer that proved `group` on this link, if any.
    pub(crate) fn proven(&self, group: NodeId) -> Option<PublicKey> {
        self.inner
            .proven
            .lock()
            .unwrap()
            .get(&group)
            .map(|(_, key)| *key)
    }

    /// Record a proof that checked. A second proof for the group by another peer is refused, so
    /// the first proven peer keeps the group until its scope ends (the sweep clears it then).
    pub(crate) fn prove(&self, group: NodeId, peer: NodeId, key: PublicKey) -> Proof {
        let mut proven = self.inner.proven.lock().unwrap();
        if proven.len() >= crate::groups::MAX_GROUP_FILES && !proven.contains_key(&group) {
            return Proof::Conflict;
        }
        match proven.entry(group) {
            std::collections::btree_map::Entry::Vacant(row) => {
                row.insert((peer, key));
                Proof::New
            }
            std::collections::btree_map::Entry::Occupied(row) if *row.get() == (peer, key) => {
                Proof::Repeat
            }
            std::collections::btree_map::Entry::Occupied(_) => Proof::Conflict,
        }
    }

    /// Every (group, peer, key) proven on this link, for the sweep.
    pub(crate) fn proofs(&self) -> Vec<(NodeId, NodeId, PublicKey)> {
        self.inner
            .proven
            .lock()
            .unwrap()
            .iter()
            .map(|(group, (peer, key))| (*group, *peer, *key))
            .collect()
    }

    /// Forget the proof of `peer` for `group`, if that peer holds it. Returns whether one went.
    pub(crate) fn clear_proof(&self, group: NodeId, peer: NodeId) -> bool {
        let mut proven = self.inner.proven.lock().unwrap();
        if proven.get(&group).is_some_and(|(held, _)| *held == peer) {
            proven.remove(&group);
            true
        } else {
            false
        }
    }
}

/// What waits for the writer of a link.
pub(crate) enum Queued {
    Frame {
        bytes: Vec<u8>,
        ack: oneshot::Sender<Result<()>>,
    },
    /// End the link, after everything before this is written.
    Close,
}

#[derive(Clone)]
pub(crate) struct OutboundHandle {
    id: u64,
    peer_identity: Option<PublicKey>,
    tx: mpsc::Sender<Queued>,
    /// The bulk queue beside `tx`; `None` on handles built without one (tests), where bulk
    /// frames fall back to the normal queue so they behave exactly as before.
    bulk_tx: Option<mpsc::Sender<Queued>>,
    /// The low-priority queue beside `tx`; `None` on handles built without one (tests),
    /// where low frames fall back to the normal queue.
    low_tx: Option<mpsc::Sender<Queued>>,
    io_timeout: Duration,
    context: LinkContext,
}

impl OutboundHandle {
    #[allow(dead_code)] // kept for test handles without a bulk queue
    pub(crate) fn new(
        id: u64,
        peer_identity: Option<PublicKey>,
        tx: mpsc::Sender<Queued>,
        io_timeout: Duration,
        context: LinkContext,
    ) -> Self {
        Self {
            id,
            peer_identity,
            tx,
            bulk_tx: None,
            low_tx: None,
            io_timeout,
            context,
        }
    }

    #[allow(dead_code)] // test handles with only a bulk lane
    pub(crate) fn new_with_bulk(
        id: u64,
        peer_identity: Option<PublicKey>,
        tx: mpsc::Sender<Queued>,
        bulk_tx: mpsc::Sender<Queued>,
        io_timeout: Duration,
        context: LinkContext,
    ) -> Self {
        Self::new_with_lanes(
            id,
            peer_identity,
            tx,
            Some(bulk_tx),
            None,
            io_timeout,
            context,
        )
    }

    #[allow(dead_code)] // test handles with only a low lane
    pub(crate) fn new_with_low(
        id: u64,
        peer_identity: Option<PublicKey>,
        tx: mpsc::Sender<Queued>,
        low_tx: mpsc::Sender<Queued>,
        io_timeout: Duration,
        context: LinkContext,
    ) -> Self {
        Self::new_with_lanes(
            id,
            peer_identity,
            tx,
            None,
            Some(low_tx),
            io_timeout,
            context,
        )
    }

    fn new_with_lanes(
        id: u64,
        peer_identity: Option<PublicKey>,
        tx: mpsc::Sender<Queued>,
        bulk_tx: Option<mpsc::Sender<Queued>>,
        low_tx: Option<mpsc::Sender<Queued>>,
        io_timeout: Duration,
        context: LinkContext,
    ) -> Self {
        Self {
            id,
            peer_identity,
            tx,
            bulk_tx,
            low_tx,
            io_timeout,
            context,
        }
    }

    /// A real link handle with both extra lanes: bulk (item pieces) and low (Nearby).
    pub(crate) fn new_with_all_lanes(
        id: u64,
        peer_identity: Option<PublicKey>,
        tx: mpsc::Sender<Queued>,
        bulk_tx: mpsc::Sender<Queued>,
        low_tx: mpsc::Sender<Queued>,
        io_timeout: Duration,
        context: LinkContext,
    ) -> Self {
        Self::new_with_lanes(
            id,
            peer_identity,
            tx,
            Some(bulk_tx),
            Some(low_tx),
            io_timeout,
            context,
        )
    }

    pub(crate) fn context(&self) -> &LinkContext {
        &self.context
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    pub(crate) fn peer_identity(&self) -> Option<PublicKey> {
        self.peer_identity
    }

    pub(crate) async fn send_frame(&self, bytes: Vec<u8>) -> Result<()> {
        self.queue_frame(bytes).await
    }

    /// The frame has its place in the link's queue when this returns. The future only tells how
    /// writing it went.
    pub(crate) fn queue_frame(&self, bytes: Vec<u8>) -> impl Future<Output = Result<()>> + use<> {
        let (ack_tx, ack_rx) = oneshot::channel();
        let queued = self.tx.try_send(Queued::Frame { bytes, ack: ack_tx });
        let io_timeout = self.io_timeout;
        async move {
            match queued {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    bail!("protected link send queue is full");
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    bail!("protected link closed");
                }
            }
            timeout(io_timeout, ack_rx)
                .await
                .context("protected link write timed out")?
                .context("protected link writer task stopped")?
        }
    }

    /// Queue a bulk frame (an item piece). It has its place in the bulk queue — room for one
    /// frame — when this returns; the future only tells how writing it went. A full bulk queue
    /// fails here and never touches the normal queue. On a handle without a bulk queue the
    /// frame goes to the normal queue unchanged, as it would have before the bulk lane existed.
    pub(crate) fn queue_bulk_frame(
        &self,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<()>> + use<> {
        let sender = self.bulk_tx.clone().unwrap_or_else(|| self.tx.clone());
        let (ack_tx, ack_rx) = oneshot::channel();
        let queued = sender.try_send(Queued::Frame { bytes, ack: ack_tx });
        let io_timeout = self.io_timeout;
        async move {
            match queued {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    bail!("protected link bulk send queue is full");
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    bail!("protected link closed");
                }
            }
            timeout(io_timeout, ack_rx)
                .await
                .context("protected link write timed out")?
                .context("protected link writer task stopped")?
        }
    }

    /// Queue a low-priority (public) frame. It has its place in the low queue when this is
    /// called, and the future only tells how writing it went. A full low queue fails here
    /// and never touches the normal queue, so public traffic cannot make a private frame
    /// fail or retry.
    pub(crate) fn queue_low_frame(
        &self,
        bytes: Vec<u8>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send>> {
        let Some(sender) = self.low_tx.as_ref() else {
            // B4: no low queue, no low frame. Falling back to the normal queue would
            // let public traffic delay (or be reported as) private traffic.
            return Box::pin(async move { bail!("protected link has no low-priority queue") });
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        let queued = sender.try_send(Queued::Frame { bytes, ack: ack_tx });
        let io_timeout = self.io_timeout;
        Box::pin(async move {
            match queued {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    bail!("protected link low send queue is full");
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    bail!("protected link closed");
                }
            }
            timeout(io_timeout, ack_rx)
                .await
                .context("protected link write timed out")?
                .context("protected link writer task stopped")?
        })
    }

    #[allow(dead_code)] // the item sender (step P4) sends pieces through here
    pub(crate) async fn send_bulk_frame(&self, bytes: Vec<u8>) -> Result<()> {
        self.queue_bulk_frame(bytes).await
    }

    /// Queue a frame being relayed onward: over [`RELAY_BULK_THRESHOLD_BYTES`] it takes the
    /// bulk lane (a relay cannot see inside envelopes, so size is its only signal), at or
    /// below it the normal queue, exactly as before.
    pub(crate) fn queue_relay_frame(
        &self,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<()>> + use<> {
        let queued = self.try_queue_relay_frame(bytes);
        async move {
            match queued {
                Ok(written) => written.await,
                Err(_) => bail!("protected link closed"),
            }
        }
    }

    /// Queue a relayed frame, or give it back when the link had already closed.
    fn try_queue_relay_frame(
        &self,
        bytes: Vec<u8>,
    ) -> std::result::Result<impl Future<Output = Result<()>> + use<>, Vec<u8>> {
        let bulk = self
            .bulk_tx
            .as_ref()
            .filter(|_| relay_frame_is_bulk(&bytes));
        let bulk_lane = bulk.is_some();
        let sender = bulk.unwrap_or(&self.tx);
        let (ack_tx, ack_rx) = oneshot::channel();
        let full = match sender.try_send(Queued::Frame { bytes, ack: ack_tx }) {
            Ok(()) => false,
            Err(mpsc::error::TrySendError::Full(_)) => true,
            Err(mpsc::error::TrySendError::Closed(Queued::Frame { bytes, .. })) => {
                return Err(bytes);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        };
        let io_timeout = self.io_timeout;
        Ok(async move {
            if full && bulk_lane {
                bail!("protected link bulk send queue is full");
            }
            if full {
                bail!("protected link send queue is full");
            }
            timeout(io_timeout, ack_rx)
                .await
                .context("protected link write timed out")?
                .context("protected link writer task stopped")?
        })
    }

    #[allow(dead_code)] // the relay path (step P4) sends onward frames through here
    pub(crate) async fn send_relay_frame(&self, bytes: Vec<u8>) -> Result<()> {
        self.queue_relay_frame(bytes).await
    }
    /// End the link in good order. Returns when its writer knows, or when the link is over.
    pub(crate) async fn close(&self) {
        let _ = self.tx.send(Queued::Close).await;
    }
}

#[derive(Debug)]
pub(crate) enum DuplexOutcome {
    CleanClose,
    Aborted(anyhow::Error),
}

/// Whether a relayed frame takes the bulk lane: its ENVELOPE over 14 KiB
/// (review of step P2). For a plain envelope frame that is the frame itself;
/// for a discovery hop frame it is the sealed box length, not the (much
/// larger) JSON number-array frame. An envelope of exactly the threshold
/// stays on the normal queue.
pub(crate) fn relay_frame_is_bulk(bytes: &[u8]) -> bool {
    if bytes.len() <= RELAY_BULK_THRESHOLD_BYTES {
        return false;
    }
    if let Ok(pathweft_core::discovery::Frame::Hop { sealed, .. }) =
        serde_json::from_slice::<pathweft_core::discovery::Frame>(bytes)
    {
        return sealed.len() > RELAY_BULK_THRESHOLD_BYTES;
    }
    true
}

/// The extra send lanes of one link, by name (step P4 review: named fields, so
/// the Nearby branch's low lane joins as a field instead of another bare
/// `Option<Receiver>` beside this one). A lane whose senders are all gone
/// means "lane over", never "link closed": the writer drops that lane and
/// carries on with the normal queue.
#[derive(Default)]
pub(crate) struct LaneReceivers {
    pub(crate) bulk: Option<mpsc::Receiver<Queued>>,
    pub(crate) low: Option<mpsc::Receiver<Queued>>,
}

pub(crate) async fn run_duplex_link<S, F>(
    stream: S,
    session: LinkSession,
    mut rx: mpsc::Receiver<Queued>,
    lanes: LaneReceivers,
    write_timeout: Duration,
    mut shutdown: watch::Receiver<bool>,
    on_frame: F,
) -> DuplexOutcome
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    F: Fn(Vec<u8>) -> Pin<Box<dyn Future<Output = ()> + Send>>,
{
    let (mut rd, mut wr) = tokio::io::split(stream);
    let session = Arc::new(Mutex::new(session));

    let reader_session = session.clone();
    let reader_fut = async move {
        loop {
            let mut hdr = [0_u8; RECORD_HEADER_BYTES];
            if let Err(err) = rd.read_exact(&mut hdr).await {
                reader_session.lock().unwrap().abort();
                return Err(anyhow!("protected link closed without CLOSE: {err}"));
            }
            let ct_len = match validate_record_len(hdr) {
                Ok(len) => len,
                Err(err) => {
                    reader_session.lock().unwrap().abort();
                    return Err(anyhow::Error::new(err));
                }
            };
            let mut ct = vec![0_u8; ct_len];
            if let Err(err) = rd.read_exact(&mut ct).await {
                reader_session.lock().unwrap().abort();
                return Err(anyhow!("protected link truncated during record: {err}"));
            }
            let event = {
                let mut guard = reader_session.lock().unwrap();
                guard.open_record(&ct)
            };
            match event {
                Ok(LinkEvent::Data(bytes)) => on_frame(bytes).await,
                Ok(LinkEvent::Rekeyed) => continue,
                Ok(LinkEvent::Closed) => return Ok(DuplexOutcome::CleanClose),
                Err(err) => return Err(anyhow::Error::new(err)),
            }
        }
    };

    let writer_session = session.clone();
    let writer_fut = async move {
        let mut bulk_rx = lanes.bulk;
        let mut low_rx = lanes.low;
        // Half-time rule (design section 4.6): after a bulk frame took `t` to write, the next
        // bulk frame waits another `t`. Normal frames are never paced and are taken first
        // (biased select), including while a bulk wait is running, so a text waits at most
        // for the bulk frame already being written. Order is normal frames, bulk frames,
        // then the Nearby low lane (public frames).
        let mut bulk_ready_at: Option<tokio::time::Instant> = None;
        loop {
            // A handshake can finish after the node began to stop. That link's receiver starts
            // with the final value and never sees a change.
            enum Pick {
                Frame(Queued, bool),
                Again,
                BulkClosed,
                LowClosed,
                Close,
            }
            let bulk_due = bulk_ready_at.is_none_or(|at| at <= tokio::time::Instant::now());
            let pick = if *shutdown.borrow() {
                Pick::Close
            } else {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => Pick::Close,
                    msg = rx.recv() => match msg {
                        Some(frame) => Pick::Frame(frame, false),
                        None => Pick::Close,
                    },
                    msg = async {
                        match bulk_rx.as_mut() {
                            Some(queue) => queue.recv().await,
                            None => std::future::pending().await,
                        }
                    }, if bulk_due => match msg {
                        Some(frame) => Pick::Frame(frame, true),
                        // Every bulk sender is gone: this lane is over, the link is not.
                        None => Pick::BulkClosed,
                    },
                    msg = async {
                        match low_rx.as_mut() {
                            Some(low) => low.recv().await,
                            None => std::future::pending().await,
                        }
                    } => match msg {
                        Some(frame) => Pick::Frame(frame, false),
                        // Every low sender is gone: this lane is over, the link is not.
                        None => Pick::LowClosed,
                    },
                    _ = async {
                        match bulk_ready_at {
                            Some(at) => tokio::time::sleep_until(at).await,
                            None => std::future::pending().await,
                        }
                    }, if !bulk_due => Pick::Again,
                }
            };
            let (next, is_bulk) = match pick {
                Pick::Frame(frame, is_bulk) => (Some(frame), is_bulk),
                // The pacing wait ran out: look again with the bulk lane due.
                Pick::Again => continue,
                Pick::BulkClosed => {
                    bulk_rx = None;
                    continue;
                }
                Pick::LowClosed => {
                    low_rx = None;
                    continue;
                }
                Pick::Close => (None, false),
            };
            let write_started = tokio::time::Instant::now();
            let Some(Queued::Frame { bytes, ack }) = next else {
                let close_wire = {
                    let mut guard = writer_session.lock().unwrap();
                    guard.seal_close().ok()
                };
                if let Some(wire) = close_wire {
                    let _ = timeout(CLOSE_FLUSH_TIMEOUT, async {
                        wr.write_all(&wire).await?;
                        wr.flush().await?;
                        wr.shutdown().await
                    })
                    .await;
                }
                return Ok::<DuplexOutcome, anyhow::Error>(DuplexOutcome::CleanClose);
            };

            let sealed = {
                let mut guard = writer_session.lock().unwrap();
                guard.seal_data(&bytes)
            };
            let records = match sealed {
                Ok(records) => records,
                Err(err) => {
                    let err = anyhow::Error::new(err);
                    let _ = ack.send(Err(anyhow!("{err}")));
                    writer_session.lock().unwrap().abort();
                    return Err(err);
                }
            };

            let written = timeout(write_timeout, async {
                for wire in records {
                    wr.write_all(&wire).await?;
                }
                wr.flush().await
            })
            .await;

            match written {
                Ok(Ok(())) => {
                    if is_bulk {
                        bulk_ready_at = Some(tokio::time::Instant::now() + write_started.elapsed());
                    }
                    let _ = ack.send(Ok(()));
                }
                Ok(Err(err)) => {
                    let msg = format!("protected link write failed: {err}");
                    let _ = ack.send(Err(anyhow!("{msg}")));
                    writer_session.lock().unwrap().abort();
                    return Err(anyhow!("{msg}"));
                }
                Err(_) => {
                    let _ = ack.send(Err(anyhow!("protected link write timed out")));
                    writer_session.lock().unwrap().abort();
                    return Err(anyhow!("protected link write timed out"));
                }
            }
        }
    };

    tokio::select! {
        res = reader_fut => match res {
            Ok(outcome) => outcome,
            Err(err) => DuplexOutcome::Aborted(err),
        },
        res = writer_fut => match res {
            Ok(outcome) => outcome,
            Err(err) => DuplexOutcome::Aborted(err),
        },
    }
}

pub(crate) struct LinkPool {
    identity: Arc<Identity>,
    public_relay: bool,
    /// A node that serves a mailbox proves its identity to pinned clients too.
    serve_mailbox: bool,
    events: EventSink,
    name: String,
    inbound: Budget,
    outbound: Budget,
    adapter: Budget,
    inbound_per_ip: Arc<Mutex<HashMap<IpAddr, usize>>>,
    exempt_loopback: AtomicBool,
    pool: Mutex<HashMap<PoolKey, OutboundHandle>>,
    /// Handles of accepted (inbound) protected TCP links, with the peer IP each
    /// arrived from, so Nearby can queue low frames on the connection the
    /// neighbour itself opened (B4). Several neighbours can share one IP (a
    /// loopback demo), so this is a list, not one handle per IP (item 10).
    inbound_handles: Mutex<Vec<(IpAddr, OutboundHandle)>>,
    /// Every accepted protected-link handle, even when Nearby is off, so pairing replies can
    /// travel back over the link the request arrived on without changing Nearby's handle rule.
    pair_handles: Mutex<Vec<OutboundHandle>>,
    dial_locks: Mutex<HashMap<PoolKey, Arc<tokio::sync::Mutex<()>>>>,
    adapters: Mutex<HashMap<String, OutboundHandle>>,
    next_id: AtomicU64,
    auth_failures: AtomicU64,
    aborted: AtomicU64,
    shutdown_tx: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    state: OnceLock<Weak<State>>,
}

impl LinkPool {
    pub(crate) fn new(
        identity: Arc<Identity>,
        public_relay: bool,
        serve_mailbox: bool,
        events: EventSink,
        name: String,
    ) -> Arc<Self> {
        let (shutdown_tx, _) = watch::channel(false);
        Arc::new(Self {
            identity,
            public_relay,
            serve_mailbox,
            events,
            name,
            inbound: Budget::new(MAX_PENDING_INBOUND_HANDSHAKES, MAX_INBOUND_LINKS),
            outbound: Budget::new(MAX_PENDING_OUTBOUND_HANDSHAKES, MAX_OUTBOUND_LINKS),
            adapter: Budget::new(MAX_PENDING_ADAPTER_HANDSHAKES, MAX_ADAPTER_LINKS),
            inbound_per_ip: Arc::default(),
            exempt_loopback: AtomicBool::new(true),
            pool: Mutex::new(HashMap::new()),
            dial_locks: Mutex::new(HashMap::new()),
            adapters: Mutex::new(HashMap::new()),
            inbound_handles: Mutex::new(Vec::new()),
            pair_handles: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
            auth_failures: AtomicU64::new(0),
            aborted: AtomicU64::new(0),
            shutdown_tx,
            tasks: Mutex::new(Vec::new()),
            state: OnceLock::new(),
        })
    }

    pub(crate) fn bind_state(&self, state: Weak<State>) {
        let _ = self.state.set(state);
    }

    /// Config for links this node accepts: a public relay or a mailbox server proves its
    /// identity to pinned clients.
    pub(crate) fn auth_config_inbound(
        &self,
        expected_peer: Option<PublicKey>,
    ) -> LinkAuthConfig<'_> {
        let proves_identity = self.public_relay || self.serve_mailbox;
        LinkAuthConfig {
            identity: proves_identity.then_some(self.identity.as_ref()),
            public_relay: proves_identity,
            expected_peer,
        }
    }

    /// Config for links this node dials: only a public relay proves its identity; a personal
    /// device with a mailbox stays anonymous on outgoing links.
    pub(crate) fn auth_config_outbound(
        &self,
        expected_peer: Option<PublicKey>,
    ) -> LinkAuthConfig<'_> {
        let proves_identity = self.public_relay;
        LinkAuthConfig {
            identity: proves_identity.then_some(self.identity.as_ref()),
            public_relay: proves_identity,
            expected_peer,
        }
    }

    pub(crate) fn next_link_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn shutdown_receiver(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    pub(crate) fn emit(&self, event: &str, details: serde_json::Value) {
        (self.events)(json!({"node": self.name, "event": event, "details": details}));
    }

    pub(crate) fn record_auth_failure(&self, peer_desc: &str, err: &dyn fmt::Display) {
        self.auth_failures.fetch_add(1, Ordering::Relaxed);
        self.emit(
            "link_auth_failed",
            json!({"peer": peer_desc, "error": format!("{err}")}),
        );
    }

    pub(crate) fn record_aborted(&self, peer_desc: &str, err: &dyn fmt::Display) {
        self.aborted.fetch_add(1, Ordering::Relaxed);
        self.emit(
            "link_aborted",
            json!({"peer": peer_desc, "error": format!("{err}")}),
        );
    }

    pub(crate) fn auth_failures(&self) -> u64 {
        self.auth_failures.load(Ordering::Relaxed)
    }

    pub(crate) fn aborted_count(&self) -> u64 {
        self.aborted.load(Ordering::Relaxed)
    }

    pub(crate) fn tcp_pool_count(&self) -> usize {
        self.pool.lock().unwrap().len()
    }

    pub(crate) fn adapter_count(&self) -> usize {
        self.adapters.lock().unwrap().len()
    }

    pub(crate) fn adapter_live(&self, id: u64) -> bool {
        self.adapters
            .lock()
            .unwrap()
            .values()
            .any(|handle| handle.id == id && !handle.is_closed())
    }

    fn budget(&self, class: LinkClass) -> &Budget {
        match class {
            LinkClass::InboundTcp => &self.inbound,
            LinkClass::OutboundTcp => &self.outbound,
            LinkClass::Adapter => &self.adapter,
        }
    }

    pub(crate) fn try_acquire_handshake(&self, class: LinkClass) -> Result<OwnedSemaphorePermit> {
        self.budget(class)
            .handshakes
            .clone()
            .try_acquire_owned()
            .map_err(|_| anyhow!("too many pending protected handshakes ({class:?})"))
    }

    pub(crate) fn try_acquire_established(&self, class: LinkClass) -> Result<OwnedSemaphorePermit> {
        self.budget(class)
            .established
            .clone()
            .try_acquire_owned()
            .map_err(|_| anyhow!("too many established protected links ({class:?})"))
    }

    pub(crate) fn track_task(&self, handle: JoinHandle<()>) {
        let mut tasks = self.tasks.lock().unwrap();
        tasks.retain(|h| !h.is_finished());
        tasks.push(handle);
    }

    /// Reserves one of the `MAX_INBOUND_LINKS_PER_IP` held inbound links for `ip`. `Ok(None)`
    /// means the address is exempt (loopback) and nothing is counted.
    pub(crate) fn try_acquire_inbound_ip(&self, ip: IpAddr) -> Result<Option<InboundIpSlot>> {
        if ip.is_loopback() && self.exempt_loopback.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let mut counts = self.inbound_per_ip.lock().unwrap();
        let count = counts.entry(ip).or_insert(0);
        if *count >= MAX_INBOUND_LINKS_PER_IP {
            bail!("too many held inbound protected links from {ip}");
        }
        *count += 1;
        Ok(Some(InboundIpSlot {
            counts: self.inbound_per_ip.clone(),
            ip,
        }))
    }

    /// Tests only: count loopback peers against the per-address cap (every test peer is 127.0.0.1).
    #[cfg(test)]
    pub(crate) fn set_exempt_loopback_for_test(&self, exempt: bool) {
        self.exempt_loopback.store(exempt, Ordering::Relaxed);
    }

    fn dial_lock(&self, key: PoolKey) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.dial_locks.lock().unwrap();
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        locks
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Tests only: hold the dial lock of `addr`, as a dial that takes a long time would.
    #[cfg(test)]
    pub(crate) async fn hold_dial_lock_for_test(
        &self,
        addr: SocketAddr,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        self.dial_lock(PoolKey {
            addr,
            expected_peer: None,
        })
        .lock_owned()
        .await
    }

    /// Tests only: forget the pooled link to `addr` (it stays open; the pool just no longer
    /// returns it), so the next dial goes through the dial lock.
    #[cfg(test)]
    pub(crate) fn forget_pooled_for_test(&self, addr: SocketAddr) {
        self.pool.lock().unwrap().remove(&PoolKey {
            addr,
            expected_peer: None,
        });
    }

    pub(crate) fn has_live_adapter(&self, slot: &str) -> bool {
        let mut guard = self.adapters.lock().unwrap();
        if let Some(handle) = guard.get(slot) {
            if !handle.is_closed() {
                return true;
            }
            guard.remove(slot);
        }
        false
    }

    pub(crate) fn bind_adapter(&self, slot: String, handle: OutboundHandle) -> Result<()> {
        let mut guard = self.adapters.lock().unwrap();
        if let Some(existing) = guard.get(&slot)
            && !existing.is_closed()
        {
            bail!("adapter slot `{slot}` is already active");
        }
        guard.insert(slot, handle);
        Ok(())
    }

    pub(crate) fn unbind_adapter(&self, slot: &str, id: u64) {
        let mut guard = self.adapters.lock().unwrap();
        if guard.get(slot).is_some_and(|h| h.id == id) {
            guard.remove(slot);
        }
    }

    pub(crate) fn direct_contacts_by_link(&self) -> HashMap<LinkId, NodeId> {
        self.adapters
            .lock()
            .unwrap()
            .values()
            .filter(|handle| !handle.is_closed())
            .filter_map(|handle| {
                let context = handle.context();
                Some((
                    context.discovery_link()?,
                    context.direct_contact()?.node_id(),
                ))
            })
            .collect()
    }

    /// True when any live protected link (adapter, outbound pool, or inbound) has proven `peer`.
    pub(crate) fn has_direct_contact(&self, peer: NodeId) -> bool {
        let matches = |handle: &OutboundHandle| {
            !handle.is_closed()
                && handle
                    .context()
                    .direct_contact()
                    .is_some_and(|key| key.node_id() == peer)
        };
        self.adapters.lock().unwrap().values().any(matches)
            || self.pool.lock().unwrap().values().any(matches)
            || self
                .inbound_handles
                .lock()
                .unwrap()
                .iter()
                .any(|(_, handle)| matches(handle))
    }

    pub(crate) fn group_adapter(&self, peer: NodeId) -> Option<(SocketAddr, OutboundHandle)> {
        self.adapters
            .lock()
            .unwrap()
            .iter()
            .find_map(|(slot, handle)| {
                if handle.is_closed() || handle.context().direct_contact()?.node_id() != peer {
                    return None;
                }
                Some((slot.parse().ok()?, handle.clone()))
            })
    }

    pub(crate) fn lookup_adapter(
        &self,
        slot: &str,
        expected_peer: Option<PublicKey>,
    ) -> Result<Option<OutboundHandle>, HandshakeError> {
        let handle = {
            let mut guard = self.adapters.lock().unwrap();
            match guard.get(slot) {
                Some(h) if !h.is_closed() => h.clone(),
                Some(_) => {
                    guard.remove(slot);
                    return Ok(None);
                }
                None => return Ok(None),
            }
        };
        if let Some(expected) = expected_peer
            && handle.peer_identity() != Some(expected)
        {
            self.record_auth_failure(slot, &LinkError::PeerMismatch);
            return Err(HandshakeError::Protocol(LinkError::PeerMismatch));
        }
        Ok(Some(handle))
    }

    /// A link to `addr` that is already open, or `None`. It never dials. Used where a new
    /// connection must not be made, such as the one-time removal notice of a group-only member.
    pub(crate) fn live_hop(&self, addr: SocketAddr) -> Option<OutboundHandle> {
        if let Ok(Some(adapter)) = self.lookup_adapter(&addr.to_string(), None) {
            return Some(adapter);
        }
        self.live_tcp(addr, None)
    }

    /// End the pooled link to `addr` that was dialled without an expected peer, in good order,
    /// because its neighbour left (E-18). The next send to `addr` dials again.
    pub(crate) fn close_tcp(&self, addr: SocketAddr) {
        let key = PoolKey {
            addr,
            expected_peer: None,
        };
        let removed = self.pool.lock().unwrap().remove(&key);
        if let Some(handle) = removed {
            tokio::spawn(async move { handle.close().await });
        }
    }

    pub(crate) fn live_tcp(
        &self,
        addr: SocketAddr,
        expected_peer: Option<PublicKey>,
    ) -> Option<OutboundHandle> {
        let key = PoolKey {
            addr,
            expected_peer,
        };
        self.pool
            .lock()
            .unwrap()
            .get(&key)
            .filter(|handle| !handle.is_closed())
            .cloned()
    }

    pub(crate) fn register_inbound(&self, ip: IpAddr, handle: OutboundHandle) {
        self.inbound_handles.lock().unwrap().push((ip, handle));
    }

    pub(crate) fn inbound_tcp(&self, ip: IpAddr) -> Option<OutboundHandle> {
        self.inbound_handles
            .lock()
            .unwrap()
            .iter()
            .find(|(held_ip, handle)| *held_ip == ip && !handle.is_closed())
            .map(|(_, handle)| handle.clone())
    }

    pub(crate) fn register_pair_handle(&self, handle: OutboundHandle) {
        let mut held = self.pair_handles.lock().unwrap();
        held.retain(|held| !held.is_closed());
        held.push(handle);
    }

    pub(crate) fn unregister_inbound(&self, id: u64) {
        self.inbound_handles
            .lock()
            .unwrap()
            .retain(|(_, handle)| handle.id() != id);
        self.pair_handles
            .lock()
            .unwrap()
            .retain(|handle| handle.id() != id);
    }

    /// The live handle of the exact protected link `ctx` belongs to (pairing replies).
    pub(crate) fn reply_handle(&self, ctx: &LinkContext) -> Option<OutboundHandle> {
        let binding = ctx.binding().as_bytes();
        let matches = |handle: &OutboundHandle| {
            !handle.is_closed() && handle.context().binding().as_bytes() == binding
        };
        if let Some(handle) = self
            .pool
            .lock()
            .unwrap()
            .values()
            .find(|handle| matches(handle))
            .cloned()
        {
            return Some(handle);
        }
        if let Some(handle) = self
            .adapters
            .lock()
            .unwrap()
            .values()
            .find(|handle| matches(handle))
            .cloned()
        {
            return Some(handle);
        }
        if let Some(handle) = self
            .inbound_handles
            .lock()
            .unwrap()
            .iter()
            .find(|(_, handle)| matches(handle))
            .map(|(_, handle)| handle.clone())
        {
            return Some(handle);
        }
        let mut pair = self.pair_handles.lock().unwrap();
        pair.retain(|handle| !handle.is_closed());
        pair.iter().find(|handle| matches(handle)).cloned()
    }

    pub(crate) async fn ensure_hop(
        self: &Arc<Self>,
        addr: SocketAddr,
        expected_peer: Option<PublicKey>,
    ) -> std::result::Result<OutboundHandle, HandshakeError> {
        self.ensure_hop_if(addr, expected_peer, &|| true).await
    }

    /// `ensure_hop`, but a NEW connection is opened only if `allow` still says yes at the last
    /// moment: after the wait for the pool's dial lock (another dial of the same address may have
    /// held it for a while) and right before the connect. A caller whose permission can end in
    /// the meantime (a route cleared, a member blocked or removed) passes its check here, so a
    /// queued dial cannot connect after the revocation. An open link is returned as it is.
    pub(crate) async fn ensure_hop_if(
        self: &Arc<Self>,
        addr: SocketAddr,
        expected_peer: Option<PublicKey>,
        allow: &(dyn Fn() -> bool + Send + Sync),
    ) -> std::result::Result<OutboundHandle, HandshakeError> {
        let slot = addr.to_string();
        if let Some(adapter) = self.lookup_adapter(&slot, expected_peer)? {
            return Ok(adapter);
        }
        self.ensure_tcp_if(
            PoolKey {
                addr,
                expected_peer,
            },
            allow,
            |_| {},
            false,
            None,
        )
        .await
    }

    pub(crate) async fn send_hop(
        self: &Arc<Self>,
        addr: SocketAddr,
        expected_peer: Option<PublicKey>,
        bytes: Vec<u8>,
    ) -> Result<()> {
        let slot = addr.to_string();
        if let Some(adapter) = self.lookup_adapter(&slot, expected_peer)? {
            return adapter.send_relay_frame(bytes).await;
        }
        let key = PoolKey {
            addr,
            expected_peer,
        };
        let handle = self.ensure_tcp(key).await?;
        // Relayed frames over the bulk threshold take the bulk lane here, so a piece
        // crossing a relaying phone paces itself (design section 4.6).
        match handle.try_queue_relay_frame(bytes) {
            Ok(written) => written.await,
            Err(bytes) => {
                // Handle closed before any byte was queued; remove the stale entry and redial once.
                {
                    let mut pool = self.pool.lock().unwrap();
                    if pool.get(&key).is_some_and(|h| h.id == handle.id) {
                        pool.remove(&key);
                    }
                }
                let fresh = self.ensure_tcp(key).await?;
                fresh.send_relay_frame(bytes).await
            }
        }
    }

    pub(crate) async fn ensure_tcp(
        self: &Arc<Self>,
        key: PoolKey,
    ) -> std::result::Result<OutboundHandle, HandshakeError> {
        self.ensure_tcp_if(key, &|| true, |_| {}, false, None).await
    }

    /// Reports the result only when a socket dial or handshake was actually attempted.
    pub(crate) async fn ensure_lan(
        self: &Arc<Self>,
        key: PoolKey,
        allow: &(dyn Fn() -> bool + Send + Sync),
        report: impl FnOnce(DialReport) + Send,
        on_error_end: Option<Box<dyn FnOnce() + Send>>,
    ) -> std::result::Result<OutboundHandle, HandshakeError> {
        self.ensure_tcp_if(key, allow, report, true, on_error_end)
            .await
    }

    async fn ensure_tcp_if(
        self: &Arc<Self>,
        key: PoolKey,
        allow: &(dyn Fn() -> bool + Send + Sync),
        report: impl FnOnce(DialReport) + Send,
        lan: bool,
        on_error_end: Option<Box<dyn FnOnce() + Send>>,
    ) -> std::result::Result<OutboundHandle, HandshakeError> {
        if self.is_shutting_down() {
            return Err(HandshakeError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "node shutting down",
            )));
        }
        {
            let mut pool = self.pool.lock().unwrap();
            if let Some(existing) = pool.get(&key) {
                if !existing.is_closed() {
                    return Ok(existing.clone());
                }
                pool.remove(&key);
            }
        }

        let lock = self.dial_lock(key);
        let _dial_guard = lock.lock().await;

        {
            let mut pool = self.pool.lock().unwrap();
            if let Some(existing) = pool.get(&key) {
                if !existing.is_closed() {
                    return Ok(existing.clone());
                }
                pool.remove(&key);
            }
        }

        if self.is_shutting_down() {
            return Err(HandshakeError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "node shutting down",
            )));
        }
        // The wait for the dial lock may have been long: ask again, with the lock held and
        // nothing opened yet.
        if !allow() {
            return Err(HandshakeError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "the link is no longer wanted",
            )));
        }

        let hs_permit = self
            .try_acquire_handshake(LinkClass::OutboundTcp)
            .map_err(|e| HandshakeError::Io(std::io::Error::other(e.to_string())))?;
        let est_permit = self
            .try_acquire_established(LinkClass::OutboundTcp)
            .map_err(|e| HandshakeError::Io(std::io::Error::other(e.to_string())))?;

        let stream_res = timeout(TCP_HANDSHAKE_TIMEOUT, async {
            let stream = TcpStream::connect(key.addr).await?;
            if lan {
                crate::node::lan::set_lan_user_timeout(&stream);
            }
            ProtectedStream::connect_initiator(stream, self.auth_config_outbound(key.expected_peer))
                .await
        })
        .await;
        drop(hs_permit);
        let dial_report = match &stream_res {
            Ok(Ok(_)) => DialReport::Completed,
            Ok(Err(HandshakeError::Io(err)))
                if err.kind() == std::io::ErrorKind::ConnectionRefused =>
            {
                DialReport::Refused
            }
            _ => DialReport::Failed,
        };
        report(dial_report);

        let protected = match stream_res {
            Ok(Ok(p)) => p,
            Ok(Err(err)) => {
                if err.is_auth_failure() {
                    self.record_auth_failure(&key.addr.to_string(), &err);
                }
                return Err(err);
            }
            Err(_) => {
                return Err(HandshakeError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "protected TCP handshake timed out",
                )));
            }
        };

        let peer_identity = protected.peer_identity();
        let context = protected.context();
        if let Some(state) = self.state.get().and_then(Weak::upgrade) {
            state.register_link(&context);
        }
        let (stream, session) = protected.into_parts();
        let (tx, rx) = mpsc::channel(LINK_SEND_QUEUE);
        let (bulk_tx, bulk_rx) = mpsc::channel(LINK_BULK_SEND_QUEUE);
        let (low_tx, low_rx) = mpsc::channel(LINK_LOW_SEND_QUEUE);
        let id = self.next_link_id();
        let handle = OutboundHandle::new_with_all_lanes(
            id,
            peer_identity,
            tx,
            bulk_tx,
            low_tx,
            TCP_HANDSHAKE_TIMEOUT,
            context.clone(),
        );
        {
            let mut pool = self.pool.lock().unwrap();
            pool.insert(key, handle.clone());
        }

        let pool_arc = self.clone();
        let shutdown = self.shutdown_receiver();
        let state_weak = self.state.get().cloned().unwrap_or_default();
        let state_on_end = state_weak.clone();
        let peer_desc = key.addr.to_string();
        let task = tokio::spawn(async move {
            let _permit = est_permit;
            let outcome = run_duplex_link(
                stream,
                session,
                rx,
                LaneReceivers {
                    bulk: Some(bulk_rx),
                    low: Some(low_rx),
                },
                TCP_HANDSHAKE_TIMEOUT,
                shutdown,
                move |frame| {
                    let state_weak = state_weak.clone();
                    let context = context.clone();
                    Box::pin(async move {
                        if let Some(state) = state_weak.upgrade()
                            && let Err(err) = state
                                .dispatch_network_frame_from(
                                    &frame,
                                    Some(&context),
                                    Some(crate::node::DiscoveryTcpArrival::Dialled(key.addr)),
                                )
                                .await
                        {
                            state.record_rejected(&err);
                        }
                    })
                },
            )
            .await;
            {
                let mut pool = pool_arc.pool.lock().unwrap();
                if pool.get(&key).is_some_and(|h| h.id == id) {
                    pool.remove(&key);
                }
            }
            if let DuplexOutcome::Aborted(err) = outcome
                && !pool_arc.is_shutting_down()
            {
                drop(state_on_end);
                if let Some(on_error_end) = on_error_end {
                    on_error_end();
                }
                pool_arc.record_aborted(&peer_desc, &err);
            }
        });
        self.track_task(task);
        Ok(handle)
    }

    pub(crate) async fn shutdown(&self) {
        // `send` would drop the value when no link is open at this moment.
        self.shutdown_tx.send_replace(true);
        self.pool.lock().unwrap().clear();
        self.adapters.lock().unwrap().clear();
        let tasks = {
            let mut guard = self.tasks.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        for mut task in tasks {
            let waited = timeout(CLOSE_FLUSH_TIMEOUT + Duration::from_millis(250), &mut task).await;
            if waited.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

#[cfg(test)]
#[path = "protected_tests.rs"]
mod protected_tests;
