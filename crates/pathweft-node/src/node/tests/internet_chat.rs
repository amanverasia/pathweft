use super::*;
use crate::internet::{
    core_adapter::PeerRoute,
    journal::{FinishGate, Store},
    publisher::{MessageStatus, Target},
    relay_session::PublishLimits,
    service::{
        InternetService, RouteSource, StaticRoutes,
        chat_relay::{Mock, settings},
    },
    transport_store::TransportStore,
};
use pathweft_core::internet::keys::{Purpose, TransportMasterSecret};
use std::sync::atomic::AtomicU64;

pub(super) fn now() -> u64 {
    outbox::now_ms().unwrap() / 1000
}
pub(super) fn services(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    clock: fn() -> u64,
) -> (InternetService, InternetService) {
    services_at(a, b, relays, clock, 1)
}
pub(super) fn services_at(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    clock: fn() -> u64,
    version: u64,
) -> (InternetService, InternetService) {
    services_with_delay(a, b, relays, clock, version, 0)
}
fn services_with_delay(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    clock: fn() -> u64,
    version: u64,
    delay: u64,
) -> (InternetService, InternetService) {
    services_full(a, b, relays, clock, version, delay, None)
}
/// As `services_at`, but the routes carry a real `TransportStore` with the D-87
/// `internet_groups` setting set to `internet_groups`. The lab's static routes have no store, so
/// there the setting always reads as on.
pub(super) fn services_with_groups(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    clock: fn() -> u64,
    internet_groups: bool,
) -> (InternetService, InternetService) {
    services_full(a, b, relays, clock, 1, 0, Some(internet_groups))
}
/// Static lab routes that also report a `TransportStore`, so a test can drive the D-87 setting
/// exactly as a deployment does without building a full authorization store.
struct StaticWithStore {
    inner: StaticRoutes,
    store: TransportStore,
    groups: bool,
}
impl RouteSource for StaticWithStore {
    fn group_support(&self, peer: NodeId, now: u64) -> bool {
        self.groups && self.inner.group_support(peer, now)
    }
    fn internet_groups(&self) -> bool {
        self.groups
    }
    fn peer_lacks_groups(&self, peer: NodeId, now: u64) -> bool {
        self.inner.peer_lacks_groups(peer, now)
    }
    fn group_delay(&self) -> u64 {
        self.inner.group_delay()
    }
    fn version(&self) -> u64 {
        self.inner.version()
    }
    fn routes(&self) -> Vec<PeerRoute> {
        self.inner.routes()
    }
    fn relays_for(&self, peer: NodeId) -> Option<Target> {
        self.inner.relays_for(peer)
    }
    fn store(&self) -> Option<TransportStore> {
        Some(self.store.clone())
    }
}
fn services_full(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    clock: fn() -> u64,
    version: u64,
    delay: u64,
    groups: Option<bool>,
) -> (InternetService, InternetService) {
    let derive = |a: &Peer, b: &Peer| {
        TransportMasterSecret::generate()
            .derive(a.id, Purpose::Pairwise(b.id), 1)
            .unwrap()
    };
    let (ak, ap) = derive(a, b);
    let (bk, bp) = derive(b, a);
    let service = |owner: &Peer, peer: &Peer, secret: zeroize::Zeroizing<[u8; 32]>, remote| {
        let routes = StaticRoutes {
            version,
            group_copies: version == 1,
            delay,
            pairs: vec![(
                PeerRoute {
                    receiving_secret: secret.clone(),
                    sender_transport_key: remote,
                    sender_public_key: peer.key,
                },
                Target {
                    recipient: remote,
                    signer: secret,
                    relays: relays.iter().map(Mock::url).collect(),
                },
            )],
        };
        let routes: Arc<dyn RouteSource> = match groups {
            None => Arc::new(routes),
            Some(on) => Arc::new(StaticWithStore {
                inner: routes,
                store: TransportStore::new(
                    &owner.dir.0.join("internet"),
                    owner.node().internet_state().internet_identity(),
                )
                .with_internet_groups(on),
                groups: on,
            }),
        };
        InternetService::new(
            owner.node(),
            Store::new(&owner.dir.0, *owner.id.as_bytes()),
            routes,
            clock,
        )
    };
    (service(a, b, ak, bp), service(b, a, bk, ap))
}
async fn peers() -> (Peer, Peer) {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    a.start(&[&b], &[]).await;
    b.start(&[&a], &[]).await;
    (a, b)
}
pub(super) async fn wait_for(check: impl Fn() -> bool) {
    timeout(Duration::from_secs(12), async {
        while !check() {
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
}
fn bubbles(peer: &Peer) -> usize {
    peer.node()
        .state
        .inbox
        .lock()
        .unwrap()
        .personal_index()
        .unwrap()
        .count()
}

#[tokio::test]
async fn two_relays_one_bubble_and_only_personal_receipt_delivers() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await, Mock::new().await];
    let (mut sender, mut receiver) = services(&a, &b, &relays, now);
    let id = queue_text(a.node(), b.id).await;
    assert!(!sender.status().enabled);
    assert!(sender.sync().await.is_err());
    assert!(
        relays
            .iter()
            .all(|r| r.connections.load(Ordering::Relaxed) == 0)
    );
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert_eq!(
        sender.status().messages[&id],
        MessageStatus::WaitingForRecipient
    );
    assert_ne!(owner_state(a.node(), id), "delivered");
    assert_ne!(
        relays[0].events.lock().unwrap()[0]["id"],
        relays[1].events.lock().unwrap()[0]["id"]
    );
    receiver
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| owner_state(a.node(), id) == "delivered").await;
    sender.sync().await.unwrap();
    assert_eq!(sender.status().messages[&id], MessageStatus::Delivered);
    assert_eq!(bubbles(&b), 1);
    receiver.stop().await;
    sender.stop().await;
}

#[tokio::test]
async fn the_same_message_from_two_relays_keeps_both_readers_connected() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await, Mock::new().await];
    let (mut sender, mut receiver) = services(&a, &b, &relays, now);
    queue_text(a.node(), b.id).await;
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    wait_for(|| relays.iter().all(|r| !r.events.lock().unwrap().is_empty())).await;
    sender.stop().await;
    wait_for(|| relays.iter().all(|r| r.active.load(Ordering::Relaxed) == 0)).await;
    // Cumulative baseline before the receiver starts: the sender's own
    // closed reader socket is already in `connections - publish_connections`.
    let settled: Vec<(usize, usize)> = relays
        .iter()
        .map(|r| {
            (
                r.connections.load(Ordering::Relaxed),
                r.publish_connections.load(Ordering::Relaxed),
            )
        })
        .collect();

    // Hold the first dispatch after its claim. The other relay's reader for the
    // same message then has to wait instead of dropping its connection.
    let probe = Store::new(&b.dir.0, *b.id.as_bytes());
    let gate = FinishGate::new();
    probe.install_finish_gate(gate.clone());
    receiver
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    timeout(Duration::from_secs(12), gate.entered.acquire())
        .await
        .expect("a dispatch reached the gate")
        .unwrap()
        .forget();
    wait_for(|| probe.claim_waiters() >= 1).await;
    gate.release.add_permits(2);
    wait_for(|| bubbles(&b) == 1).await;
    // The receipt publish has landed; each relay keeps exactly its one
    // reader. Cumulative counters only: a publishing socket counts as
    // publishing once it has sent an EVENT, so a just-connecting one looks
    // like a second reader in the active counts. Settled means exactly one
    // new reader socket over the baseline and the receipt publish counted;
    // a reader that dropped and redialled makes the reader count one more
    // for good.
    let reader_count = |r: &Mock, (connections, publish): &(usize, usize)| {
        (
            r.connections
                .load(Ordering::Relaxed)
                .saturating_sub(r.publish_connections.load(Ordering::Relaxed))
                == connections - publish + 1,
            r.publish_connections.load(Ordering::Relaxed) == publish + 1,
        )
    };
    wait_for(|| {
        relays
            .iter()
            .zip(&settled)
            .all(|(r, base)| reader_count(r, base) == (true, true))
    })
    .await;
    // A moment later the reader is still the one new connection: it neither
    // errored nor redialled.
    sleep(Duration::from_millis(100)).await;
    for (i, (relay, base)) in relays.iter().zip(&settled).enumerate() {
        assert_eq!(
            reader_count(relay, base),
            (true, true),
            "relay {i} reader reconnected"
        );
    }
    receiver.stop().await;
}

#[tokio::test]
async fn event_accepted_before_auth_ok_is_not_sent_again() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    // The relay challenges on connect but accepts the event before it answers the AUTH.
    relays[0].login.store(1, Ordering::Relaxed);
    let (mut sender, _) = services(&a, &b, &relays, now);
    let id = queue_text(a.node(), b.id).await;
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert_eq!(
        sender.status().messages[&id],
        MessageStatus::WaitingForRecipient
    );
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 1);
    assert_eq!(relays[0].events.lock().unwrap().len(), 1);
    // An accepted copy is not due again.
    sender.sync().await.unwrap();
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 1);
    sender.stop().await;
}

#[tokio::test]
async fn a_message_arrives_through_a_relay_that_hides_events_until_login() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    relays[0].login.store(4, Ordering::Relaxed);
    let (mut sender, mut receiver) = services(&a, &b, &relays, now);
    let response = a
        .node()
        .request(Request::Queue {
            reply: None,
            channel: None,
            to: b.id,
            message: "hidden".into(),
            ttl_ms: 12_000_000,
        })
        .await;
    assert!(response.ok);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    receiver
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    let before = relays[0].connections.load(Ordering::Relaxed);
    receiver.sync().await.unwrap();
    wait_for(|| bubbles(&b) == 1).await;
    // One catch-up connection and at most one for the receipt it sends back.
    let after = relays[0].connections.load(Ordering::Relaxed);
    assert!(after - before <= 2, "{} new connections", after - before);
    sender.stop().await;
    receiver.stop().await;
}

#[tokio::test]
async fn a_refused_read_handshake_waits_the_short_pause_not_thirty_seconds() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, mut receiver) = services(&a, &b, &relays, now);
    queue_text(a.node(), b.id).await;
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert_eq!(relays[0].events.lock().unwrap().len(), 1);
    // Stop the sender so every later dial on this relay belongs to the reader.
    sender.stop().await;
    // The reader's first handshake is refused once, then accepted.
    {
        let mut h = relays[0].handshake.lock().unwrap();
        h.remaining = 1;
        h.status = 429;
    }
    let dials = relays[0].connections.load(Ordering::Relaxed);
    let started = std::time::Instant::now();
    receiver
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    // 25 s is still under the old 30 s minimum retry, and leaves room above
    // the 10 s longest first pause on a busy machine.
    timeout(Duration::from_secs(25), async {
        while bubbles(&b) == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a refused read retried after the short pause, not 30 s");
    assert!(started.elapsed() < Duration::from_secs(28));
    // The one refusal was really used, and the first new dial was refused, so
    // a second one had to follow it.
    assert_eq!(relays[0].handshake.lock().unwrap().remaining, 0);
    assert!(relays[0].connections.load(Ordering::Relaxed) - dials >= 2);
    receiver.stop().await;
}

#[tokio::test]
async fn authorization_change_keeps_replica_timers() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    let relays = [Mock::new().await, Mock::new().await];
    relays[1].refusals.store(1, Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);
    let (mut sender, _) = services_at(&a, &b, &relays, clock, 1);
    queue_text(a.node(), b.id).await;
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    sender.stop().await;
    relays[1].refusals.store(0, Ordering::Relaxed);
    // A new invite, contact or expiry bumps the route version, not the
    // worker generation: accepted replicas are not republished and the
    // refused one keeps its backoff.
    let (mut sender, _) = services_at(&a, &b, &relays, clock, 2);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 1);
    assert_eq!(relays[1].attempts.load(Ordering::Relaxed), 1);
    CLOCK.fetch_add(37, Ordering::Relaxed);
    sender.sync().await.unwrap();
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 1);
    assert_eq!(relays[1].attempts.load(Ordering::Relaxed), 2);
    sender.stop().await;
}

struct Flaky(StaticRoutes, std::sync::atomic::AtomicBool);
impl crate::internet::service::RouteSource for Flaky {
    fn routes(&self) -> Vec<PeerRoute> {
        self.0.routes()
    }
    fn version(&self) -> u64 {
        self.0.version()
    }
    fn relays_for(&self, peer: NodeId) -> Option<Target> {
        self.0.relays_for(peer)
    }
    fn refresh(&self, _now: u64) -> crate::internet::service::BoxFuture<'_, anyhow::Result<()>> {
        let fail = self.1.swap(false, Ordering::Relaxed);
        Box::pin(async move {
            anyhow::ensure!(!fail, "store unavailable");
            Ok(())
        })
    }
}

#[tokio::test]
async fn maintain_retries_a_failed_enable_until_stopped() {
    let (a, _b) = peers().await;
    let relays = [Mock::new().await];
    let routes = Arc::new(Flaky(
        StaticRoutes::default(),
        std::sync::atomic::AtomicBool::new(true),
    ));
    let mut service = InternetService::new(
        a.node(),
        Store::new(&a.dir.0, *a.id.as_bytes()),
        routes.clone(),
        now,
    );
    assert!(
        service
            .enable(settings(&relays, Default::default()))
            .await
            .is_err()
    );
    assert!(!service.status().enabled);
    assert!(service.maintain().await.unwrap());
    assert!(service.status().enabled);
    assert!(!service.maintain().await.unwrap());
    routes.1.store(true, Ordering::Relaxed);
    service.stop().await;
    assert!(!service.maintain().await.unwrap());
    assert!(!service.status().enabled);
}

#[tokio::test]
async fn partial_retry_survives_restart_and_expiry() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    let relays = [Mock::new().await, Mock::new().await];
    relays[1].refusals.store(1, Ordering::Relaxed);
    let (mut sender, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    let id = queue_text(a.node(), b.id).await;
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    sender.stop().await;
    relays[1].refusals.store(0, Ordering::Relaxed);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert_eq!(
        sender.status().messages[&id],
        MessageStatus::WaitingForRecipient
    );
    assert_eq!(relays[1].attempts.load(Ordering::Relaxed), 1);
    CLOCK.fetch_add(37, Ordering::Relaxed);
    sender.sync().await.unwrap();
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 1);
    assert_eq!(relays[1].attempts.load(Ordering::Relaxed), 2);
    CLOCK.fetch_add(3600, Ordering::Relaxed);
    sender.sync().await.unwrap();
    assert!(!sender.status().messages.contains_key(&id));
    sender.stop().await;
}

#[tokio::test]
async fn size_and_permanent_refusal_are_suppressed() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, now);
    let id = queue_text(a.node(), b.id).await;
    sender
        .enable(settings(
            &relays,
            PublishLimits {
                command: Some(64),
                content: Some(32),
            },
        ))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert_eq!(sender.status().messages[&id], MessageStatus::SizeFailure);
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 0);
    relays[0].refusals.store(2, Ordering::Relaxed);
    let mut next = settings(&relays, Default::default());
    next.generation = 2;
    sender.enable(next).await.unwrap();
    sender.sync().await.unwrap();
    sender.sync().await.unwrap();
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 1);
    assert_eq!(
        sender.status().messages[&id],
        MessageStatus::NoRelayAvailable
    );
    sender.stop().await;
}

#[tokio::test]
async fn endpoint_rejects_transit_blocked_and_unknown_requests() {
    let (a, b) = peers().await;
    let c = Peer::new("c");
    let state = &b.node().state;
    let send = |key, body| a.node().state.identity.seal(key, body).unwrap();
    let text = || Payload::Text {
        reply: None,
        text: "trap".into(),
    };
    assert!(
        state
            .receive_internet(send(c.key, text()))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        state
            .receive_internet(send(
                b.key,
                Payload::ReceiptRequest {
                    message_id: Uuid::new_v4()
                }
            ))
            .await
            .unwrap()
            .is_empty()
    );
    state.contact_block(a.id).await.unwrap();
    assert!(
        state
            .receive_internet(send(b.key, text()))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(bubbles(&b), 0);
}

#[tokio::test]
async fn local_winner_and_cancelled_rows_never_publish() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start(&[&b], &[]).await;
    b.start_direct(&[&a], false).await;
    let relays = [Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, now);
    let id = queue_text(a.node(), b.id).await;
    let packet = a.node().state.internet_rows()[0].packet.clone();
    b.node().state.received(packet.clone()).await.unwrap();
    let replies = b.node().state.receive_internet(packet).await.unwrap();
    assert_eq!(bubbles(&b), 1);
    let receipt = b
        .node()
        .state
        .identity
        .seal(a.key, Payload::Receipt { message_id: id })
        .unwrap();
    a.node().state.received(receipt).await.unwrap();
    for (late, _, _) in replies {
        a.node().state.receive_internet(late).await.unwrap();
    }
    let cancelled = queue_text(a.node(), b.id).await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .cancel(cancelled)
        .unwrap();
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert_eq!(sender.status().messages[&id], MessageStatus::Delivered);
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 0);
    sender.stop().await;
}

