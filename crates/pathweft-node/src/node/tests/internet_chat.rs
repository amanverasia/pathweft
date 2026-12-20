use super::*;
use crate::internet::{
    core_adapter::PeerRoute,
    journal::Store,
    publisher::{MessageStatus, Target},
    relay_session::PublishLimits,
    service::{
        InternetService, StaticRoutes,
        chat_relay::{Mock, settings},
    },
};
use pathweft_core::internet::keys::{Purpose, TransportMasterSecret};
use std::sync::atomic::AtomicU64;

fn now() -> u64 {
    outbox::now_ms().unwrap() / 1000
}
fn services(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    clock: fn() -> u64,
) -> (InternetService, InternetService) {
    services_at(a, b, relays, clock, 1)
}
fn services_at(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    clock: fn() -> u64,
    version: u64,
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
        InternetService::new(
            owner.node(),
            Store::new(&owner.dir.0, *owner.id.as_bytes()),
            Arc::new(routes),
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
async fn wait_for(check: impl Fn() -> bool) {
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
    for (late, _) in replies {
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
        a.node().status()["hello_received"] == 1 && b.node().status()["hello_received"] == 1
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

    // A approves; the approval and B's confirmation travel over the relays and
    // both nodes pin each other from their active bindings.
    sa.request_decide(request.id, Some(urls.clone()), now())
        .await
        .unwrap();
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