#[tokio::test]
async fn lost_receipt_query_recovers_after_thirty_minutes() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, mut receiver) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    let response = a
        .node()
        .request(Request::Queue {
            reply: None,
            channel: None,
            to: b.id,
            message: "query".into(),
            ttl_ms: 12_000_000,
        })
        .await;
    let id = response.result.unwrap()["message_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    relays[0].refusals.store(3, Ordering::Relaxed);
    receiver
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| relays[0].attempts.load(Ordering::Relaxed) >= 2).await;
    receiver.sync().await.unwrap();
    assert_eq!(bubbles(&b), 1);
    assert_ne!(owner_state(a.node(), id), "delivered");
    relays[0].refusals.store(0, Ordering::Relaxed);
    CLOCK.fetch_add(1801, Ordering::Relaxed);
    sender.sync().await.unwrap();
    wait_for(|| owner_state(a.node(), id) == "delivered").await;
    assert_eq!(bubbles(&b), 1);
    sender.stop().await;
    receiver.stop().await;
}

#[tokio::test]
async fn secure_recovery_and_reset_use_the_same_session() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start_custom(vec![b.key], vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    let relays = [Mock::new().await];
    let (mut sender, mut receiver) = services(&a, &b, &relays, now);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    receiver
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| {
        a.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
            && b.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    let mut count = 0;
    for point in [
        CrashPoint::BeforeInboxSave,
        CrashPoint::AfterInboxSave,
        CrashPoint::BeforeReceipt,
        CrashPoint::AfterReceiptStore,
    ] {
        *b.node().state.crash.lock().unwrap() = Some(point);
        let id = queue_text(a.node(), b.id).await;
        wait_for(|| b.node().state.crash.lock().unwrap().is_none()).await;
        receiver.stop().await;
        receiver
            .enable(settings(&relays, Default::default()))
            .await
            .unwrap();
        wait_for(|| owner_state(a.node(), id) == "delivered").await;
        count += 1;
        assert_eq!(bubbles(&b), count);
    }
    // Even an authenticated Secure wrapper cannot smuggle an app message
    // into the endpoint or consume a receive key.
    let prepared = a
        .node()
        .state
        .prepare_text(
            b.id,
            b.key,
            Payload::AppText {
                channel: "org.example.chat".parse().unwrap(),
                text: "excluded".into(),
            },
            &Destination::Direct,
        )
        .await
        .unwrap();
    assert!(prepared.inner.is_some());
    let before = sessions_snapshot(&b);
    assert!(
        b.node()
            .state
            .receive_internet(prepared.packet)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(before == sessions_snapshot(&b));
    let entry = a
        .node()
        .state
        .internet_rows()
        .into_iter()
        .find(|row| row.has_secure_inner())
        .unwrap();
    let (header, _) = a
        .node()
        .state
        .identity
        .open_sent(b.key, &entry.packet)
        .unwrap()
        .decode_secure()
        .unwrap();
    b.node()
        .state
        .send_reset(
            a.key,
            a.id,
            header.ratchet_pub,
            UndecryptableReason::NoSession,
        )
        .await;
    wait_for(|| !a.events_named("session_lost").is_empty()).await;
    sender.stop().await;
    receiver.stop().await;
}

#[tokio::test]
async fn control_fanout_uses_only_approved_relays() {
    use crate::internet::publisher::Control;
    use pathweft_core::internet::{nip59, records::Body};
    let (a, b) = peers().await;
    let relays = [Mock::new().await, Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, now);
    let (secret, recipient) = TransportMasterSecret::generate()
        .derive(b.id, Purpose::Pairwise(a.id), 1)
        .unwrap();
    let (signer, author) = TransportMasterSecret::generate()
        .derive(a.id, Purpose::Pairwise(b.id), 1)
        .unwrap();
    let mut policy = settings(&relays, Default::default());
    policy.selection.custom.remove(&relays[1].url());
    sender.enable(policy).await.unwrap();
    sender
        .send_control(Control {
            id: Uuid::new_v4(),
            target: Target {
                relays: relays.iter().map(Mock::url).collect(),
                signer,
                recipient,
            },
            body: Body::Update(vec![1, 2, 3]),
            expires: now() + 60,
        })
        .unwrap();
    sender.sync().await.unwrap();
    let event = relays[0].events.lock().unwrap()[0].to_string();
    let opened = nip59::unwrap(&secret, &event, now()).unwrap();
    assert_eq!(opened.author, author);
    assert!(matches!(opened.body,Body::Update(b) if b==[1,2,3]));
    assert_eq!(relays[1].connections.load(Ordering::Relaxed), 0);
    sender.stop().await;
}

#[tokio::test]
async fn unanswered_probe_redelivers_original_once_after_offline_pause() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    let response = a
        .node()
        .request(Request::Queue {
            reply: None,
            channel: None,
            to: b.id,
            message: "offline".into(),
            ttl_ms: 35_000_000,
        })
        .await;
    assert!(response.ok);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 1);
    CLOCK.fetch_add(1801, Ordering::Relaxed);
    sender.sync().await.unwrap();
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 2);
    CLOCK.fetch_add(25000, Ordering::Relaxed);
    sender.sync().await.unwrap();
    sender.sync().await.unwrap();
    assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 4);
    sender.stop().await;
}

/// Phase 2 gate: two nodes that never met and have no local route go from an
/// Internet invite to an authenticated first receipt through two mock relays,
/// using the persisted authorization state (StoreRoutes), not static routes.
#[tokio::test]
async fn invite_to_first_receipt_without_local_route() {
    use crate::internet::{
        authorized::StoreRoutes,
        service::{Relay, Settings},
        transport_store::TransportStore,
        url_policy::ApprovedRelay,
    };
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    // Strangers: neither node pins the other and there is no local route.
    a.start(&[], &[]).await;
    b.start(&[], &[]).await;
    let mocks = [Mock::new().await, Mock::new().await];
    let urls: Vec<String> = vec!["wss://relay-a.org/".into(), "wss://relay-b.org/".into()];
    let lab = Settings {
        relays: mocks
            .iter()
            .zip(&urls)
            .map(|(m, u)| Relay {
                address: ApprovedRelay::lab_named(u, m.port),
                limits: Default::default(),
            })
            .collect(),
        selection: crate::internet::retry::RelaySelectionPolicy {
            custom_only: true,
            custom: urls.iter().cloned().collect(),
            defaults: Default::default(),
        },
        ..settings(&mocks, Default::default())
    };
    let auth = |p: &Peer| {
        TransportStore::new(
            &p.dir.0.join("internet"),
            p.node().internet_state().internet_identity(),
        )
        .with_internet_groups(true)
    };
    let (sa, sb) = (auth(&a), auth(&b));
    sa.enroll().await.unwrap();
    sb.enroll().await.unwrap();
    let service = |p: &Peer, s: &TransportStore| {
        InternetService::new(
            p.node(),
            Store::new(&p.dir.0.join("internet-journal"), *p.id.as_bytes()),
            Arc::new(StoreRoutes::new(s.clone())),
            now,
        )
    };
    let (mut ia, mut ib) = (service(&a, &sa), service(&b, &sb));
    ia.enable(lab.clone()).await.unwrap();
    ib.enable(lab.clone()).await.unwrap();
    macro_rules! pump {
        ($cond:expr) => {
            timeout(Duration::from_secs(30), async {
                loop {
                    ia.maintain().await.unwrap();
                    ib.maintain().await.unwrap();
                    if $cond {
                        break;
                    }
                    sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("pump timed out")
        };
    }

    // A creates the invite; B inspects offline and accepts, pinning A only in
    // the authorization store (not as a chat contact yet).
    let invite = sa.invite_create(urls.clone(), 3600, now()).await.unwrap();
    let preview = sb.invite_inspect(&invite.text, now()).await.unwrap();
    assert_eq!(preview.identity, a.key);
    sb.invite_accept(&invite.text, a.key, urls.clone(), now())
        .await
        .unwrap();
    // The introduction travels over the relays to A's invitation inbox.
    pump!(sa.requests(now()).await.unwrap().len() == 1);
    let request = sa.requests(now()).await.unwrap().remove(0);
    assert_eq!(request.preview.identity, b.key);
    assert_eq!(request.preview.verification_code, preview.verification_code);
    // No chat authority before the owner approves.
    assert!(a.node().state.internet_peer(b.id).is_none());
    assert!(b.node().state.internet_peer(a.id).is_none());

    // A approves; the Approval first reaches B as a stored ReadyToFinishInternet row
    // (rule A: nothing is pinned or bound on B before the explicit finish).
    sa.request_decide(request.id, Some(urls.clone()), now())
        .await
        .unwrap();
    pump!(
        sb.pending_outgoing(now())
            .await
            .unwrap()
            .ready
            .iter()
            .any(|r| r.public_key == a.key)
    );
    assert!(b.node().state.internet_peer(a.id).is_none());
    assert!(sb.snapshot(now()).await.unwrap().bindings.is_empty());
    // B finishes through the real call; its confirmation Update travels over the relays,
    // and both nodes pin each other from their active bindings.
    sb.finish_pending(a.key, now()).await.unwrap();
    for work in sb.retries(now()).await.unwrap() {
        ib.submit_control_work(&work, now() + 3600).unwrap();
    }
    pump!(
        a.node().state.internet_peer(b.id) == Some(b.key)
            && b.node().state.internet_peer(a.id) == Some(a.key)
            && sa.retries(now()).await.unwrap().is_empty()
    );

    // First message over the internet, then the authenticated receipt.
    let id = queue_text(a.node(), b.id).await;
    pump!(owner_state(a.node(), id) == "delivered");
    assert_eq!(bubbles(&b), 1);
    ia.sync().await.unwrap();
    assert_eq!(ia.status().messages[&id], MessageStatus::Delivered);
    // A real approved invite installs mutual descriptor support. A later
    // signed downgrade invalidates it before another copy can be sealed.
    let group = offline_group(&a, &[&b]).await;
    pump!(a.node().state.internet_group(group, b.id));
    let mut descriptor = sb.snapshot(now()).await.unwrap().bindings.remove(0).local;
    assert_eq!(descriptor.capabilities, 3);
    descriptor.sequence += 1;
    descriptor.capabilities = 1;
    let lower = descriptor.export(&b.node().state.identity, now()).unwrap();
    sa.descriptor_import(b.key, lower, true, now())
        .await
        .unwrap();
    assert!(!a.node().state.internet_group(group, b.id));
    gm::send(&a, group, "local only").await;
    pump!(
        gm::futures_free_outbox(&a, group)
            .to_string()
            .contains("capability_unknown")
    );
    assert!(a.node().state.internet_group_rows().is_empty());
    // Nothing was ever routed locally between the strangers.
    assert!(
        a.node()
            .state
            .router
            .lock()
            .unwrap()
            .next_hop(&b.id)
            .is_none()
    );
    ib.stop().await;
    ia.stop().await;
}

/// A contact connected while internet groups were off (0.3.13: capability bit 1
/// not offered) connects again after both phones update to the shipped default
/// (on), with no owner prompt, and a group message then arrives over the internet.
#[tokio::test]
async fn connected_while_off_then_both_on_then_a_group_message_arrives() {
    use crate::internet::{
        authorized::StoreRoutes,
        service::{Relay, Settings},
        transport_store::TransportStore,
        url_policy::ApprovedRelay,
    };
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    a.start(&[], &[]).await;
    b.start(&[], &[]).await;
    let mocks = [Mock::new().await, Mock::new().await];
    let urls: Vec<String> = vec!["wss://relay-a.org/".into(), "wss://relay-b.org/".into()];
    let lab = Settings {
        relays: mocks
            .iter()
            .zip(&urls)
            .map(|(m, u)| Relay {
                address: ApprovedRelay::lab_named(u, m.port),
                limits: Default::default(),
            })
            .collect(),
        selection: crate::internet::retry::RelaySelectionPolicy {
            custom_only: true,
            custom: urls.iter().cloned().collect(),
            defaults: Default::default(),
        },
        ..settings(&mocks, Default::default())
    };
    let auth = |p: &Peer, on: bool| {
        TransportStore::new(
            &p.dir.0.join("internet"),
            p.node().internet_state().internet_identity(),
        )
        .with_internet_groups(on)
    };
    let service = |p: &Peer, s: &TransportStore| {
        InternetService::new(
            p.node(),
            Store::new(&p.dir.0.join("internet-journal"), *p.id.as_bytes()),
            Arc::new(StoreRoutes::new(s.clone())),
            now,
        )
    };
    // Pair over the relays with internet groups off, as 0.3.13 did.
    let (sa, sb) = (auth(&a, false), auth(&b, false));
    sa.enroll().await.unwrap();
    sb.enroll().await.unwrap();
    let (mut ia, mut ib) = (service(&a, &sa), service(&b, &sb));
    ia.enable(lab.clone()).await.unwrap();
    ib.enable(lab.clone()).await.unwrap();
    // The services are macro arguments, not free names: free `ia`/`ib` would
    // resolve at this definition site and keep maintaining the pre-update
    // (stopped) services after the shadowing rebinding below.
    macro_rules! pump {
        ($ia:expr, $ib:expr, $cond:expr) => {
            timeout(Duration::from_secs(30), async {
                loop {
                    $ia.maintain().await.unwrap();
                    $ib.maintain().await.unwrap();
                    if $cond {
                        break;
                    }
                    sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("pump timed out")
        };
    }
    let invite = sa.invite_create(urls.clone(), 3600, now()).await.unwrap();
    let preview = sb.invite_inspect(&invite.text, now()).await.unwrap();
    sb.invite_accept(&invite.text, a.key, urls.clone(), now())
        .await
        .unwrap();
    pump!(ia, ib, sa.requests(now()).await.unwrap().len() == 1);
    let request = sa.requests(now()).await.unwrap().remove(0);
    assert_eq!(request.preview.verification_code, preview.verification_code);
    sa.request_decide(request.id, Some(urls.clone()), now())
        .await
        .unwrap();
    // Rule A: the Approval is only stored as ready on B until B finishes.
    pump!(
        ia,
        ib,
        sb.pending_outgoing(now())
            .await
            .unwrap()
            .ready
            .iter()
            .any(|r| r.public_key == a.key)
    );
    assert!(b.node().state.internet_peer(a.id).is_none());
    assert!(sb.snapshot(now()).await.unwrap().bindings.is_empty());
    sb.finish_pending(a.key, now()).await.unwrap();
    for work in sb.retries(now()).await.unwrap() {
        ib.submit_control_work(&work, now() + 3600).unwrap();
    }
    pump!(
        ia,
        ib,
        a.node().state.internet_peer(b.id) == Some(b.key)
            && b.node().state.internet_peer(a.id) == Some(a.key)
            && sa.retries(now()).await.unwrap().is_empty()
    );
    let caps = |s: &TransportStore| {
        let s = s.clone();
        async move {
            s.snapshot(now()).await.unwrap().bindings[0]
                .local
                .capabilities
        }
    };
    assert_eq!(caps(&sa).await, 1);
    assert_eq!(caps(&sb).await, 1);
    let group = offline_group(&a, &[&b]).await;
    assert!(!a.node().state.internet_group(group, b.id));
    ib.stop().await;
    ia.stop().await;
    // Both phones update: plain TransportStore::new is the shipped default (on).
    let plain = |p: &Peer| {
        TransportStore::new(
            &p.dir.0.join("internet"),
            p.node().internet_state().internet_identity(),
        )
    };
    let (sa, sb) = (plain(&a), plain(&b));
    assert_eq!(
        caps(&sa).await,
        1,
        "the saved binding still says 1 until it renews"
    );
    let (mut ia, mut ib) = (service(&a, &sa), service(&b, &sb));
    ia.enable(lab.clone()).await.unwrap();
    ib.enable(lab.clone()).await.unwrap();
    // The capability change renews by itself over the relays, asking nobody.
    pump!(ia, ib, caps(&sa).await == 3 && caps(&sb).await == 3);
    assert!(sa.relay_updates(now()).await.unwrap().is_empty());
    assert!(sb.relay_updates(now()).await.unwrap().is_empty());
    let both = |s: &TransportStore| {
        let s = s.clone();
        async move {
            let b = &s.snapshot(now()).await.unwrap().bindings[0];
            (b.local.capabilities, b.remote.capabilities)
        }
    };
    pump!(
        ia,
        ib,
        both(&sa).await == (3, 3) && both(&sb).await == (3, 3)
    );
    // The renewal bumps the routes version, which stops the worker; maintain()
    // then restarts it to install a current endpoint. (An earlier version of
    // this wait spun maintain() every 50 ms and timed out: the delay was the
    // route cache, since fixed, not restart settling, so this only waits.)
    timeout(Duration::from_secs(30), async {
        while !a.node().state.internet_group(group, b.id) {
            ia.maintain().await.unwrap();
            ib.maintain().await.unwrap();
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("internet group support timed out");
    let id = gm::send(&a, group, "after the update").await;
    pump!(ia, ib, !gm::messages(&b, group).await.is_empty());
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    pump!(
        ia,
        ib,
        gm::delivery_states(&gm::futures_free_outbox(&a, group), &id)
            .iter()
            .any(|(_, s)| s == "delivered")
    );
    ib.stop().await;
    ia.stop().await;
}

use super::group_messages as gm;

/// A group whose log the members took in by hand. The owner's copies to them, now pointless, are
/// cancelled, so they never go over the internet (5B) and the relay counts stay exact.
/// Hold the 5B-2 summary starts (A7): these 5A tests count copies only.
fn hold_starts(peers: &[&Peer]) {
    for peer in peers {
        peer.node().hold_internet_starts(true);
    }
}

pub(super) async fn offline_group(a: &Peer, others: &[&Peer]) -> NodeId {
    let group = offline_group_with_rows(a, others).await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .cancel_group_logs_for_test(outbox::now_ms().unwrap())
        .unwrap();
    group
}

/// As `offline_group`, but the owner's copies to the members still wait for a local route.
pub(super) async fn offline_group_with_rows(a: &Peer, others: &[&Peer]) -> NodeId {
    let result = gm::request(
        a,
        Request::GroupCreate {
            name: "Offline".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group = serde_json::from_value(result["group"].clone()).unwrap();
    for p in others {
        gm::request(
            a,
            Request::GroupAdd {
                group,
                contact: p.id,
                label: String::new(),
            },
        )
        .await;
    }
    let log = gm::request(a, Request::GroupExport { group, start: 0 }).await;
    let events: Vec<String> = serde_json::from_value(log["events"].clone()).unwrap();
    for p in others {
        for chunk in events.chunks(3) {
            gm::request(
                p,
                Request::GroupIngest {
                    group,
                    contact: a.id,
                    events: chunk.to_vec(),
                },
            )
            .await;
        }
    }
    group
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_internet_bidirectional_no_probe_and_duplicate() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    a.start(&[&b, &c], &[]).await;
    b.start(&[&a, &c], &[]).await;
    c.start(&[&a, &b], &[]).await;
    hold_starts(&[&a, &b, &c]);
    let group = offline_group(&a, &[&b, &c]).await;
    let relays = [Mock::new().await, Mock::new().await, Mock::new().await];
    let (mut sa, mut sb) = services(&a, &b, &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert!(a.node().state.internet_group(group, b.id));
    assert!(!a.node().state.internet_group(group, c.id));
    let id = gm::send(&a, group, "hello").await;
    wait_for(|| !a.node().state.internet_group_rows().is_empty()).await;
    let packet = a.node().state.internet_group_rows()[0].packet.clone();
    let count = || {
        relays
            .iter()
            .map(|m| m.events.lock().unwrap().len())
            .sum::<usize>()
    };
    wait_for(|| count() == 2).await;
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| {
        gm::delivery_states(&gm::futures_free_outbox(&a, group), &id)
            .iter()
            .any(|(_, s)| s == "delivered")
    })
    .await;
    wait_for(|| count() == 4).await;
    for m in &relays {
        let sizes = m
            .events
            .lock()
            .unwrap()
            .iter()
            .map(|e| serde_json::to_vec(e).unwrap().len())
            .collect::<Vec<_>>();
        eprintln!("wrap bytes {sizes:?}");
    }
    assert!(
        b.node()
            .state
            .receive_internet(packet.clone())
            .await
            .unwrap()
            .is_empty()
    );
    b.node().state.received(packet).await.unwrap();
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    assert_eq!(
        b.node()
            .state
            .groupmsg
            .counters
            .receipts_sent
            .load(Ordering::Relaxed),
        1
    );
    assert!(!a.node().state.groupmsg.supports(b.id));
    assert!(gm::messages(&c, group).await.is_empty());
    let back = gm::send(&b, group, "back").await;
    wait_for(|| {
        gm::delivery_states(&gm::futures_free_outbox(&b, group), &back)
            .iter()
            .any(|(_, s)| s == "delivered")
    })
    .await;
    wait_for(|| count() == 8).await;
    assert_eq!(gm::messages(&a, group).await.len(), 2);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn group_internet_old_peer_and_capability_packet_are_refused() {
    let (a, b) = peers().await;
    // Copies only: the removal batch to B (5B) would change the relay counts.
    a.node()
        .state
        .hold_internet_membership
        .store(true, Ordering::Relaxed);
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let (mut sa, mut sb) = services_at(&a, &b, &relays, now, 2);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    gm::send(&a, group, "waiting").await;
    wait_for(|| {
        gm::futures_free_outbox(&a, group)
            .to_string()
            .contains("capability_unknown")
    })
    .await;
    assert!(a.node().state.internet_group_rows().is_empty());
    assert!(relays[0].events.lock().unwrap().is_empty());
    sa.stop().await;
    let (mut sa, _) = services(&a, &b, &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    let probe = b
        .node()
        .state
        .identity
        .seal(
            a.key,
            Payload::GroupMsgCapability(pathweft_core::GroupMessageCapability {
                version: 1,
                challenge: Uuid::new_v4(),
                response: false,
            }),
        )
        .unwrap();
    assert!(
        a.node()
            .state
            .receive_internet(probe)
            .await
            .unwrap()
            .is_empty()
    );
    wait_for(|| !relays[0].events.lock().unwrap().is_empty()).await;
    let row = a.node().state.internet_group_rows().pop().unwrap();
    assert!(
        b.node()
            .state
            .receive_internet(row.packet.clone())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(gm::messages(&b, group).await.is_empty());
    assert!(
        gm::futures_free_outbox(&a, group)
            .to_string()
            .contains("unconfirmed")
    );
    gm::request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    assert!(!a.node().state.group_due(&row));
    sa.sync().await.unwrap();
    assert_eq!(relays[0].events.lock().unwrap().len(), 1);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn group_internet_nine_members_stay_local() {
    let mut a = Peer::new("owner");
    let mut members: Vec<_> = (0..8).map(|i| Peer::new(&format!("member{i}"))).collect();
    for m in &mut members {
        m.start(&[&a], &[]).await;
    }
    let refs: Vec<_> = members.iter().collect();
    a.start(&refs, &[]).await;
    let group = offline_group(&a, &refs).await;
    let relays = [Mock::new().await];
    let (mut sa, _) = services(&a, refs[0], &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert_eq!(a.node().state.groups.group_members(group).unwrap().len(), 9);
    assert!(!a.node().state.internet_group(group, refs[0].id));
    gm::send(&a, group, "local").await;
    wait_for(|| {
        gm::futures_free_outbox(&a, group)
            .to_string()
            .contains("capability_unknown")
    })
    .await;
    sa.sync().await.unwrap();
    assert!(relays[0].events.lock().unwrap().is_empty());
    sa.stop().await;
}

#[tokio::test]
async fn group_internet_secure_and_block() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start_custom(vec![b.key], vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    // Starts held: a paced start 3 sends nothing on the new session, and this test waits for the
    // copy's own Secure traffic to confirm it on both sides.
    hold_starts(&[&a, &b]);
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let (mut sa, mut sb) = services(&a, &b, &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| {
        a.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
            && b.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    let endpoint = b
        .node()
        .state
        .group_endpoint
        .lock()
        .unwrap()
        .upgrade()
        .unwrap();
    endpoint.fail_group_commit.store(true, Ordering::SeqCst);
    let id = gm::send(&a, group, "secure").await;
    wait_for(|| {
        !b.node()
            .state
            .pending_group_replies
            .lock()
            .unwrap()
            .is_empty()
    })
    .await;
    sb.stop().await;
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| {
        gm::delivery_states(&gm::futures_free_outbox(&a, group), &id)
            .iter()
            .any(|(_, s)| s == "delivered")
    })
    .await;
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    assert_eq!(
        a.node()
            .state
            .groupmsg
            .counters
            .steps_spent
            .load(Ordering::Relaxed),
        1
    );
    timeout(Duration::from_secs(12), async {
        for (peer, other) in [(&a, &b), (&b, &a)] {
            let sessions = peer.node().state.sessions.as_ref().unwrap();
            while sessions.sessions(&[other.key]).await[0]["session"] != "established" {
                sleep(Duration::from_millis(20)).await;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        b.node()
            .state
            .groupmsg
            .counters
            .receipts_sent
            .load(Ordering::Relaxed),
        1
    );
    assert!(
        b.node()
            .state
            .pending_group_replies
            .lock()
            .unwrap()
            .is_empty()
    );
    sb.stop().await;
    gm::send(&a, group, "offline").await;
    wait_for(|| {
        gm::futures_free_outbox(&a, group)
            .to_string()
            .contains("unconfirmed")
    })
    .await;
    let row = a.node().state.internet_group_rows().pop().unwrap();
    use crate::groups::message_outbox::{Phase, Work};
    for _ in 0..6 {
        a.node()
            .state
            .group_message_work(
                Work {
                    group,
                    message: row.message,
                    recipient: b.id,
                    phase: Phase::Recover,
                },
                outbox::now_ms().unwrap(),
            )
            .await
            .unwrap();
        sa.sync().await.unwrap();
    }
    assert_eq!(
        a.node()
            .state
            .groupmsg
            .counters
            .steps_spent
            .load(Ordering::Relaxed),
        2
    );
    assert!(
        a.node()
            .state
            .internet_group_rows()
            .iter()
            .any(|r| r.packet.id == row.packet.id)
    );
    a.node().state.contact_block(b.id).await.unwrap();
    assert!(!a.node().state.internet_group(group, b.id));
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn group_internet_personal_gets_the_next_token_before_group() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    hold_starts(&[&a, &b]);
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let (mut sa, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    for _ in 0..6 {
        queue_text(a.node(), b.id).await;
    }
    sa.sync().await.unwrap();
    let count = || relays[0].events.lock().unwrap().len();
    assert_eq!(count(), 6);
    sa.stop().await;
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    gm::send(&a, group, "waiting").await;
    wait_for(|| !a.node().state.internet_group_rows().is_empty()).await;
    let personal = queue_text(a.node(), b.id).await;
    sa.sync().await.unwrap();
    assert_eq!(count(), 6);
    CLOCK.fetch_add(4, Ordering::Relaxed);
    sa.sync().await.unwrap();
    assert_eq!(count(), 7);
    assert_eq!(
        sa.status().messages[&personal],
        MessageStatus::WaitingForRecipient
    );
    CLOCK.fetch_add(4, Ordering::Relaxed);
    sa.sync().await.unwrap();
    assert_eq!(count(), 8);
    sa.stop().await;
}

#[tokio::test]
async fn group_internet_rate_limit_pauses_other_items_without_failure() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    for (refusal, delay) in [(5, 60), (6, 90), (7, 3600)] {
        CLOCK.store(now(), Ordering::Relaxed);
        let (a, b) = peers().await;
        let relays = [Mock::new().await];
        let (mut sa, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
        relays[0].refusals.store(refusal, Ordering::Relaxed);
        sa.enable(settings(&relays, Default::default()))
            .await
            .unwrap();
        let enqueue = async || -> Uuid {
            a.node()
                .request(Request::Queue {
                    reply: None,
                    channel: None,
                    to: b.id,
                    message: "budget".into(),
                    ttl_ms: 7_200_000,
                })
                .await
                .result
                .unwrap()["message_id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap()
        };
        let first = enqueue().await;
        sa.sync().await.unwrap();
        assert_eq!(sa.status().messages[&first], MessageStatus::Pending);
        relays[0].refusals.store(0, Ordering::Relaxed);
        CLOCK.fetch_add(delay - 1, Ordering::Relaxed);
        enqueue().await;
        sa.sync().await.unwrap();
        assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 1);
        CLOCK.fetch_add(1, Ordering::Relaxed);
        sa.sync().await.unwrap();
        assert_eq!(relays[0].events.lock().unwrap().len(), 2);
        sa.stop().await;
    }
}

#[tokio::test]
async fn group_internet_missing_receipt_uses_internet_clock() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    hold_starts(&[&a, &b]);
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let (mut sa, mut sb) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    b.node()
        .state
        .groupmsg
        .drop_receipts
        .store(1, Ordering::SeqCst);
    let id = gm::send(&a, group, "query").await;
    wait_for(|| b.node().state.groupmsg.drop_receipts.load(Ordering::SeqCst) == 0).await;
    sa.sync().await.unwrap();
    CLOCK.fetch_add(1799, Ordering::Relaxed);
    sa.sync().await.unwrap();
    assert_eq!(relays[0].events.lock().unwrap().len(), 1);
    CLOCK.fetch_add(1, Ordering::Relaxed);
    sa.sync().await.unwrap();
    wait_for(|| {
        gm::delivery_states(&gm::futures_free_outbox(&a, group), &id)
            .iter()
            .any(|(_, s)| s == "delivered")
    })
    .await;
    CLOCK.fetch_add(7200, Ordering::Relaxed);
    sa.sync().await.unwrap();
    assert_eq!(relays[0].events.lock().unwrap().len(), 3);
    sa.stop().await;
    sb.stop().await;
}

fn maximum_copy(author: &Identity, group: NodeId, peer: NodeId) -> pathweft_core::GroupMessageCopy {
    let msg = pathweft_core::group::GroupMessage::sign(
        author,
        *group.as_bytes(),
        42,
        &[[1; 16], [2; 16], [3; 16], [4; 16]],
        &std::array::from_fn::<_, 8, _>(|i| [i as u8 + 1; 8]),
        [1; 16],
        &"x".repeat(512),
    )
    .unwrap();
    assert_eq!(msg.wire().len(), 830);
    pathweft_core::GroupMessageCopy::new(
        crate::groups::message_outbox::delivery_id(&msg.id(), peer),
        group,
        msg.wire(),
    )
    .unwrap()
}

#[tokio::test]
async fn group_internet_secure_gates_and_maximum_wrap() {
    use pathweft_core::internet::{carrier, nip59, records::Body};
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start_custom(vec![b.key], vec![], true).await;
    let mut extra: Vec<_> = (0..7).map(|i| Peer::new(&format!("other{i}"))).collect();
    for p in &mut extra {
        p.start(&[&b], &[]).await;
    }
    let mut peers = vec![&a];
    peers.extend(extra.iter());
    b.start_custom(peers.iter().map(|p| p.key).collect(), vec![], true)
        .await;
    let small = offline_group(&b, &[&a]).await;
    let large = offline_group(&b, &peers).await;
    let relays = [Mock::new().await];
    let (mut sa, mut sb) = services(&a, &b, &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| {
        a.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
            && b.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    let src = &a.node().state;
    let dst = &b.node().state;
    let sessions = src.sessions.as_ref().unwrap();
    let path = b
        .dir
        .0
        .join("control.sock.sessions")
        .join(format!("{}.json", a.id));
    for group in [large, small] {
        if group == small {
            sb.stop().await;
            let (_, mut old) = services_at(&a, &b, &relays, now, 2);
            old.enable(settings(&relays, Default::default()))
                .await
                .unwrap();
            sb = old;
        }
        assert!(!dst.internet_group(group, a.id));
        let guard = sessions.lock(b.id).await.unwrap();
        src.ensure_session_locked(sessions, &guard, b.id, b.key, src.session_now_ms().unwrap())
            .unwrap();
        let bytes = Inner::GroupMsg(maximum_copy(&src.identity, group, b.id))
            .to_bytes()
            .unwrap();
        let encrypted = sessions.encrypt_locked(&guard, &bytes).unwrap();
        drop(guard);
        let packet = src
            .identity
            .seal(
                b.key,
                Payload::secure(&encrypted.header, &encrypted.ciphertext),
            )
            .unwrap();
        let master = TransportMasterSecret::generate();
        let (secret, _) = master.derive(a.id, Purpose::Pairwise(b.id), 1).unwrap();
        let (_, recipient) = master.derive(b.id, Purpose::Pairwise(a.id), 1).unwrap();
        let gift = nip59::wrap(
            &secret,
            &recipient,
            &Body::Data(carrier::encode_carrier(&packet).unwrap()),
            now(),
        )
        .unwrap();
        let json = gift.event_json().unwrap();
        let limits = PublishLimits {
            command: Some(32768),
            content: Some(28672),
        };
        assert!(limits.command(&serde_json::from_str(json).unwrap()).is_ok());
        eprintln!("maximum secure event bytes {}", json.len());
        let before = std::fs::read(&path).unwrap();
        assert!(dst.receive_internet(packet).await.unwrap().is_empty());
        assert!(
            before == std::fs::read(&path).unwrap(),
            "filtered packet changed session"
        );
        assert!(gm::messages(&b, group).await.is_empty());
    }
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn group_internet_delay_restart_and_off_on_keep_packet() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (mut a, b) = peers().await;
    hold_starts(&[&a, &b]);
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let service =
        |a: &Peer| services_with_delay(a, &b, &relays, || CLOCK.load(Ordering::Relaxed), 1, 15).0;
    let mut sa = service(&a);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    gm::send(&a, group, "delayed").await;
    wait_for(|| !a.node().state.internet_group_rows().is_empty()).await;
    sa.sync().await.unwrap();
    let row = a.node().state.internet_group_rows().pop().unwrap();
    sa.stop().await;
    drop(sa);
    a.stop().await;
    a.start(&[&b], &[]).await;
    hold_starts(&[&a]);
    wait_for(|| {
        gm::futures_free_outbox(&a, group)
            .to_string()
            .contains("capability_unknown")
    })
    .await;
    let unchanged = || {
        a.node().state.with_boxes(|boxes| {
            let d = boxes
                .get(group)
                .unwrap()
                .record(&row.message)
                .unwrap()
                .row(b.id)
                .unwrap();
            assert_eq!(d.reseals, 0);
            assert!(d.packet.as_ref().is_some_and(|p| p.id == row.packet.id));
        })
    };
    unchanged();
    CLOCK.fetch_add(14, Ordering::Relaxed);
    let mut sa = service(&a);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sa.sync().await.unwrap();
    assert!(relays[0].events.lock().unwrap().is_empty());
    CLOCK.fetch_add(1, Ordering::Relaxed);
    sa.sync().await.unwrap();
    assert_eq!(relays[0].events.lock().unwrap().len(), 1);
    sa.stop().await;
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sa.sync().await.unwrap();
    unchanged();
    assert_eq!(relays[0].events.lock().unwrap().len(), 1);
    sa.stop().await;
}

#[tokio::test]
async fn group_internet_local_path_wins_before_delay() {
    let (a, b) = peers().await;
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let (mut sa, _) = services_with_delay(&a, &b, &relays, now, 1, 15);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    let id = gm::send(&a, group, "nearby").await;
    wait_for(|| {
        a.node()
            .state
            .internet_group_rows()
            .iter()
            .any(|r| a.node().state.group_due(r))
    })
    .await;
    let row = a.node().state.internet_group_rows().pop().unwrap();
    for (src, dst) in [(&b, &a), (&a, &b)] {
        src.node()
            .state
            .router
            .lock()
            .unwrap()
            .set_route(
                dst.id,
                RouteHop {
                    via: dst.addr,
                    expected_peer: Some(dst.key),
                    adapter_id: None,
                },
            )
            .unwrap();
    }
    assert!(!a.node().state.group_due(&row));
    wait_for(|| {
        gm::delivery_states(&gm::futures_free_outbox(&a, group), &id)
            .iter()
            .any(|(_, s)| s == "delivered")
    })
    .await;
    sa.sync().await.unwrap();
    assert!(relays[0].events.lock().unwrap().is_empty());
    sa.stop().await;
}

#[tokio::test]
async fn group_internet_removal_before_missing_replica_retry() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    // Copies only: the removal batch to B (5B) would change the relay counts.
    a.node()
        .state
        .hold_internet_membership
        .store(true, Ordering::Relaxed);
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await, Mock::new().await];
    relays[1].refusals.store(1, Ordering::Relaxed);
    let (mut sa, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    gm::send(&a, group, "retry").await;
    wait_for(|| {
        relays
            .iter()
            .all(|r| r.attempts.load(Ordering::Relaxed) == 1)
    })
    .await;
    gm::request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    CLOCK.fetch_add(40, Ordering::Relaxed);
    relays[1].refusals.store(0, Ordering::Relaxed);
    sa.sync().await.unwrap();
    assert_eq!(relays[1].attempts.load(Ordering::Relaxed), 1);
    sa.stop().await;
}

async fn group_reach(peer: &Peer, group: NodeId) -> Value {
    let reply = peer.node().request(Request::GroupReach { group }).await;
    assert!(reply.ok, "{:?}", reply.error);
    reply.result.unwrap()
}

fn reach_member(reach: &Value, person: &Peer) -> Value {
    reach["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(person.id))
        .cloned()
        .unwrap_or_else(|| panic!("{} is missing: {reach}", person.name))
}

async fn network_row(peer: &Peer, person: &Peer) -> Value {
    let request = Request::Network {
        after: None,
        contact: None,
        watching: false,
        start: 0,
    };
    let reply = peer.node().request(request).await;
    assert!(reply.ok, "{:?}", reply.error);
    reply.result.unwrap()["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(person.id))
        .cloned()
        .unwrap_or_else(|| panic!("{} is missing from the network", person.name))
}

/// 5E B and C: the internet label on a group member row and on a Network person row, and the
/// over-limit note. With D-87 off neither row gains anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_and_network_reach_labels_follow_the_internet_setting() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start(&[&b], &[]).await;
    b.start(&[&a], &[]).await;
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];

    // Setting off: no new fields anywhere.
    let (mut service, _) = services_full(&a, &b, &relays, now, 1, 0, Some(false));
    service
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    let reach = reach_member(&group_reach(&a, group).await, &b);
    assert!(reach.get("internet").is_none(), "{reach}");
    assert!(
        !group_reach(&a, group).await["internet_over_limit"]
            .as_bool()
            .unwrap_or(false)
    );
    let row = network_row(&a, &b).await;
    assert!(row.get("internet_reachable").is_none(), "{row}");
    assert!(row.get("internet_needs_update").is_none(), "{row}");
    service.stop().await;

    // Setting on, but no capability bit 1 from the member: needs an update.
    let (mut service, _) = services_full(&a, &b, &relays, now, 2, 0, Some(true));
    service
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert_eq!(
        reach_member(&group_reach(&a, group).await, &b)["internet"],
        "needs_update"
    );
    let row = network_row(&a, &b).await;
    assert_eq!(row["internet_needs_update"], true);
    assert!(row.get("internet_reachable").is_none(), "{row}");
    service.stop().await;

    // Setting on with support: reachable, and never both fields.
    let (mut service, _) = services_full(&a, &b, &relays, now, 1, 0, Some(true));
    service
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert_eq!(
        reach_member(&group_reach(&a, group).await, &b)["internet"],
        "reachable"
    );
    let row = network_row(&a, &b).await;
    assert_eq!(row["internet_reachable"], true);
    assert!(row.get("internet_needs_update").is_none(), "{row}");
    // Blocking takes the binding's reach away at once.
    b.node()
        .request(Request::ContactBlock { contact: a.id })
        .await;
    a.node()
        .request(Request::ContactBlock { contact: b.id })
        .await;
    assert!(
        reach_member(&group_reach(&a, group).await, &b)
            .get("internet")
            .is_none()
    );
    service.stop().await;
}

/// 5E B: a group over 8 members gets one note, while each member keeps its own label.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_of_nine_notes_the_internet_limit() {
    let mut a = Peer::new("owner");
    let mut others: Vec<_> = (0..8).map(|i| Peer::new(&format!("m{i}"))).collect();
    for m in &mut others {
        m.start(&[&a], &[]).await;
    }
    let refs: Vec<_> = others.iter().collect();
    a.start(&refs, &[]).await;
    let group = offline_group(&a, &refs).await;
    let relays = [Mock::new().await];
    let (mut service, _) = services_full(&a, refs[0], &relays, now, 1, 0, Some(true));
    service
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    let reach = group_reach(&a, group).await;
    assert_eq!(reach["internet_over_limit"], true, "{reach}");
    assert_eq!(reach_member(&reach, refs[0])["internet"], "reachable");
    service.stop().await;
}

/// 5E A: the delivery id in the journal joins back to the group outbox's message and member.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_delivery_copies_join_the_outbox_message_and_member() {
    let (a, b) = peers().await;
    let group = offline_group(&a, &[&b]).await;
    let id = gm::send(&a, group, "hello").await;
    let now = outbox::now_ms().unwrap() / 1000;
    let wanted = a.node().state.live_group_deliveries(now);
    let copies = a.node().state.group_delivery_copies(&wanted, now);
    let copy = copies
        .values()
        .find(|copy| hex::encode(copy.message) == id)
        .expect("the queued copy is in the outbox index");
    assert_eq!(copy.recipient, b.id);
    assert!(!copy.finished);
}

fn group_delivery_status(
    service: &InternetService,
    message: &str,
    member: NodeId,
) -> Option<MessageStatus> {
    service
        .status()
        .group_deliveries
        .as_ref()?
        .get(message)?
        .get(&member)
        .copied()
}

/// 5E A: the bridge status follows a group copy from the relay write to its receipt, and a
/// removal takes a waiting entry away.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_deliveries_follow_a_copy_until_its_receipt_and_removal() {
    let (a, b) = peers().await;
    hold_starts(&[&a, &b]);
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await, Mock::new().await];
    let (mut sa, mut sb) = services(&a, &b, &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    let first = gm::send(&a, group, "one").await;
    wait_for(|| {
        group_delivery_status(&sa, &first, b.id) == Some(MessageStatus::WaitingForRecipient)
    })
    .await;
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| {
        gm::delivery_states(&gm::futures_free_outbox(&a, group), &first)
            .iter()
            .any(|(_, state)| state == "delivered")
    })
    .await;
    wait_for(|| group_delivery_status(&sa, &first, b.id).is_none()).await;

    // With the receiver stopped, a removal is what ends the next waiting entry.
    sb.stop().await;
    let second = gm::send(&a, group, "two").await;
    wait_for(|| {
        group_delivery_status(&sa, &second, b.id) == Some(MessageStatus::WaitingForRecipient)
    })
    .await;
    gm::request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    wait_for(|| group_delivery_status(&sa, &second, b.id).is_none()).await;
    sa.stop().await;
}

/// One sender service whose routes know each of `others` as a separate contact.
fn sender_for(
    owner: &Peer,
    others: &[&Peer],
    relays: &[Mock],
    clock: fn() -> u64,
) -> InternetService {
    let mut pairs = vec![];
    for peer in others {
        let (signer, recipient) = TransportMasterSecret::generate()
            .derive(owner.id, Purpose::Pairwise(peer.id), 1)
            .unwrap();
        pairs.push((
            PeerRoute {
                receiving_secret: signer.clone(),
                sender_transport_key: recipient,
                sender_public_key: peer.key,
            },
            Target {
                recipient,
                signer,
                relays: relays.iter().map(Mock::url).collect(),
            },
        ));
    }
    InternetService::new(
        owner.node(),
        Store::new(&owner.dir.0, *owner.id.as_bytes()),
        Arc::new(StaticRoutes {
            version: 1,
            pairs,
            group_copies: false,
            delay: 0,
        }),
        clock,
    )
}

/// Wait until each relay's read loop holds its one connection, so a handshake
/// refusal can only hit a publish dial.
async fn readers_connected(relays: &[Mock]) {
    // The first REQ proves the read handshake is done and its socket is held.
    wait_for(|| {
        relays
            .iter()
            .all(|r| r.requests.load(Ordering::Relaxed) >= 1)
    })
    .await
}

#[tokio::test]
async fn refused_handshake_pauses_that_relay_and_spares_a_healthy_one() {
    for status in [429u16, 503] {
        static CLOCK: AtomicU64 = AtomicU64::new(0);
        CLOCK.store(now(), Ordering::Relaxed);
        let (a, b) = peers().await;
        let relays = [Mock::new().await, Mock::new().await];
        let (mut sender, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
        sender
            .enable(settings(&relays, Default::default()))
            .await
            .unwrap();
        readers_connected(&relays).await;
        {
            let mut h = relays[0].handshake.lock().unwrap();
            h.remaining = 1;
            h.status = status;
        }
        let id = queue_text(a.node(), b.id).await;
        sender.sync().await.unwrap();
        // The healthy relay still gets its copy in the same pass.
        assert_eq!(relays[1].events.lock().unwrap().len(), 1);
        assert_eq!(
            sender.status().messages[&id],
            MessageStatus::WaitingForRecipient
        );
        assert_eq!(relays[0].attempts.load(Ordering::Relaxed), 0);
        let dialled = relays[0].connections.load(Ordering::Relaxed);
        // During the pause nothing dials it again, however often we pass.
        CLOCK.fetch_add(5, Ordering::Relaxed);
        for _ in 0..3 {
            sender.sync().await.unwrap();
        }
        assert_eq!(relays[0].connections.load(Ordering::Relaxed), dialled);
        // By 10 s the shortest pause is over and no 30 s failure was counted.
        CLOCK.fetch_add(5, Ordering::Relaxed);
        sender.sync().await.unwrap();
        assert_eq!(relays[0].connections.load(Ordering::Relaxed), dialled + 1);
        assert_eq!(relays[0].events.lock().unwrap().len(), 1);
        sender.stop().await;
    }
}

#[tokio::test]
async fn handshake_retry_after_is_honoured_capped_and_garbage_ignored() {
    for (header, before, after) in [
        (Some("90"), 60u64, 65u64),
        (Some("30"), 30, 35),
        (Some("Wed, 21 Oct 2015 07:28:00 GMT"), 5, 10),
        (Some("junk"), 5, 10),
    ] {
        static CLOCK: AtomicU64 = AtomicU64::new(0);
        CLOCK.store(now(), Ordering::Relaxed);
        let (a, b) = peers().await;
        let relays = [Mock::new().await];
        let (mut sender, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
        sender
            .enable(settings(&relays, Default::default()))
            .await
            .unwrap();
        readers_connected(&relays).await;
        {
            let mut h = relays[0].handshake.lock().unwrap();
            h.remaining = 1;
            h.status = 429;
            h.retry_after = header.map(str::to_owned);
        }
        // The default 60 s message life would expire inside a 60 s pause.
        let response = a
            .node()
            .request(Request::Queue {
                reply: None,
                channel: None,
                to: b.id,
                message: "pause".into(),
                ttl_ms: 7_200_000,
            })
            .await;
        assert!(response.ok);
        sender.sync().await.unwrap();
        let dialled = relays[0].connections.load(Ordering::Relaxed);
        CLOCK.fetch_add(before, Ordering::Relaxed);
        sender.sync().await.unwrap();
        assert_eq!(
            relays[0].connections.load(Ordering::Relaxed),
            dialled,
            "{header:?}"
        );
        CLOCK.fetch_add(after - before, Ordering::Relaxed);
        sender.sync().await.unwrap();
        assert_eq!(
            relays[0].connections.load(Ordering::Relaxed),
            dialled + 1,
            "{header:?}"
        );
        sender.stop().await;
    }
}

#[tokio::test]
async fn handshake_refusal_ladder_grows_and_resets_after_a_connect() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    readers_connected(&relays).await;
    let base = relays[0].connections.load(Ordering::Relaxed);
    relays[0].handshake.lock().unwrap().remaining = 2;
    queue_text(a.node(), b.id).await;
    // First refusal: pause 6 to 10 s.
    sender.sync().await.unwrap();
    assert_eq!(relays[0].connections.load(Ordering::Relaxed), base + 1);
    CLOCK.fetch_add(10, Ordering::Relaxed);
    // Second refusal: pause 11 to 15 s.
    sender.sync().await.unwrap();
    assert_eq!(relays[0].connections.load(Ordering::Relaxed), base + 2);
    CLOCK.fetch_add(10, Ordering::Relaxed);
    sender.sync().await.unwrap();
    assert_eq!(relays[0].connections.load(Ordering::Relaxed), base + 2);
    CLOCK.fetch_add(5, Ordering::Relaxed);
    sender.sync().await.unwrap();
    assert_eq!(relays[0].connections.load(Ordering::Relaxed), base + 3);
    assert_eq!(relays[0].events.lock().unwrap().len(), 1);
    // Let the kept connection close, so the next item must dial afresh.
    CLOCK.fetch_add(10, Ordering::Relaxed);
    wait_for(|| relays[0].publish_active.load(Ordering::Relaxed) == 0).await;
    // A later refusal starts again at the first step after that connect.
    relays[0].handshake.lock().unwrap().remaining = 1;
    queue_text(a.node(), b.id).await;
    sender.sync().await.unwrap();
    assert_eq!(relays[0].connections.load(Ordering::Relaxed), base + 4);
    CLOCK.fetch_add(10, Ordering::Relaxed);
    sender.sync().await.unwrap();
    assert_eq!(relays[0].connections.load(Ordering::Relaxed), base + 5);
    assert_eq!(relays[0].events.lock().unwrap().len(), 2);
    sender.stop().await;
}

#[tokio::test]
async fn a_kept_connection_is_only_shared_within_one_contact() {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    let mut c = Peer::new("c");
    a.start(&[&b, &c], &[]).await;
    b.start(&[&a], &[]).await;
    c.start(&[&a], &[]).await;
    let relays = [Mock::new().await];
    let mut sender = sender_for(&a, &[&b, &c], &relays, now);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    queue_text(a.node(), b.id).await;
    queue_text(a.node(), b.id).await;
    queue_text(a.node(), c.id).await;
    sender.sync().await.unwrap();
    assert_eq!(relays[0].events.lock().unwrap().len(), 3);
    // Two items for one contact share a socket; the other contact gets its own.
    assert_eq!(relays[0].publish_connections.load(Ordering::Relaxed), 2);
    sender.stop().await;
}

#[tokio::test]
async fn a_kept_connection_closes_when_idle_and_on_stop() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    queue_text(a.node(), b.id).await;
    sender.sync().await.unwrap();
    assert_eq!(relays[0].publish_active.load(Ordering::Relaxed), 1);
    // The 10 s idle time ends with no other work: the timer closes it.
    CLOCK.fetch_add(10, Ordering::Relaxed);
    wait_for(|| relays[0].publish_active.load(Ordering::Relaxed) == 0).await;
    // The next item therefore dials a new connection.
    let before = relays[0].publish_connections.load(Ordering::Relaxed);
    queue_text(a.node(), b.id).await;
    sender.sync().await.unwrap();
    assert_eq!(
        relays[0].publish_connections.load(Ordering::Relaxed),
        before + 1
    );
    assert_eq!(relays[0].publish_active.load(Ordering::Relaxed), 1);
    sender.stop().await;
    wait_for(|| relays[0].publish_active.load(Ordering::Relaxed) == 0).await;
}

#[tokio::test]
async fn a_dead_kept_connection_gets_one_redial_and_one_stored_event() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    // Every socket closes right after its first accepted event.
    relays[0].close_after.store(1, Ordering::Relaxed);
    // A real relay stores an event id once, even if the retry races in.
    relays[0].dedupe.store(true, Ordering::Relaxed);
    let (mut sender, _) = services(&a, &b, &relays, now);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    let mut ids = vec![];
    for _ in 0..6 {
        ids.push(queue_text(a.node(), b.id).await);
    }
    sender.sync().await.unwrap();
    // Each dead kept socket was replaced once; none was stored twice.
    assert_eq!(relays[0].events.lock().unwrap().len(), 6);
    assert_eq!(relays[0].publish_connections.load(Ordering::Relaxed), 6);
    for id in ids {
        assert_eq!(
            sender.status().messages[&id],
            MessageStatus::WaitingForRecipient
        );
    }
    sender.stop().await;
}

#[tokio::test]
async fn an_ordinary_connection_failure_keeps_its_backoff() {
    for kind in ["drop", "403", "closed"] {
        static CLOCK: AtomicU64 = AtomicU64::new(0);
        CLOCK.store(now(), Ordering::Relaxed);
        let (a, b) = peers().await;
        let relays = [Mock::new().await];
        let (mut sender, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
        sender
            .enable(settings(&relays, Default::default()))
            .await
            .unwrap();
        readers_connected(&relays).await;
        match kind {
            "drop" => relays[0].refusals.store(4, Ordering::Relaxed),
            "403" => {
                let mut h = relays[0].handshake.lock().unwrap();
                h.remaining = 1;
                h.status = 403;
            }
            _ => relays[0].drop_after.store(1, Ordering::Relaxed),
        }
        queue_text(a.node(), b.id).await;
        sender.sync().await.unwrap();
        let dialled = relays[0].connections.load(Ordering::Relaxed);
        relays[0].refusals.store(0, Ordering::Relaxed);
        // 30 s back-off with at most 20% jitter: nothing within 24 s.
        CLOCK.fetch_add(23, Ordering::Relaxed);
        sender.sync().await.unwrap();
        assert_eq!(
            relays[0].connections.load(Ordering::Relaxed),
            dialled,
            "{kind}"
        );
        // By 37 s the longest 36 s delay has passed and it dials again.
        CLOCK.fetch_add(14, Ordering::Relaxed);
        sender.sync().await.unwrap();
        assert_eq!(
            relays[0].connections.load(Ordering::Relaxed),
            dialled + 1,
            "{kind}"
        );
        sender.stop().await;
    }
}

#[tokio::test]
async fn two_relays_need_two_kept_connections_for_reuse() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await, Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, now);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    queue_text(a.node(), b.id).await;
    sender.sync().await.unwrap();
    assert!(
        relays
            .iter()
            .all(|r| r.publish_connections.load(Ordering::Relaxed) == 1)
    );
    queue_text(a.node(), b.id).await;
    sender.sync().await.unwrap();
    // Each item is written to both relays in turn, so one kept slot would make
    // the second item dial both again.
    assert!(
        relays
            .iter()
            .all(|r| r.publish_connections.load(Ordering::Relaxed) == 1)
    );
    sender.stop().await;
}

#[tokio::test]
async fn a_half_open_kept_connection_gets_five_seconds_then_one_redial() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, now);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    queue_text(a.node(), b.id).await;
    sender.sync().await.unwrap();
    assert_eq!(relays[0].publish_connections.load(Ordering::Relaxed), 1);
    // The kept socket stays open but stops answering.
    relays[0].silent.store(1, Ordering::Relaxed);
    queue_text(a.node(), b.id).await;
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(8), sender.sync())
        .await
        .expect("the 5 s deadline ends the reused attempt")
        .unwrap();
    assert!(started.elapsed() >= Duration::from_secs(4));
    assert_eq!(relays[0].publish_connections.load(Ordering::Relaxed), 2);
    sender.stop().await;
}

#[tokio::test]
async fn a_refused_redial_after_a_group_start_pauses_and_stays_uncancellable() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    hold_starts(&[&a, &b]);
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    gm::send(&a, group, "one").await;
    wait_for(|| !a.node().state.internet_group_rows().is_empty()).await;
    sender.sync().await.unwrap();
    assert!(!relays[0].events.lock().unwrap().is_empty());
    // The kept socket drops the next event without answering, and the redial
    // is refused with a 429.
    relays[0].drop_after.store(2, Ordering::Relaxed);
    {
        let mut h = relays[0].handshake.lock().unwrap();
        h.remaining = 1;
        h.status = 429;
    }
    let second = gm::send(&a, group, "two").await;
    wait_for(|| a.node().state.internet_group_rows().len() >= 2).await;
    sender.sync().await.unwrap();
    // The write already started, so the owner can no longer cancel that copy.
    let cancel = gm::request(
        &a,
        Request::GroupMessageCancel {
            group,
            message: second.clone(),
        },
    )
    .await;
    assert_eq!(cancel["cancelled"].as_u64(), Some(0));
    // It waits out the refusal pause and then writes, with no second charge visible.
    let dialled = relays[0].connections.load(Ordering::Relaxed);
    CLOCK.fetch_add(5, Ordering::Relaxed);
    sender.sync().await.unwrap();
    assert_eq!(relays[0].connections.load(Ordering::Relaxed), dialled);
    CLOCK.fetch_add(5, Ordering::Relaxed);
    sender.sync().await.unwrap();
    assert_eq!(relays[0].connections.load(Ordering::Relaxed), dialled + 1);
    sender.stop().await;
}

#[tokio::test]
async fn a_relay_refusing_for_an_hour_is_dialled_at_most_fourteen_times() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    readers_connected(&relays).await;
    relays[0].handshake.lock().unwrap().remaining = 1000;
    let response = a
        .node()
        .request(Request::Queue {
            reply: None,
            channel: None,
            to: b.id,
            message: "refused".into(),
            ttl_ms: 7_200_000,
        })
        .await;
    assert!(response.ok);
    for _ in 0..720 {
        CLOCK.fetch_add(5, Ordering::Relaxed);
        sender.sync().await.unwrap();
    }
    let dials = 1000 - relays[0].handshake.lock().unwrap().remaining;
    // Shortest pauses are 6,11,21,41,61,61,61,121,301,601 then 601: the 15th
    // dial is at 3689 s, so at most 14 fit in one hour.
    // Longest are 10,15,25,45,65,65,65,125,305,605 then 605: the 14th dial is
    // at 3140 s and the 15th at 3745 s, so at least 14 fit too.
    assert_eq!(dials, 14, "{dials} dials");
    sender.stop().await;
}

/// Two peers whose internet services read a real `StoreRoutes`, so a change of the
/// authorization store's revision is seen by `group_support` exactly as in a deployment.
async fn store_pair(
    relays: &[Mock],
) -> (
    Peer,
    Peer,
    InternetService,
    InternetService,
    TransportStore,
    TransportStore,
    Arc<crate::internet::authorized::StoreRoutes>,
) {
    use crate::internet::{authorized::StoreRoutes, service::Relay, url_policy::ApprovedRelay};
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    a.start_custom(vec![b.key], vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    let auth = |p: &Peer| {
        TransportStore::new(
            &p.dir.0.join("internet"),
            p.node().internet_state().internet_identity(),
        )
        .with_internet_groups(true)
    };
    let (sa, sb) = (auth(&a), auth(&b));
    sa.enroll().await.unwrap();
    sb.enroll().await.unwrap();
    sa.pin(b.key).await.unwrap();
    sb.pin(a.key).await.unwrap();
    // Canonical relay URLs for the descriptors, mapped to the local lab relay.
    let urls = vec!["wss://relay-a.org/".to_string()];
    let lab = crate::internet::service::Settings {
        relays: vec![Relay {
            address: ApprovedRelay::lab_named(&urls[0], relays[0].port),
            limits: Default::default(),
        }],
        selection: crate::internet::retry::RelaySelectionPolicy {
            custom_only: true,
            custom: urls.iter().cloned().collect(),
            defaults: Default::default(),
        },
        ..settings(&[], Default::default())
    };
    let da = sa
        .descriptor_export(b.key, urls.clone(), now())
        .await
        .unwrap();
    let db = sb
        .descriptor_export(a.key, urls.clone(), now())
        .await
        .unwrap();
    sa.descriptor_import(b.key, db, true, now()).await.unwrap();
    sb.descriptor_import(a.key, da, true, now()).await.unwrap();
    let rb = Arc::new(StoreRoutes::new(sb.clone()));
    let mut ia = InternetService::new(
        a.node(),
        Store::new(&a.dir.0.join("internet-journal"), *a.id.as_bytes()),
        Arc::new(StoreRoutes::new(sa.clone())),
        now,
    );
    let mut ib = InternetService::new(
        b.node(),
        Store::new(&b.dir.0.join("internet-journal"), *b.id.as_bytes()),
        rb.clone(),
        now,
    );
    ia.enable(lab.clone()).await.unwrap();
    ib.enable(lab).await.unwrap();
    wait_for(|| {
        a.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
            && b.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    (a, b, ia, ib, sa, sb, rb)
}

/// Install an endpoint on `b` that reads `rb`, without a relay reader, and keep its
/// policy generation alive for the caller.
fn install_endpoint(
    b: &Peer,
    rb: &Arc<crate::internet::authorized::StoreRoutes>,
) -> (
    Arc<crate::internet::endpoint::Endpoint>,
    crate::internet::relay_pool::RelayPool,
) {
    use crate::internet::{connector::ConnectorMode, endpoint::Endpoint, relay_pool::RelayPool};
    let pool = RelayPool::new(ConnectorMode::Direct, 1, "lab".into());
    let ep = Arc::new(Endpoint {
        #[cfg(test)]
        fail_group_commit: Default::default(),
        #[cfg(test)]
        dispatch_hook: Default::default(),
        node: b.node().internet_state(),
        store: Store::new(&b.dir.0.join("internet-journal"), *b.id.as_bytes()),
        routes: rb.clone(),
        version: rb.version(),
        policy: pool.token(),
        clock: now,
    });
    b.node().state.install_group_endpoint(&ep);
    (ep, pool)
}

/// The journal work a verified relay event for `packet` would carry.
async fn work_for(
    a: &Peer,
    sb: &TransportStore,
    packet: &pathweft_core::Envelope,
) -> crate::internet::journal::VerifiedWork {
    let sender = sb
        .snapshot(now())
        .await
        .unwrap()
        .peers
        .into_iter()
        .find(|p| p.sender_public_key == a.key)
        .expect("a route to a")
        .sender_transport_key;
    crate::internet::journal::VerifiedWork {
        outer: [7u8; 32],
        sender,
        packet: *packet.id.as_bytes(),
        hash: [8u8; 32],
        source: *packet.source.as_bytes(),
        message: *packet.id.as_bytes(),
        replay: serde_json::to_string(packet).unwrap(),
    }
}

/// The last event in `group`'s log, as a wire batch.
async fn latest_batch(from: &Peer, group: NodeId) -> Payload {
    let log = gm::request(from, Request::GroupExport { group, start: 0 }).await;
    let events: Vec<String> = serde_json::from_value(log["events"].clone()).unwrap();
    Payload::GroupEvents {
        group_id: group,
        events: vec![base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            hex::decode(events.last().unwrap()).unwrap(),
        )],
    }
}

/// One sealed group copy from `a`, captured before it is published: the caller has
/// stopped the reader and `a`'s membership starts are held, so only the copy is queued.
async fn captured_copy(a: &Peer, group: NodeId) -> pathweft_core::Envelope {
    hold_starts(&[a]);
    gm::send(a, group, "over the internet").await;
    wait_for(|| !a.node().state.internet_group_rows().is_empty()).await;
    a.node().state.internet_group_rows().pop().unwrap().packet
}

/// One sealed membership batch (`Inner::GroupEvents`) from `a` to `b`.
async fn captured_batch(a: &Peer, b: &Peer, group: NodeId) -> pathweft_core::Envelope {
    let batch = latest_batch(a, group).await;
    let prepared = a
        .node()
        .state
        .prepare_text(b.id, b.key, batch, &Destination::Direct)
        .await
        .unwrap();
    assert!(
        prepared.inner.is_some(),
        "membership batch is a Secure inner"
    );
    prepared.packet
}

#[tokio::test]
async fn a_group_copy_refused_on_a_stale_cache_is_retried_and_kept() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = captured_copy(&a, group).await;
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    assert!(b.node().state.internet_group(group, a.id));
    // A save that changes nothing routing-relevant leaves the cache behind the store.
    sb.pin(a.key).await.unwrap();
    assert!(!b.node().state.internet_group(group, a.id));
    // A direct receive is delayed, never silently dropped.
    let err = b
        .node()
        .state
        .receive_internet(packet.clone())
        .await
        .unwrap_err();
    assert!(
        err.downcast_ref::<crate::node::internet::RoutesStale>()
            .is_some(),
        "expected RoutesStale, got {err:?}"
    );
    assert!(gm::messages(&b, group).await.is_empty());
    // Through the real endpoint the stale work is refreshed and dispatched once.
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    journal.ingest(work, now(), ep.as_ref()).await.unwrap();
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    // The work is finished: recovery dispatches nothing again.
    journal.recover(ep.as_ref()).await.unwrap();
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    ia.stop().await;
}

#[tokio::test]
async fn a_group_copy_takes_the_batch_when_only_the_pre_lock_membership_read_was_stale() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = captured_batch(&a, &b, group).await;
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    // Unknown before the session lock, Allowed once it is held.
    b.node()
        .state
        .stale_membership_before_lock
        .store(true, Ordering::Relaxed);
    let before = b.node().status()["group_network"].clone();
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    journal.ingest(work, now(), ep.as_ref()).await.unwrap();
    b.node()
        .state
        .stale_membership_before_lock
        .store(false, Ordering::Relaxed);
    let after = b.node().status()["group_network"].clone();
    // The batch reached the group code, and it was not dropped as non-direct.
    assert_eq!(
        after["received"].as_u64().unwrap(),
        before["received"].as_u64().unwrap() + 1
    );
    assert_eq!(
        after["dropped"]["non_direct"],
        before["dropped"]["non_direct"]
    );
    ia.stop().await;
}

#[tokio::test]
async fn a_membership_batch_revoked_while_waiting_for_the_session_lock_stays_refused() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = captured_batch(&a, &b, group).await;
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    let before = b.node().status()["group_network"].clone();
    let messages = gm::messages(&b, group).await.len();
    // Allowed before the lock, revoked once it is held.
    b.node()
        .state
        .revoked_after_lock
        .store(true, Ordering::Relaxed);
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    let _ = journal.ingest(work, now(), ep.as_ref()).await;
    b.node()
        .state
        .revoked_after_lock
        .store(false, Ordering::Relaxed);
    let after = b.node().status()["group_network"].clone();
    assert_eq!(gm::messages(&b, group).await.len(), messages);
    assert_eq!(
        after["dropped"]["internet_unauthorized"]
            .as_u64()
            .unwrap_or(0),
        before["dropped"]["internet_unauthorized"]
            .as_u64()
            .unwrap_or(0)
            + 1
    );
    // Refused by the filter: it never reached the group receive path.
    assert_eq!(after["received"], before["received"]);
    ia.stop().await;
}

#[tokio::test]
async fn a_group_copy_for_a_downgraded_contact_is_not_accepted_on_retry() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = captured_copy(&a, group).await;
    let (_ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    assert!(b.node().state.internet_group(group, a.id));
    // A really lowers its group capability in the same window.
    let mut lower = sa.snapshot(now()).await.unwrap().bindings.remove(0).local;
    lower.sequence += 1;
    lower.capabilities = 1;
    let lower = lower.export(&a.node().state.identity, now()).unwrap();
    sb.descriptor_import(a.key, lower, true, now())
        .await
        .unwrap();
    assert!(!b.node().state.internet_group(group, a.id));
    // Stale first: delayed.
    let err = b
        .node()
        .state
        .receive_internet(packet.clone())
        .await
        .unwrap_err();
    assert!(
        err.downcast_ref::<crate::node::internet::RoutesStale>()
            .is_some()
    );
    assert!(gm::messages(&b, group).await.is_empty());
    // Fresh cache: the real refusal stays as it was, and it is counted.
    rb.refresh(now()).await.unwrap();
    // A refreshed route list has a new version: install the current endpoint,
    // otherwise the replaced worker is Unknown (a wait), not a refusal.
    let (_ep, _pool) = install_endpoint(&b, &rb);
    assert!(!b.node().state.internet_group(group, a.id));
    assert!(
        b.node()
            .state
            .receive_internet(packet)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(gm::messages(&b, group).await.is_empty());
    assert!(
        b.node().status()["group_network"]["dropped"]["internet_unauthorized"]
            .as_u64()
            .unwrap()
            >= 1
    );
    ia.stop().await;
}

#[tokio::test]
async fn a_membership_batch_on_a_stale_cache_is_retried_not_dropped() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let batch = latest_batch(&a, group).await;
    let packet = a.node().state.identity.seal(b.key, batch).unwrap();
    let (_ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    assert!(b.node().state.internet_membership(a.id));
    sb.pin(a.key).await.unwrap();
    assert!(!b.node().state.internet_membership(a.id));
    let err = b
        .node()
        .state
        .receive_internet(packet.clone())
        .await
        .unwrap_err();
    assert!(
        err.downcast_ref::<crate::node::internet::RoutesStale>()
            .is_some()
    );
    rb.refresh(now()).await.unwrap();
    assert!(b.node().state.internet_membership(a.id));
    let replies = b.node().state.receive_internet(packet).await.unwrap();
    assert!(
        !replies.is_empty(),
        "the membership batch was taken and receipted"
    );
    ia.stop().await;
}

#[tokio::test]
async fn a_group_receipt_request_on_a_stale_cache_is_retried_not_dropped() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = a
        .node()
        .state
        .identity
        .seal(
            b.key,
            Payload::GroupMsgReceiptRequest(pathweft_core::GroupMessageReceipt {
                group_id: group,
                message_id: Uuid::new_v4(),
            }),
        )
        .unwrap();
    let (_ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    sb.pin(a.key).await.unwrap();
    let err = b
        .node()
        .state
        .receive_internet(packet.clone())
        .await
        .unwrap_err();
    assert!(
        err.downcast_ref::<crate::node::internet::RoutesStale>()
            .is_some()
    );
    rb.refresh(now()).await.unwrap();
    assert!(b.node().state.receive_internet(packet).await.is_ok());
    ia.stop().await;
}

/// Run `f` between a dispatch's route refresh and its receive.
fn set_hook(
    ep: &crate::internet::endpoint::Endpoint,
    f: impl Fn() -> crate::internet::service::BoxFuture<'static, anyhow::Result<()>>
    + Send
    + Sync
    + 'static,
) {
    *ep.dispatch_hook.lock().unwrap() = Some(Box::new(f));
}

/// A hook that saves the same state `times` times (a harmless revision bump).
fn bump_hook(
    ep: &crate::internet::endpoint::Endpoint,
    store: TransportStore,
    peer: pathweft_core::PublicKey,
    times: usize,
) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let left = Arc::new(AtomicUsize::new(times));
    let count = left.clone();
    set_hook(ep, move || {
        let (store, count) = (store.clone(), count.clone());
        Box::pin(async move {
            if count.load(Ordering::SeqCst) > 0 {
                count.fetch_sub(1, Ordering::SeqCst);
                store.pin(peer).await?;
            }
            Ok(())
        })
    });
    left
}

#[tokio::test]
async fn one_harmless_save_in_the_window_keeps_the_copy_and_dispatch_succeeds() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = captured_copy(&a, group).await;
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    let left = bump_hook(&ep, sb.clone(), a.key, 1);
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    journal.ingest(work, now(), ep.as_ref()).await.unwrap();
    assert_eq!(left.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    ia.stop().await;
}

#[tokio::test]
async fn a_save_in_every_window_leaves_the_copy_pending_for_recovery() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = captured_copy(&a, group).await;
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    bump_hook(&ep, sb.clone(), a.key, usize::MAX);
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    // Two retries are not enough while every window moves the revision.
    // The ingest defers instead of erroring, so the reader stays connected.
    assert_eq!(
        journal.ingest(work, now(), ep.as_ref()).await.unwrap(),
        crate::internet::journal::Disposition::Held
    );
    assert!(gm::messages(&b, group).await.is_empty());
    // The entry is still pending. An entry failure no longer fails recovery, so
    // this pass returns Ok but delivers nothing; once the window is quiet,
    // recovery delivers it once.
    assert!(journal.recover(ep.as_ref()).await.is_ok());
    assert!(gm::messages(&b, group).await.is_empty());
    *ep.dispatch_hook.lock().unwrap() = None;
    journal.recover(ep.as_ref()).await.unwrap();
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    ia.stop().await;
}

#[tokio::test]
async fn a_group_copy_stale_on_every_retry_defers_stays_pending_and_recovers_once() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = captured_copy(&a, group).await;
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    bump_hook(&ep, sb.clone(), a.key, usize::MAX);
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    // A stale route list defers the copy (never a drop, never done); the
    // reader is not errored for a worker that is being replaced.
    assert_eq!(
        journal.ingest(work, now(), ep.as_ref()).await.unwrap(),
        crate::internet::journal::Disposition::Held
    );
    assert!(gm::messages(&b, group).await.is_empty());
    // With a steady route list the next recovery delivers exactly once.
    *ep.dispatch_hook.lock().unwrap() = None;
    journal.recover(ep.as_ref()).await.unwrap();
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    journal.recover(ep.as_ref()).await.unwrap();
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    ia.stop().await;
}

/// The endpoint itself went stale before dispatch (a harmless route-list
/// change bumped the routes version after this endpoint was installed, as at
/// a capability renewal). The dispatch must defer the copy pending for the
/// replacement worker -- not error the reader, which would close its
/// connection and back it off -- and recovery on a current endpoint then
/// delivers it exactly once. Without the deferral the ingest errors here.
#[tokio::test]
async fn a_copy_arriving_at_a_stale_endpoint_defers_and_recovers_once() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = captured_copy(&a, group).await;
    rb.refresh(now()).await.unwrap();
    let (ep, _pool) = install_endpoint(&b, &rb);
    // A harmless fingerprint change: A's descriptor gains a relay URL, so
    // the next refresh bumps the routes version past this endpoint's.
    let mut changed = sa.snapshot(now()).await.unwrap().bindings.remove(0).local;
    changed.sequence += 1;
    changed.relays.push("wss://relay-b.example.org/".into());
    let changed = changed.export(&a.node().state.identity, now()).unwrap();
    sb.descriptor_import(a.key, changed, true, now())
        .await
        .unwrap();
    rb.refresh(now()).await.unwrap();
    assert!(
        !ep.current(),
        "setup: the endpoint must be stale before dispatch"
    );
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    assert_eq!(
        journal.ingest(work, now(), ep.as_ref()).await.unwrap(),
        crate::internet::journal::Disposition::Held,
        "a stale endpoint defers the copy; it must not error the reader"
    );
    assert!(gm::messages(&b, group).await.is_empty());
    // The replacement worker (current endpoint) recovers it exactly once:
    // capabilities are unchanged, so the copy is still allowed.
    let (ep2, _pool2) = install_endpoint(&b, &rb);
    journal.recover(ep2.as_ref()).await.unwrap();
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    journal.recover(ep2.as_ref()).await.unwrap();
    assert_eq!(gm::messages(&b, group).await.len(), 1);
    ia.stop().await;
}

#[tokio::test]
async fn a_real_downgrade_in_the_window_is_never_accepted() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = captured_copy(&a, group).await;
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    let mut lower = sa.snapshot(now()).await.unwrap().bindings.remove(0).local;
    lower.sequence += 1;
    lower.capabilities = 1;
    let lower = lower.export(&a.node().state.identity, now()).unwrap();
    let once = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let (left, peer) = (once.clone(), a.key);
    let store = sb.clone();
    set_hook(&ep, move || {
        let (store, left, lower) = (store.clone(), left.clone(), lower.clone());
        Box::pin(async move {
            if left.swap(0, std::sync::atomic::Ordering::SeqCst) > 0 {
                store.descriptor_import(peer, lower, true, now()).await?;
            }
            Ok(())
        })
    });
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    // The downgrade changes the route version, so the worker is replaced, not the copy taken.
    assert_eq!(
        journal.ingest(work, now(), ep.as_ref()).await.unwrap(),
        crate::internet::journal::Disposition::Held
    );
    assert!(gm::messages(&b, group).await.is_empty());
    // A worker on the new routes refuses it for good and counts the refusal.
    let (ep2, _pool2) = install_endpoint(&b, &rb);
    journal.recover(ep2.as_ref()).await.unwrap();
    assert!(gm::messages(&b, group).await.is_empty());
    assert!(
        b.node().status()["group_network"]["dropped"]["internet_unauthorized"]
            .as_u64()
            .unwrap()
            >= 1
    );
    ia.stop().await;
}

#[tokio::test]
async fn one_harmless_save_in_the_window_keeps_a_membership_batch() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let batch = latest_batch(&a, group).await;
    let packet = a.node().state.identity.seal(b.key, batch).unwrap();
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    let left = bump_hook(&ep, sb.clone(), a.key, 1);
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    journal.ingest(work, now(), ep.as_ref()).await.unwrap();
    assert_eq!(left.load(std::sync::atomic::Ordering::SeqCst), 0);
    ia.stop().await;
}

/// A membership batch from `a` to `b`, taken by a direct internet receive whose
/// receipt reply is discarded (as if it were lost on the way back). Returns the
/// sealed packet and the batch's stored receipt id.
async fn taken_batch_with_lost_receipt(
    a: &Peer,
    b: &Peer,
    group: NodeId,
) -> (pathweft_core::Envelope, Uuid) {
    let packet = captured_batch(a, b, group).await;
    let replies = b
        .node()
        .state
        .receive_internet(packet.clone())
        .await
        .unwrap();
    assert!(
        !replies.is_empty(),
        "the first take is receipted (the reply is then dropped)"
    );
    let message_id = b
        .node()
        .state
        .group_network
        .receipt_for_envelope(a.id, packet.id)
        .expect("the taken batch stores its receipt");
    (packet, message_id)
}

/// The packets `b`'s endpoint holds for `a`.
async fn endpoint_packets_to(
    ep: &crate::internet::endpoint::Endpoint,
    a: &Peer,
) -> Vec<pathweft_core::Envelope> {
    ep.replies(vec![])
        .await
        .unwrap()
        .into_iter()
        .filter(|(packet, _, _)| packet.destination == a.id)
        .map(|(packet, _, _)| packet)
        .collect()
}

/// Assert the batch's receipt was sent again: `b`'s endpoint holds one Secure
/// packet for `a`, `a` accepts it as a secure receipt, and a direct duplicate
/// receive at `b` answers with the batch's stored receipt id.
async fn assert_batch_receipt_resent(
    a: &Peer,
    b: &Peer,
    ep: &crate::internet::endpoint::Endpoint,
    packet: &pathweft_core::Envelope,
    message_id: Uuid,
    known: &[Uuid],
) {
    let packets: Vec<_> = endpoint_packets_to(ep, a)
        .await
        .into_iter()
        .filter(|held| !known.contains(&held.id))
        .collect();
    assert_eq!(packets.len(), 1, "one re-sent receipt packet for a");
    assert!(
        matches!(
            a.node()
                .state
                .identity
                .open_authenticated(b.key, &packets[0]),
            Ok(Payload::Secure { .. })
        ),
        "the re-sent receipt travels as a Secure inner"
    );
    let before = a.node().status()["secure_receipts_received"]
        .as_u64()
        .unwrap_or(0);
    a.node()
        .state
        .receive_internet(packets[0].clone())
        .await
        .unwrap();
    assert_eq!(
        a.node().status()["secure_receipts_received"]
            .as_u64()
            .unwrap_or(0),
        before + 1,
        "a accepts the re-sent packet as a receipt"
    );
    let replies = b
        .node()
        .state
        .receive_internet(packet.clone())
        .await
        .unwrap();
    assert!(
        replies
            .iter()
            .any(|(_, receipt_for, _)| *receipt_for == Some(message_id)),
        "the duplicate answers with the stored batch receipt"
    );
}

#[tokio::test]
async fn a_taken_batch_resend_over_the_internet_is_receipted_again() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    let (packet, message_id) = taken_batch_with_lost_receipt(&a, &b, group).await;
    let known: Vec<Uuid> = endpoint_packets_to(&ep, &a)
        .await
        .iter()
        .map(|held| held.id)
        .collect();
    // The sender's same sealed copy comes again through the real endpoint: the
    // label is a duplicate, so nothing is decrypted, but the stored receipt is
    // answered again.
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    journal.ingest(work, now(), ep.as_ref()).await.unwrap();
    assert_batch_receipt_resent(&a, &b, &ep, &packet, message_id, &known).await;
    ia.stop().await;
}

#[tokio::test]
async fn a_taken_batch_resend_on_a_stale_cache_is_retried_and_receipted() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    let (packet, message_id) = taken_batch_with_lost_receipt(&a, &b, group).await;
    let known: Vec<Uuid> = endpoint_packets_to(&ep, &a)
        .await
        .iter()
        .map(|held| held.id)
        .collect();
    // The route cache goes stale between the endpoint's refresh and the
    // duplicate's membership answer: the answer is delayed, refreshed and
    // retried by the endpoint, then receipted.
    let left = bump_hook(&ep, sb.clone(), a.key, 1);
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    journal.ingest(work, now(), ep.as_ref()).await.unwrap();
    assert_eq!(left.load(Ordering::SeqCst), 0);
    assert_batch_receipt_resent(&a, &b, &ep, &packet, message_id, &known).await;
    ia.stop().await;
}

#[tokio::test]
async fn a_taken_batch_resend_from_a_revoked_contact_is_not_receipted() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    let (packet, _message_id) = taken_batch_with_lost_receipt(&a, &b, group).await;
    let known: Vec<Uuid> = endpoint_packets_to(&ep, &a)
        .await
        .iter()
        .map(|held| held.id)
        .collect();
    let before = b.node().status()["group_network"].clone();
    // Revoked once the session lock is held: the duplicate gets no answer, and
    // the refusal is counted as for a filtered batch.
    b.node()
        .state
        .revoked_after_lock
        .store(true, Ordering::Relaxed);
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    let _ = journal.ingest(work, now(), ep.as_ref()).await;
    b.node()
        .state
        .revoked_after_lock
        .store(false, Ordering::Relaxed);
    assert!(
        endpoint_packets_to(&ep, &a)
            .await
            .iter()
            .all(|held| known.contains(&held.id)),
        "no new packet for a"
    );
    let after = b.node().status()["group_network"].clone();
    assert_eq!(
        after["dropped"]["internet_unauthorized"]
            .as_u64()
            .unwrap_or(0),
        before["dropped"]["internet_unauthorized"]
            .as_u64()
            .unwrap_or(0)
            + 1
    );
    ia.stop().await;
}

/// A secure packet `from` mints for `to` directly on the ratchet (a step spent on
/// `from`'s side, nothing committed on `to`'s until it is delivered). Control
/// payloads have no `prepare_text` form, so the inner is encrypted here as the
/// receipt paths do.
async fn captured_secure(from: &Peer, to: &Peer, inner: Inner) -> pathweft_core::Envelope {
    let sessions = from.node().state.sessions.as_ref().unwrap();
    let guard = sessions.lock(to.id).await.unwrap();
    let now_ms = from.node().state.session_now_ms().unwrap();
    from.node()
        .state
        .ensure_session_locked(sessions, &guard, to.id, to.key, now_ms)
        .unwrap();
    let sealed = sessions
        .encrypt_locked(&guard, &inner.to_bytes().unwrap())
        .unwrap();
    from.node()
        .state
        .identity
        .seal(to.key, Payload::secure(&sealed.header, &sealed.ciphertext))
        .unwrap()
}

fn dropped_unauthorized(peer: &Peer) -> u64 {
    peer.node().status()["group_network"]["dropped"]["internet_unauthorized"]
        .as_u64()
        .unwrap_or(0)
}

fn live_log_row(from: &Peer, to: &Peer) -> outbox::Entry {
    let now_ms = outbox::now_ms().unwrap();
    from.node()
        .state
        .internet_log_rows()
        .into_iter()
        .find(|r| r.packet.destination == to.id && r.internet_log_live(now_ms))
        .expect("a live log row to the peer")
}

fn log_row_live(from: &Peer, packet_id: Uuid) -> bool {
    let now_ms = outbox::now_ms().unwrap();
    from.node()
        .state
        .internet_log_rows()
        .into_iter()
        .any(|r| r.packet.id == packet_id && r.internet_log_live(now_ms))
}

#[tokio::test]
async fn a_group_receipt_request_on_a_stale_cache_is_retried_and_answered_once() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let (_ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    let (_batch, receipt_id) = taken_batch_with_lost_receipt(&a, &b, group).await;
    let request = captured_secure(
        &a,
        &b,
        Inner::ReceiptRequest {
            message_id: receipt_id,
        },
    )
    .await;
    // The cache goes stale: the request is delayed, not answered and not consumed.
    sb.pin(a.key).await.unwrap();
    assert!(!b.node().state.internet_membership(a.id));
    let err = b
        .node()
        .state
        .receive_internet(request.clone())
        .await
        .unwrap_err();
    assert!(
        err.downcast_ref::<crate::node::internet::RoutesStale>()
            .is_some(),
        "expected RoutesStale, got {err:?}"
    );
    rb.refresh(now()).await.unwrap();
    assert!(b.node().state.internet_membership(a.id));
    let replies = b
        .node()
        .state
        .receive_internet(request.clone())
        .await
        .unwrap();
    assert_eq!(
        replies
            .iter()
            .filter(|(_, receipt_for, _)| *receipt_for == Some(receipt_id))
            .count(),
        1,
        "the stored group receipt is answered once: {replies:?}"
    );
    // A redelivery of the same request answers nothing again.
    let replies = b.node().state.receive_internet(request).await.unwrap();
    assert!(
        replies
            .iter()
            .all(|(_, receipt_for, _)| *receipt_for != Some(receipt_id)),
        "no second answer: {replies:?}"
    );
    ia.stop().await;
}

#[tokio::test]
async fn a_group_receipt_request_revoked_while_waiting_for_the_session_lock_is_refused() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, _sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let (_ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    let (_batch, receipt_id) = taken_batch_with_lost_receipt(&a, &b, group).await;
    let request = captured_secure(
        &a,
        &b,
        Inner::ReceiptRequest {
            message_id: receipt_id,
        },
    )
    .await;
    let before = dropped_unauthorized(&b);
    // Allowed before the lock, revoked once it is held: no answer, no effect, counted.
    b.node()
        .state
        .revoked_after_lock
        .store(true, Ordering::Relaxed);
    let replies = b
        .node()
        .state
        .receive_internet(request.clone())
        .await
        .unwrap();
    b.node()
        .state
        .revoked_after_lock
        .store(false, Ordering::Relaxed);
    assert!(
        replies
            .iter()
            .all(|(_, receipt_for, _)| *receipt_for != Some(receipt_id)),
        "no group receipt for a revoked contact: {replies:?}"
    );
    assert_eq!(dropped_unauthorized(&b), before + 1);
    // Nothing was committed: the same packet is answered once the hook clears.
    let replies = b.node().state.receive_internet(request).await.unwrap();
    assert_eq!(
        replies
            .iter()
            .filter(|(_, receipt_for, _)| *receipt_for == Some(receipt_id))
            .count(),
        1,
        "the unconsumed request is answered after the refusal: {replies:?}"
    );
    ia.stop().await;
}

#[tokio::test]
async fn a_personal_receipt_request_on_a_stale_cache_is_answered_not_delayed() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    ib.stop().await;
    let id = queue_text(a.node(), b.id).await;
    ia.stop().await;
    let text = a
        .node()
        .state
        .internet_rows()
        .into_iter()
        .find(|r| r.message_id() == id)
        .expect("the queued personal text row")
        .packet;
    let (_ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    b.node().state.receive_internet(text).await.unwrap();
    let request = captured_secure(&a, &b, Inner::ReceiptRequest { message_id: id }).await;
    // Stale, but the request names a personal text, not a group receipt: never delayed.
    sb.pin(a.key).await.unwrap();
    assert!(!b.node().state.internet_membership(a.id));
    let replies = b.node().state.receive_internet(request).await.unwrap();
    assert_eq!(
        replies
            .iter()
            .filter(|(_, receipt_for, _)| *receipt_for == Some(id))
            .count(),
        1,
        "the personal receipt is answered at once: {replies:?}"
    );
}

#[tokio::test]
async fn a_log_receipt_on_a_stale_cache_is_retried_and_confirmed_once() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, sa, _sb, _rb) = store_pair(&relays).await;
    ia.stop().await;
    ib.stop().await;
    let _group = offline_group_with_rows(&a, &[&b]).await;
    let ra = std::sync::Arc::new(crate::internet::authorized::StoreRoutes::new(sa.clone()));
    ra.refresh(now()).await.unwrap();
    let (_ep, _pool) = install_endpoint(&a, &ra);
    assert!(a.node().state.internet_membership(b.id));
    let row = live_log_row(&a, &b);
    let (row_packet, row_id) = (row.packet.id, row.message_id());
    let receipt = captured_secure(&b, &a, Inner::Receipt { message_id: row_id }).await;
    // Stale: delayed with nothing confirmed and nothing committed.
    sa.pin(b.key).await.unwrap();
    assert!(!a.node().state.internet_membership(b.id));
    let err = a
        .node()
        .state
        .receive_internet(receipt.clone())
        .await
        .unwrap_err();
    assert!(
        err.downcast_ref::<crate::node::internet::RoutesStale>()
            .is_some(),
        "expected RoutesStale, got {err:?}"
    );
    assert!(log_row_live(&a, row_packet), "the row is still waiting");
    ra.refresh(now()).await.unwrap();
    a.node()
        .state
        .receive_internet(receipt.clone())
        .await
        .unwrap();
    assert!(!log_row_live(&a, row_packet), "the row is confirmed");
    // Once only: a redelivery changes nothing.
    a.node().state.receive_internet(receipt).await.unwrap();
    assert!(!log_row_live(&a, row_packet));
}

#[tokio::test]
async fn a_log_receipt_revoked_while_waiting_for_the_session_lock_is_refused() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, sa, _sb, _rb) = store_pair(&relays).await;
    ia.stop().await;
    ib.stop().await;
    let _group = offline_group_with_rows(&a, &[&b]).await;
    let ra = std::sync::Arc::new(crate::internet::authorized::StoreRoutes::new(sa.clone()));
    ra.refresh(now()).await.unwrap();
    let (_ep, _pool) = install_endpoint(&a, &ra);
    let row = live_log_row(&a, &b);
    let (row_packet, row_id) = (row.packet.id, row.message_id());
    let receipt = captured_secure(&b, &a, Inner::Receipt { message_id: row_id }).await;
    let before = dropped_unauthorized(&a);
    a.node()
        .state
        .revoked_after_lock
        .store(true, Ordering::Relaxed);
    a.node()
        .state
        .receive_internet(receipt.clone())
        .await
        .unwrap();
    a.node()
        .state
        .revoked_after_lock
        .store(false, Ordering::Relaxed);
    assert!(log_row_live(&a, row_packet), "nothing was confirmed");
    assert_eq!(dropped_unauthorized(&a), before + 1);
    // Nothing was committed: the same packet confirms once the hook clears.
    a.node().state.receive_internet(receipt).await.unwrap();
    assert!(!log_row_live(&a, row_packet), "confirmed on the retry");
}

#[tokio::test]
async fn a_personal_receipt_on_a_stale_cache_is_confirmed_not_delayed() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, sa, _sb, _rb) = store_pair(&relays).await;
    ib.stop().await;
    let id = queue_text(a.node(), b.id).await;
    ia.stop().await;
    let ra = std::sync::Arc::new(crate::internet::authorized::StoreRoutes::new(sa.clone()));
    ra.refresh(now()).await.unwrap();
    let (_ep, _pool) = install_endpoint(&a, &ra);
    assert!(a.node().state.internet_membership(b.id));
    let receipt = captured_secure(&b, &a, Inner::Receipt { message_id: id }).await;
    // Stale, but a personal receipt does no group work: confirmed at once.
    sa.pin(b.key).await.unwrap();
    assert!(!a.node().state.internet_membership(b.id));
    a.node().state.receive_internet(receipt).await.unwrap();
    assert_eq!(owner_state(a.node(), id), "delivered");
}

#[tokio::test]
async fn a_duplicate_batch_receipt_survives_the_cache_staling_after_the_lock() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, _sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let (_ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    let (packet, message_id) = taken_batch_with_lost_receipt(&a, &b, group).await;
    // Unknown before the lock is taken is not what happens here: the answer under
    // the lock is Allowed, and only afterwards does the cache read as stale. The
    // duplicate's receipt must still go out (decided once, under the lock).
    b.node()
        .state
        .stale_membership_before_lock
        .store(true, Ordering::Relaxed);
    let replies = b.node().state.receive_internet(packet).await.unwrap();
    b.node()
        .state
        .stale_membership_before_lock
        .store(false, Ordering::Relaxed);
    assert!(
        replies
            .iter()
            .any(|(_, receipt_for, _)| *receipt_for == Some(message_id)),
        "the duplicate is receipted despite the post-lock stale cache: {replies:?}"
    );
    ia.stop().await;
}

#[tokio::test]
async fn internet_groups_off_with_a_replaced_endpoint_is_refused_at_once() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, _sb, _rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let packet = captured_batch(&a, &b, group).await;
    let off = TransportStore::new(
        &b.dir.0.join("internet-off"),
        b.node().internet_state().internet_identity(),
    )
    .with_internet_groups(false);
    let off_routes = std::sync::Arc::new(crate::internet::authorized::StoreRoutes::new(off));
    let (ep, pool) = install_endpoint(&b, &off_routes);
    // Dropping the pool replaces the worker: the endpoint is no longer current.
    drop(pool);
    assert!(!ep.current());
    assert_eq!(
        b.node().state.internet_membership_answer(a.id),
        crate::internet::service::RouteAnswer::Refused,
        "groups off refuses even on a replaced endpoint"
    );
    let before = dropped_unauthorized(&b);
    let replies = b.node().state.receive_internet(packet).await.unwrap();
    assert!(
        replies.is_empty(),
        "refused at once, not delayed as stale: {replies:?}"
    );
    assert_eq!(dropped_unauthorized(&b), before + 1);
    ia.stop().await;
}

#[tokio::test]
async fn a_group_copy_revoked_while_waiting_for_the_session_lock_stays_refused() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, sa, sb, rb) = store_pair(&relays).await;
    let group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    // A group TEXT copy as a Secure inner (the captured packet already is one).
    let packet = captured_copy(&a, group).await;
    assert!(
        matches!(
            b.node()
                .state
                .identity
                .open_authenticated(a.key, &packet)
                .unwrap(),
            Payload::Secure { .. }
        ),
        "the text copy travels as a Secure inner"
    );
    let (ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    assert!(b.node().state.internet_group(group, a.id));
    let before = dropped_unauthorized(&b);
    // A real downgrade lands between the endpoint's refresh and the receive.
    let mut lower = sa.snapshot(now()).await.unwrap().bindings.remove(0).local;
    lower.sequence += 1;
    lower.capabilities = 1;
    let lower = lower.export(&a.node().state.identity, now()).unwrap();
    let once = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let (left, peer) = (once.clone(), a.key);
    let store = sb.clone();
    set_hook(&ep, move || {
        let (store, left, lower) = (store.clone(), left.clone(), lower.clone());
        Box::pin(async move {
            if left.swap(0, std::sync::atomic::Ordering::SeqCst) > 0 {
                store.descriptor_import(peer, lower, true, now()).await?;
            }
            Ok(())
        })
    });
    let journal = crate::internet::journal::WorkJournal::new(ep.store.clone());
    let work = work_for(&a, &sb, &packet).await;
    assert_eq!(
        journal.ingest(work, now(), ep.as_ref()).await.unwrap(),
        crate::internet::journal::Disposition::Held
    );
    assert!(gm::messages(&b, group).await.is_empty());
    rb.refresh(now()).await.unwrap();
    let (ep2, _pool2) = install_endpoint(&b, &rb);
    journal.recover(ep2.as_ref()).await.unwrap();
    assert!(gm::messages(&b, group).await.is_empty());
    assert_eq!(dropped_unauthorized(&b), before + 1);
    ia.stop().await;
}

#[tokio::test]
async fn a_log_receipt_is_confirmed_when_the_cache_goes_stale_after_the_filter() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, sa, _sb, _rb) = store_pair(&relays).await;
    ia.stop().await;
    ib.stop().await;
    let _group = offline_group_with_rows(&a, &[&b]).await;
    let ra = std::sync::Arc::new(crate::internet::authorized::StoreRoutes::new(sa.clone()));
    ra.refresh(now()).await.unwrap();
    let (_ep, _pool) = install_endpoint(&a, &ra);
    assert!(a.node().state.internet_membership(b.id));
    let row = live_log_row(&a, &b);
    let (row_packet, row_id) = (row.packet.id, row.message_id());
    let receipt = captured_secure(&b, &a, Inner::Receipt { message_id: row_id }).await;
    // Allowed when the filter takes the answer under the lock, Unknown from
    // the next read on: the confirmation must use the filter's decision,
    // not ask again and lose the receipt to the commit.
    a.node()
        .state
        .stale_membership_after_filter
        .store(true, Ordering::Relaxed);
    a.node().state.receive_internet(receipt).await.unwrap();
    a.node()
        .state
        .stale_membership_after_filter
        .store(false, Ordering::Relaxed);
    assert!(
        !log_row_live(&a, row_packet),
        "the log row is confirmed on the filter's answer"
    );
}

#[tokio::test]
async fn a_session_start_on_an_unknown_answer_takes_the_paced_lane() {
    let relays = [Mock::new().await];
    let (a, b, mut ia, mut ib, _sa, sb, rb) = store_pair(&relays).await;
    let _group = offline_group(&a, &[&b]).await;
    ib.stop().await;
    let (_ep, _pool) = install_endpoint(&b, &rb);
    rb.refresh(now()).await.unwrap();
    assert!(b.node().state.internet_membership(a.id));
    assert!(!b.node().state.group_network.peer_established(a.id));
    let prepared = a
        .node()
        .state
        .prepare_text(
            b.id,
            b.key,
            Payload::Text {
                reply: None,
                text: "lane".into(),
            },
            &Destination::Direct,
        )
        .await
        .unwrap();
    assert!(prepared.inner.is_some(), "the text is a Secure inner");
    let started_before = b.events_named("session_started").len();
    // Unknown (stale cache) when the session-start lane is chosen: the
    // paced lane, not the established lane.
    sb.pin(a.key).await.unwrap();
    assert_eq!(
        b.node().state.internet_membership_answer(a.id),
        crate::internet::service::RouteAnswer::Unknown
    );
    b.node()
        .state
        .receive_internet(prepared.packet)
        .await
        .unwrap();
    assert_eq!(
        b.events_named("session_started").len(),
        started_before + 1,
        "this receive started the session (the lane ran)"
    );
    assert!(
        !b.node().state.group_network.peer_established(a.id),
        "the paced lane ran, not session_established"
    );
    ia.stop().await;
}

// ---- Automatic internet setup between existing contacts (D-95) ----

use crate::internet::offers::OfferPolicy as SetupPolicy;

const OFFER_RELAY: &str = "wss://relay-a.org/";

fn setup_policy() -> SetupPolicy {
    SetupPolicy {
        ready: true,
        advertised: vec![OFFER_RELAY.into()],
        default_allowed: vec![OFFER_RELAY.into()],
        stopped: vec![],
    }
}

async fn offer_store(peer: &Peer, other: &Peer, policy: SetupPolicy) -> TransportStore {
    let store = TransportStore::new(
        &peer.dir.0.join("internet"),
        peer.node().internet_state().internet_identity(),
    );
    store.enroll().await.unwrap();
    store.pin(other.key).await.unwrap();
    peer.node().internet_state().attach_internet(store.clone());
    store.set_offer_policy(policy);
    store
}

/// Both peers nearby with secure sessions established (one text each way,
/// delivered), stores enrolled and pinned, and both sides' setup policy
/// as given.
async fn offer_pair(
    ap: SetupPolicy,
    bp: SetupPolicy,
) -> (Peer, Peer, TransportStore, TransportStore) {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    b.start_direct(&[&a], true).await;
    a.start_direct(&[&b], true).await;
    wait_for(|| {
        a.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
            && b.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    let id = queue_text(a.node(), b.id).await;
    wait_for(|| owner_state(a.node(), id) == "delivered").await;
    let id = queue_text(b.node(), a.id).await;
    wait_for(|| owner_state(b.node(), id) == "delivered").await;
    let sa = offer_store(&a, &b, ap).await;
    let sb = offer_store(&b, &a, bp).await;
    (a, b, sa, sb)
}

async fn wait_bindings(store: &TransportStore, count: usize) {
    timeout(Duration::from_secs(12), async {
        while store.snapshot(now()).await.unwrap().bindings.len() < count {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn both_on_and_nearby_exchange_descriptors_with_no_tap() {
    let (a, b, sa, sb) = offer_pair(setup_policy(), setup_policy()).await;
    let bubbles_before = (bubbles(&a), bubbles(&b));
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 1);
    wait_bindings(&sa, 1).await;
    wait_bindings(&sb, 1).await;
    // No chat bubble was made of it, and the offers took no outbox room.
    assert_eq!((bubbles(&a), bubbles(&b)), bubbles_before);
    // Not again after success, from either side.
    sleep(Duration::from_millis(300)).await;
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 0);
    assert_eq!(b.node().internet_offer_tick().await.unwrap(), 0);
    let sent_a = a.events_named("internet_offer_sent").len();
    let sent_b = b.events_named("internet_offer_sent").len();
    assert!((1..=2).contains(&sent_a), "a sent {sent_a}");
    assert!((1..=2).contains(&sent_b), "b sent {sent_b}");
}

#[tokio::test]
async fn simultaneous_offers_converge_without_ping_pong() {
    let (a, b, sa, sb) = offer_pair(setup_policy(), setup_policy()).await;
    let (ra, rb) = tokio::join!(
        a.node().internet_offer_tick(),
        b.node().internet_offer_tick()
    );
    assert!(ra.unwrap() >= 1 && rb.unwrap() >= 1);
    wait_bindings(&sa, 1).await;
    wait_bindings(&sb, 1).await;
    sleep(Duration::from_millis(500)).await;
    let (na, nb) = (
        a.events_named("internet_offer_sent").len(),
        b.events_named("internet_offer_sent").len(),
    );
    assert!(na <= 2 && nb <= 2, "ping-pong: {na}/{nb}");
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 0);
    assert_eq!(b.node().internet_offer_tick().await.unwrap(), 0);
}

#[tokio::test]
async fn offer_to_a_phone_with_internet_off_is_remembered_and_used_later() {
    let (a, b, sa, sb) = offer_pair(setup_policy(), SetupPolicy::default()).await;
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 1);
    // b remembers one offer, imports nothing, contacts no relay, answers nothing.
    timeout(Duration::from_secs(12), async {
        while sb.snapshot(now()).await.unwrap().pending_offers.is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    sleep(Duration::from_millis(300)).await;
    let snap = sb.snapshot(now()).await.unwrap();
    assert!(snap.bindings.is_empty());
    assert!(snap.subscriptions.is_empty());
    assert_eq!(b.events_named("internet_offer_sent").len(), 0);
    // a's retry is on its schedule, not a storm.
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 0);
    // b turns internet chat on: the remembered offer is used at once.
    sb.set_offer_policy(setup_policy());
    assert_eq!(b.node().internet_offer_tick().await.unwrap(), 0);
    wait_bindings(&sb, 1).await;
    wait_bindings(&sa, 1).await;
}

#[tokio::test]
async fn stopped_contact_is_not_set_up_again_until_the_user_asks() {
    let (a, b, sa, sb) = offer_pair(setup_policy(), setup_policy()).await;
    // b's owner taps Stop for a.
    sb.revoke_contact(a.key, false).await.unwrap();
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 1);
    sleep(Duration::from_millis(400)).await;
    assert!(sb.snapshot(now()).await.unwrap().bindings.is_empty());
    assert!(sb.snapshot(now()).await.unwrap().pending_offers.is_empty());
    assert_eq!(sb.snapshot(now()).await.unwrap().stopped, vec![a.key]);
    // b's owner taps Set up: setup now runs and both sides activate.
    assert!(b.node().internet_offer_setup_now(a.key).await.unwrap());
    wait_bindings(&sb, 1).await;
    wait_bindings(&sa, 1).await;
}

#[tokio::test]
async fn blocked_contact_gets_no_offer_and_its_offer_is_dropped() {
    let (a, b, sa, sb) = offer_pair(setup_policy(), setup_policy()).await;
    let blocked = a
        .node()
        .request(Request::ContactBlock { contact: b.id })
        .await;
    assert!(blocked.ok, "{:?}", blocked.error);
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 0);
    // b still tries; a drops it because b is blocked there.
    assert_eq!(b.node().internet_offer_tick().await.unwrap(), 1);
    sleep(Duration::from_millis(400)).await;
    assert!(sa.snapshot(now()).await.unwrap().bindings.is_empty());
    assert!(sb.snapshot(now()).await.unwrap().bindings.is_empty());
}

#[tokio::test]
async fn forgotten_contact_gets_no_setup_afterwards() {
    let (a, b, sa, sb) = offer_pair(setup_policy(), setup_policy()).await;
    let forgotten = a
        .node()
        .request(Request::ContactForget { contact: b.id })
        .await;
    assert!(forgotten.ok, "{:?}", forgotten.error);
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 0);
    // b still tries; a has forgotten b and drops the offer.
    assert_eq!(b.node().internet_offer_tick().await.unwrap(), 1);
    sleep(Duration::from_millis(400)).await;
    assert!(sa.snapshot(now()).await.unwrap().bindings.is_empty());
    assert_eq!(sa.snapshot(now()).await.unwrap().stopped, vec![b.key]);
    let _ = sb;
}

#[tokio::test]
async fn custom_relay_offer_waits_for_consent_and_contacts_nothing() {
    let custom_only = SetupPolicy {
        ready: true,
        advertised: vec![OFFER_RELAY.into()],
        default_allowed: vec![],
        stopped: vec![],
    };
    let (a, _b, sa, sb) = offer_pair(setup_policy(), custom_only).await;
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 1);
    timeout(Duration::from_secs(12), async {
        while sb.snapshot(now()).await.unwrap().proposed.is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let snap = sb.snapshot(now()).await.unwrap();
    assert_eq!(snap.proposed, vec![a.key]);
    assert!(snap.bindings.is_empty());
    assert!(snap.subscriptions.is_empty(), "custom relay not contacted");
    assert_eq!(sb.relay_updates(now()).await.unwrap().len(), 1);
    // The existing relay-change consent approves it.
    assert!(
        sb.relay_update_decide(a.key, true, now())
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(sb.snapshot(now()).await.unwrap().bindings.len(), 1);
    let _ = sa;
}

#[tokio::test]
async fn unknown_inner_kind_is_malformed_no_reset_no_receipt_session_intact() {
    let (a, b, sa, sb) = offer_pair(setup_policy(), setup_policy()).await;
    let bubbles_before = bubbles(&b);
    // A secure message whose inner kind this version does not know: the
    // same receive path an older receiver takes for InternetOffer.
    let sessions = a.node().state.sessions.as_ref().unwrap();
    let sealed = {
        let guard = sessions.lock(b.id).await.unwrap();
        sessions
            .encrypt_locked(&guard, br#"{"kind":"future_kind","x":1}"#)
            .unwrap()
    };
    let packet = a
        .node()
        .state
        .identity
        .seal(b.key, Payload::secure(&sealed.header, &sealed.ciphertext))
        .unwrap();
    a.node().state.originate(packet, None).await.unwrap();
    wait_for(|| b.node().status()["undecryptable"].as_u64().unwrap_or(0) >= 1).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        b.node().status()["resets_sent"].as_u64(),
        Some(0),
        "no reset"
    );
    assert_eq!(
        a.node().status()["resets_sent"].as_u64(),
        Some(0),
        "no reset"
    );
    assert_eq!(bubbles(&b), bubbles_before, "nothing stored, no receipt");
    // The session is undisturbed: a normal text still goes through, and
    // the offer exchange still completes afterwards.
    let id = queue_text(a.node(), b.id).await;
    wait_for(|| owner_state(a.node(), id) == "delivered").await;
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 1);
    wait_bindings(&sa, 1).await;
    wait_bindings(&sb, 1).await;
}

#[tokio::test]
async fn offer_to_unenrolled_phone_commits_ratchet_and_activates_after_enroll() {
    let mut a = Peer::new("a");
    let mut b = Peer::new("b");
    b.start_direct(&[&a], true).await;
    a.start_direct(&[&b], true).await;
    wait_for(|| {
        a.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
            && b.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    let id = queue_text(a.node(), b.id).await;
    wait_for(|| owner_state(a.node(), id) == "delivered").await;
    let id = queue_text(b.node(), a.id).await;
    wait_for(|| owner_state(b.node(), id) == "delivered").await;
    let sa = offer_store(&a, &b, setup_policy()).await;
    // b's store is attached but not enrolled yet.
    let sb = TransportStore::new(
        &b.dir.0.join("internet"),
        b.node().internet_state().internet_identity(),
    );
    b.node().internet_state().attach_internet(sb.clone());
    sb.set_offer_policy(setup_policy());
    assert_eq!(a.node().internet_offer_tick().await.unwrap(), 1);
    sleep(Duration::from_millis(300)).await;
    // The ratchet committed cleanly: no rejection, and the next chat
    // message still goes through.
    assert_eq!(b.node().status()["resets_sent"].as_u64(), Some(0));
    let id = queue_text(a.node(), b.id).await;
    wait_for(|| owner_state(a.node(), id) == "delivered").await;
    // Enrolling and activating uses the remembered offer at once.
    sb.enroll().await.unwrap();
    sb.pin(a.key).await.unwrap();
    assert_eq!(b.node().internet_offer_tick().await.unwrap(), 0);
    wait_bindings(&sb, 1).await;
    wait_bindings(&sa, 1).await;
}

#[tokio::test]
async fn internet_offer_by_mailbox_pickup_is_ignored_and_never_answered() {
    let (a, b, sa, sb) = offer_pair(setup_policy(), setup_policy()).await;
    let record = sa
        .descriptor_export(b.key, vec![OFFER_RELAY.into()], now())
        .await
        .unwrap();
    let sessions = a.node().state.sessions.as_ref().unwrap();
    let offer = Inner::InternetOffer {
        id: Uuid::new_v4(),
        record,
        answer: false,
    };
    let plaintext = offer.to_bytes().unwrap();
    let sealed = {
        let guard = sessions.lock(b.id).await.unwrap();
        sessions.encrypt_locked(&guard, &plaintext).unwrap()
    };
    let payload = Payload::secure(&sealed.header, &sealed.ciphertext);
    let packet = a
        .node()
        .state
        .identity
        .seal(b.key, payload.clone())
        .unwrap();
    // Mailbox pickup accepts secure transport with no endpoint, exactly
    // as `pickup_mailbox_page` does.
    let outcome = b
        .node()
        .state
        .accept_secure_transport(a.key, &packet, &payload, None, None, None)
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            SecureOutcome::Done {
                answer: None,
                ack_due: None,
                ..
            }
        ),
        "mailbox pickup ignores the offer"
    );
    sleep(Duration::from_millis(300)).await;
    assert_eq!(b.events_named("internet_offer_sent").len(), 0);
    let snap = sb.snapshot(now()).await.unwrap();
    assert!(snap.bindings.is_empty());
    assert!(snap.pending_offers.is_empty());
    assert!(sa.snapshot(now()).await.unwrap().bindings.is_empty());
}

/// Queue a test message of the delivery check (D-94), as its pass does.
async fn queue_test(node: &Node, to: NodeId) {
    node.state
        .check_queue(to, "x".into(), 86_400_000)
        .await
        .unwrap();
}

async fn queue_long_text(node: &Node, to: NodeId) {
    let response = node
        .request(Request::Queue {
            reply: None,
            channel: None,
            to,
            message: "x".repeat(500),
            ttl_ms: 60_000,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
}

/// The places, in the order the relay took them, of the events that carry the long text.
fn long_events(relay: &Mock) -> Vec<usize> {
    let sizes: Vec<usize> = relay
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|event| event["content"].as_str().unwrap().len())
        .collect();
    let largest = *sizes.iter().max().unwrap();
    (0..sizes.len()).filter(|i| sizes[*i] == largest).collect()
}

/// E-95: the person's own message is published before test messages queued earlier.
#[tokio::test]
async fn an_own_message_is_published_before_waiting_test_messages() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, now);
    for _ in 0..3 {
        queue_test(a.node(), b.id).await;
    }
    queue_long_text(a.node(), b.id).await;
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert!(relays[0].events.lock().unwrap().len() >= 4);
    assert_eq!(long_events(&relays[0]), [0]);
    sender.stop().await;
}

/// E-95: one written while test messages are going out goes next, not after all of them.
#[tokio::test]
async fn an_own_message_written_during_a_pass_holds_the_test_messages_back() {
    let (a, b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, _) = services(&a, &b, &relays, now);
    for _ in 0..3 {
        queue_test(a.node(), b.id).await;
    }
    relays[0].slow_ms.store(500, Ordering::Relaxed);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    let (pass, ()) = tokio::join!(sender.sync(), async {
        wait_for(|| !relays[0].events.lock().unwrap().is_empty()).await;
        queue_long_text(a.node(), b.id).await;
    });
    pass.unwrap();
    relays[0].slow_ms.store(0, Ordering::Relaxed);
    sender.sync().await.unwrap();
    assert!(relays[0].events.lock().unwrap().len() >= 4);
    assert_eq!(long_events(&relays[0]), [1]);
    sender.stop().await;
}

/// 0.3.23: a long personal text goes over the internet relays as ordinary parts, in order.
#[tokio::test]
async fn a_long_text_goes_over_mock_relays_as_parts_in_order() {
    let (mut a, mut b) = peers().await;
    let relays = [Mock::new().await];
    let (mut sender, mut receiver) = services(&a, &b, &relays, now);
    let mut text = String::new();
    while text.len() < 1500 {
        text.push_str("alpha beta gamma ");
    }
    let text = text.trim_end().to_owned();
    let parts = crate::text_split::split_text(&text).unwrap();
    assert!(parts.len() >= 3);
    let queued = a
        .node()
        .request(Request::Queue {
            channel: None,
            to: b.id,
            reply: None,
            message: text,
            ttl_ms: 600_000,
        })
        .await;
    assert!(queued.ok, "{:?}", queued.error);
    assert_eq!(queued.result.unwrap()["parts"], parts.len());
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    receiver
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    timeout(Duration::from_secs(30), async {
        loop {
            sender.sync().await.unwrap();
            receiver.sync().await.unwrap();
            if bubbles(&b) == parts.len() {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the parts did not all arrive over the mock relay"));
    assert_eq!(super::long_text::received_texts(&b, a.id), parts);
    receiver.stop().await;
    sender.stop().await;
    a.stop().await;
    b.stop().await;
}

/// E-123 (3): eight offline internet contacts holding all Hello offer slots must yield the oldest
/// slot to a reachable contact when it needs an offer, and the evicted offline internet contact
/// must not thrash back into the outbox on subsequent driver passes.
#[tokio::test]
async fn eight_offline_internet_contacts_yield_to_reachable_contact_without_thrashing() {
    let relays = [Mock::new().await];
    let mut a = Peer::new("a");
    let mut c = Peer::new("c");
    let offline: Vec<Peer> = (0..HELLO_MAX_LIVE)
        .map(|i| Peer::new(&format!("off{i}")))
        .collect();
    c.start_custom(
        vec![a.key],
        vec![Route {
            destination: a.id,
            via: a.addr,
            expected_peer: None,
        }],
        false,
    )
    .await;
    // First give C an offered & confirmed key on A while C has changing keys off, so C has
    // `never_offered() == false` and `peer_speaks_protocol == false`.
    a.start_direct(&[&c], true).await;
    wait_for(|| {
        c.node().status()["hello_ignored"] == 1
            && a.node()
                .state
                .sessions
                .as_ref()
                .unwrap()
                .view(c.id)
                .newest_acked
            && a.node()
                .state
                .outbox
                .lock()
                .unwrap()
                .hello_entries(outbox::now_ms().unwrap())
                .is_empty()
    })
    .await;
    a.stop().await;

    // Restart A with the 8 offline internet contacts + C, all without nearby routes initially.
    let mut contacts: Vec<PublicKey> = offline.iter().map(|p| p.key).collect();
    contacts.push(c.key);
    a.start_custom(contacts, Vec::new(), true).await;
    a.node()
        .state
        .hello_preempt_min_age_ms
        .store(0, Ordering::Relaxed);

    // Wire valid internet routes for all 8 offline contacts so `internet_direct_allowed` is true
    // for every one of them even though none of them is online.
    let pairs: Vec<(PeerRoute, Target)> = offline
        .iter()
        .map(|peer| {
            let (secret, remote) = TransportMasterSecret::generate()
                .derive(a.id, Purpose::Pairwise(peer.id), 1)
                .unwrap();
            (
                PeerRoute {
                    receiving_secret: secret.clone(),
                    sender_transport_key: remote,
                    sender_public_key: peer.key,
                },
                Target {
                    recipient: remote,
                    signer: secret,
                    relays: relays.iter().map(Mock::url).collect(),
                },
            )
        })
        .collect();
    let mut service = InternetService::new(
        a.node(),
        Store::new(&a.dir.0, *a.id.as_bytes()),
        Arc::new(StaticRoutes {
            version: 1,
            group_copies: true,
            delay: 0,
            pairs,
        }),
        now,
    );
    service
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();

    // All 8 offline internet contacts hold all 8 offer slots and have active internet bindings.
    let live_recipients = |peer: &Peer| -> HashSet<NodeId> {
        peer.node()
            .state
            .outbox
            .lock()
            .unwrap()
            .hello_entries(outbox::now_ms().unwrap())
            .into_iter()
            .filter(|entry| entry.live)
            .map(|entry| entry.recipient)
            .collect()
    };
    wait_for(|| live_recipients(&a).len() == HELLO_MAX_LIVE).await;
    for peer in &offline {
        assert!(a.node().state.internet_direct_allowed(peer.id));
    }
    assert!(!live_recipients(&a).contains(&c.id));

    let oldest_offline = a
        .node()
        .state
        .outbox
        .lock()
        .unwrap()
        .hello_entries(outbox::now_ms().unwrap())
        .into_iter()
        .filter(|entry| entry.live)
        .min_by_key(|entry| (entry.created_at_ms, entry.id))
        .unwrap()
        .recipient;

    // Bring C in reach: C preempts the oldest offline internet contact's slot and gets its offer.
    let routed = a
        .node()
        .request(Request::Route {
            to: c.id,
            via: c.addr,
            expected_peer: None,
        })
        .await;
    assert!(routed.ok, "{:?}", routed.error);
    wait_for(|| {
        c.node().status()["hello_ignored"] == 2
            && !live_recipients(&a).contains(&c.id)
            && !live_recipients(&a).contains(&oldest_offline)
    })
    .await;
    let preempted = a.events_named("hello_preempted");
    assert_eq!(preempted.len(), 1, "{preempted:?}");
    assert_eq!(preempted[0]["details"]["contact"], json!(oldest_offline));
    assert_eq!(preempted[0]["details"]["for"], json!(c.id));

    // Subsequent passes (even with min_age = 0 and stale_ms = 0) must NOT rotate the evicted
    // offline internet contact back in or thrash among the remaining offline internet contacts.
    a.node().state.hello_stale_ms.store(0, Ordering::Relaxed);
    let queued_after_c = a
        .events_named("queued")
        .into_iter()
        .filter(|e| e["details"]["kind"] == "hello")
        .count();
    for _ in 0..3 {
        a.node()
            .state
            .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
            .await
            .unwrap();
    }
    let queued_later = a
        .events_named("queued")
        .into_iter()
        .filter(|e| e["details"]["kind"] == "hello")
        .count();
    assert_eq!(
        queued_later, queued_after_c,
        "evicted offline internet contact must not thrash back into the outbox"
    );
    assert_eq!(a.events_named("hello_preempted").len(), 1);
    assert_eq!(live_recipients(&a).len(), HELLO_MAX_LIVE - 1);
    assert!(!live_recipients(&a).contains(&oldest_offline));

    service.stop().await;
    a.stop().await;
    c.stop().await;
}
