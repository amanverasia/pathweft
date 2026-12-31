//! E-121 local pairing tests: real nodes and synthetic actors over protected 1-hop links.
use super::*;
use crate::PairSource;
use crate::internet::{
    core_adapter::CoreEventVerifier, offers::OfferPolicy, relay_session::EventVerifier,
    transport_store::TransportStore,
};
use crate::protected::Queued;
use pathweft_core::{
    ContactCard,
    internet::{keys as ikeys, nip59, records::InternetInvite},
    link::LinkBinding,
    pair::{
        NearbyInvite, PairAck, PairChallenge, PairConfirm, PairFrameKind, PairRequest, Pwp1Frame,
        challenge_tag, confirm_tag, match_code,
    },
};
use std::sync::atomic::{AtomicU64, Ordering};

const RELAY: &str = "wss://a.org/";

static NEXT_NONCE: AtomicU64 = AtomicU64::new(1);

fn nonce() -> [u8; 16] {
    let n = NEXT_NONCE.fetch_add(1, Ordering::Relaxed);
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&n.to_be_bytes());
    out[8..].copy_from_slice(&n.to_be_bytes());
    out
}

async fn pair(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "pair request failed: {:?}", response.error);
    response.result.unwrap()
}

async fn pair_err(peer: &Peer, request: Request) -> String {
    let response = peer.node().request(request).await;
    assert!(!response.ok, "expected failure, got {:?}", response.result);
    response.error.unwrap_or_default()
}

async fn status(peer: &Peer) -> Value {
    pair(peer, Request::PairStatus { qr_visible: true }).await
}

async fn start_pair_peer(peer: &mut Peer, other: &Peer, contacts: Vec<PublicKey>) {
    let other_addr = other.addr;
    start_peer_config(peer, |config| {
        config.discovery = false;
        config.contacts = contacts;
        config.links = vec![DiscoveryLink {
            address: other_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
        config.nearby = false;
    })
    .await;
}

async fn start_synthetic_b(peer: &mut Peer, contacts: Vec<PublicKey>) {
    start_peer_config(peer, |config| {
        config.discovery = true;
        config.contacts = contacts;
        config.links = Vec::new();
        config.nearby = false;
    })
    .await;
}

async fn wait_for<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    timeout(Duration::from_secs(10), async {
        loop {
            if check().await {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

async fn wait_pair_event(peer: &Peer, name: &str, count: usize) -> Value {
    timeout(Duration::from_secs(10), async {
        loop {
            let events = peer.events_named(name);
            if events.len() >= count {
                return events[count - 1].clone();
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never emitted {name} x{count}", peer.name))
}

async fn wait_status_state(peer: &Peer, key: &str, field: &str, value: &str) -> Value {
    timeout(Duration::from_secs(10), async {
        loop {
            let status = status(peer).await;
            if status[field][key] == json!(value) {
                return status;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} status {field}.{key} never became {value}", peer.name))
}

fn ledger_path(peer: &Peer) -> PathBuf {
    storage::state_path(&peer.dir.0.join("control.sock"), ".pair-invites.json").unwrap()
}

fn parse_qr(text: &str) -> NearbyInvite {
    NearbyInvite::import_without_clock(text).unwrap()
}

fn make_request(
    a_id: &Identity,
    invite: &NearbyInvite,
    nonce_a: [u8; 16],
    name: &str,
    desc: Vec<u8>,
    binding: &[u8; 32],
) -> (PairRequest, [u8; 32], Vec<u8>) {
    let (req, _inner, hash) = PairRequest::build(
        a_id,
        &invite.identity,
        invite.invite_id,
        &invite.secret,
        nonce_a,
        name.to_owned(),
        desc,
        binding,
    )
    .unwrap();
    let frame = req
        .seal_frame(invite.identity, &invite.secret, binding)
        .unwrap();
    (req, hash, frame)
}

fn open_challenge(a_id: &Identity, frame: &[u8]) -> PairChallenge {
    let parsed = Pwp1Frame::decode(frame).unwrap();
    assert_eq!(parsed.kind, PairFrameKind::Challenge);
    PairChallenge::open_frame(a_id, &parsed).unwrap()
}

fn open_confirm(a_id: &Identity, frame: &[u8]) -> PairConfirm {
    let parsed = Pwp1Frame::decode(frame).unwrap();
    assert_eq!(parsed.kind, PairFrameKind::Confirm);
    PairConfirm::open_frame(a_id, &parsed).unwrap()
}

fn expected_code(
    invite: &NearbyInvite,
    a_pk: PublicKey,
    req_hash: [u8; 32],
    nonce_b: [u8; 16],
) -> String {
    let code = match_code(
        &invite.secret,
        &invite.invite_id,
        &invite.identity,
        &a_pk,
        &req_hash,
        &nonce_b,
    )
    .unwrap();
    format!("{code:06}")
}

fn synthetic_link(
    state: &Arc<State>,
    slot: &str,
    seed: u8,
    kind: DiscoveryLinkKind,
) -> (LinkContext, mpsc::Receiver<Queued>, OutboundHandle) {
    let ctx = LinkContext::new(LinkBinding::for_test(seed));
    let (tx, rx) = mpsc::channel(64);
    let handle = OutboundHandle::new(
        state.links.next_link_id(),
        None,
        tx,
        IO_TIMEOUT,
        ctx.clone(),
    );
    state
        .links
        .bind_adapter(slot.to_owned(), handle.clone())
        .unwrap();
    let (link, _) = state
        .register_adapter_discovery_link(slot, kind, None, handle.id())
        .unwrap();
    handle.context().set_discovery_link(link);
    (handle.context().clone(), rx, handle)
}

async fn deliver_pair(
    state: &Arc<State>,
    ctx: &LinkContext,
    frame: &[u8],
    rx: &mut mpsc::Receiver<Queued>,
    replies: usize,
) -> Vec<Vec<u8>> {
    let fut = state.dispatch_network_frame_on(frame, Some(ctx));
    tokio::pin!(fut);
    let mut out = Vec::new();
    loop {
        if out.len() < replies {
            tokio::select! {
                queued = rx.recv() => match queued {
                    Some(Queued::Frame { bytes, ack }) => {
                        let _ = ack.send(Ok(()));
                        out.push(bytes);
                    }
                    _ => break,
                },
                result = &mut fut => {
                    result.unwrap();
                    break;
                }
            }
        } else {
            (&mut fut).await.unwrap();
            break;
        }
    }
    assert_eq!(out.len(), replies, "unexpected PWP1 reply count");
    out
}

async fn read_frame(rx: &mut mpsc::Receiver<Queued>) -> Vec<u8> {
    match timeout(Duration::from_secs(5), rx.recv()).await {
        Ok(Some(Queued::Frame { bytes, ack })) => {
            let _ = ack.send(Ok(()));
            bytes
        }
        _ => panic!("no queued PWP1 frame"),
    }
}

fn tag_of(frame: &[u8]) -> [u8; 8] {
    frame[6..14].try_into().unwrap()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

async fn attach_internet_store(peer: &Peer) -> TransportStore {
    let id = Arc::new(storage::load_identity(&peer.dir.0.join("identity.json")).unwrap());
    let root = peer.dir.0.join("pair-internet");
    let store = TransportStore::new(&root, id).with_pair_ledger(ledger_path(peer));
    store.enroll().await.unwrap();
    store.set_offer_policy(OfferPolicy {
        ready: true,
        advertised: vec![RELAY.to_owned()],
        default_allowed: vec![RELAY.to_owned()],
        stopped: Vec::new(),
    });
    peer.node().state.attach_internet(store.clone());
    store
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_pairing_happy_path_a_b() {
    let (mut a, mut b) = (Peer::new("PAIR_A"), Peer::new("PAIR_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;

    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let text = qr["text"].as_str().unwrap().to_owned();
    let scanned = pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text,
            also_internet: Some(false),
        },
    )
    .await;
    assert_eq!(scanned["kind"], "pairing");
    assert_eq!(scanned["outgoing"]["state"], "checking");
    assert!(
        scanned["outgoing"]["match_code"].is_null(),
        "no digits before challenge"
    );

    wait_for("B incoming request", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let b_status = status(&b).await;
    let session_id = b_status["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let a_status = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let code = a_status["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");

    let decided = pair(
        &b,
        Request::PairDecide {
            session_id,
            digits: code,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert_eq!(decided["approved"], true);
    assert_eq!(decided["contact"], json!(a.id));
    pair(&b, Request::PairSaved { public_key: a.key }).await;

    wait_for("A completed", || async {
        let status = status(&a).await;
        status["completed"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["contact"] == json!(b.id)))
    })
    .await;
    wait_for("B finishing cleared", || async {
        status(&b).await["finishing"]
            .as_array()
            .is_some_and(|rows| rows.is_empty())
    })
    .await;
    let completed = wait_pair_event(&a, "pair_completed", 1).await;
    assert_eq!(completed["details"]["kind"], "local");
    let b_completed = wait_pair_event(&b, "pair_completed", 1).await;
    assert_eq!(b_completed["details"]["role"], "b");
    assert_eq!(b_completed["details"]["contact"], json!(a.id));
    assert_eq!(a.node().state.contact(&b.id), Some(b.key));
    assert_eq!(b.node().state.contact(&a.id), Some(a.key));

    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forged_pair_request_proof_and_signature_change_nothing() {
    let mut b = Peer::new("FORGE_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _handle) = synthetic_link(&state, "forge-ble", 1, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let a_id = Identity::generate().unwrap();
    let nonce_a = nonce();

    // Tampered qr_proof with a valid tag.
    let (mut bad_proof, _, _) = make_request(&a_id, &invite, nonce_a, "Maya", Vec::new(), &binding);
    bad_proof.qr_proof[0] ^= 1;
    let frame = bad_proof
        .seal_frame(invite.identity, &invite.secret, &binding)
        .unwrap();
    deliver_pair(&state, &ctx, &frame, &mut rx, 0).await;

    // Tampered sig_A with valid qr_proof.
    let (mut bad_sig, _, _) = make_request(&a_id, &invite, nonce_a, "Maya", Vec::new(), &binding);
    bad_sig.sig_a[0] ^= 1;
    let frame = bad_sig
        .seal_frame(invite.identity, &invite.secret, &binding)
        .unwrap();
    deliver_pair(&state, &ctx, &frame, &mut rx, 0).await;

    // Wrong secret: tag mismatch, never opened.
    let fake_secret = [9u8; 32];
    let (req, _, _) = PairRequest::build(
        &a_id,
        &invite.identity,
        invite.invite_id,
        &invite.secret,
        nonce_a,
        "Maya".into(),
        Vec::new(),
        &binding,
    )
    .unwrap();
    let sealed =
        pathweft_core::seal_anonymous(invite.identity, &req.encode_inner().unwrap()).unwrap();
    let bad_tag_frame = Pwp1Frame {
        kind: PairFrameKind::Request,
        tag: challenge_tag(&invite.invite_id, &fake_secret, &nonce_a, &binding).unwrap(),
        sealed,
    }
    .encode()
    .unwrap();
    deliver_pair(&state, &ctx, &bad_tag_frame, &mut rx, 0).await;

    // Nothing was recorded for any unproven frame.
    assert!(status(&b).await["incoming"].is_null());
    assert!(b.events_named("pair_request_received").is_empty());
    let entry =
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id).unwrap();
    assert!(entry.first_a_pk.is_none(), "unproven frame set first_a_pk");
    assert!(entry.seen_requests.is_empty());
    assert_eq!(entry.challenged_count, 0);

    // A legitimate request still gets challenged afterwards.
    let (_, _, good) = make_request(&a_id, &invite, nonce_a, "Maya", Vec::new(), &binding);
    let replies = deliver_pair(&state, &ctx, &good, &mut rx, 1).await;
    let chal = open_challenge(&a_id, &replies[0]);
    assert_eq!(chal.invite_id, invite.invite_id);
    assert!(status(&b).await["incoming"].is_object());
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_six_digit_entries_close_session_after_five_and_replay_is_silent() {
    let mut b = Peer::new("DIGITS_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _handle) = synthetic_link(&state, "digits-ble", 2, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let a_id = Identity::generate().unwrap();
    let nonce_a = nonce();
    let (_, req_hash, frame) = make_request(&a_id, &invite, nonce_a, "Maya", Vec::new(), &binding);
    let replies = deliver_pair(&state, &ctx, &frame, &mut rx, 1).await;
    let chal = open_challenge(&a_id, &replies[0]);
    assert_eq!(chal.req_hash, req_hash);
    let correct = expected_code(&invite, a_id.public_key(), chal.req_hash, chal.nonce_b);
    let wrong = format!("{:06}", (correct.parse::<u32>().unwrap() + 1) % 1_000_000);
    let st = status(&b).await;
    let session_id = st["incoming"]["session_id"].as_str().unwrap().to_owned();

    for attempt in 1..=4 {
        let error = pair_err(
            &b,
            Request::PairDecide {
                session_id: session_id.clone(),
                digits: wrong.clone(),
                also_internet: Some(false),
                name: None,
            },
        )
        .await;
        assert!(error.contains("wrong digits"), "{error}");
        assert_eq!(
            status(&b).await["incoming"]["wrong_attempts"],
            json!(attempt)
        );
    }
    let error = pair_err(
        &b,
        Request::PairDecide {
            session_id,
            digits: wrong,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert!(error.contains("closed"), "{error}");
    assert!(status(&b).await["incoming"].is_null());
    // Replaying the same (A_pk, nonce_A) after closure is dropped silently, never reopens.
    deliver_pair(&state, &ctx, &frame, &mut rx, 0).await;
    assert!(status(&b).await["incoming"].is_null());
    let entry =
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id).unwrap();
    assert_eq!(entry.challenged_count, 1);
    assert_eq!(entry.seen_requests.len(), 1);
    // The QR is still valid: a fresh nonce gets the next (second) challenged session.
    let (_, _, frame2) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let replies = deliver_pair(&state, &ctx, &frame2, &mut rx, 1).await;
    open_challenge(&a_id, &replies[0]);
    assert_eq!(
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id)
            .unwrap()
            .challenged_count,
        2
    );
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_same_peer_nonce_deduplicates_and_reseals_same_challenge_plaintext() {
    let mut b = Peer::new("REPLAY_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx1, mut rx1, _h1) = synthetic_link(&state, "replay-ble1", 3, DiscoveryLinkKind::Ble);
    let (ctx2, mut rx2, _h2) = synthetic_link(&state, "replay-ble2", 4, DiscoveryLinkKind::Ble);
    let binding1 = *ctx1.binding().as_bytes();
    let binding2 = *ctx2.binding().as_bytes();
    let a_id = Identity::generate().unwrap();
    let nonce_a = nonce();
    let (_, req_hash, frame) = make_request(&a_id, &invite, nonce_a, "Maya", Vec::new(), &binding1);

    let reply1 = deliver_pair(&state, &ctx1, &frame, &mut rx1, 1)
        .await
        .remove(0);
    let c1 = open_challenge(&a_id, &reply1);
    assert_eq!(c1.req_hash, req_hash);

    // Same request again on the same link: fresh sealing, identical challenge plaintext.
    let reply2 = deliver_pair(&state, &ctx1, &frame, &mut rx1, 1)
        .await
        .remove(0);
    let c2 = open_challenge(&a_id, &reply2);
    assert_ne!(reply1, reply2, "retransmit must be sealed afresh");
    assert_eq!(tag_of(&reply1), tag_of(&reply2));
    assert_eq!(c1, c2);
    assert_eq!(b.events_named("pair_request_received").len(), 1);

    // Same (A_pk, nonce_A) over a second link: new PairRequest (new sig/req_hash, new link
    // tag) but B keeps the locked session and resends the exact stored challenge plaintext.
    let (_, req_hash2, frame2) =
        make_request(&a_id, &invite, nonce_a, "Maya", Vec::new(), &binding2);
    assert_ne!(req_hash2, req_hash);
    let reply3 = deliver_pair(&state, &ctx2, &frame2, &mut rx2, 1)
        .await
        .remove(0);
    let c3 = open_challenge(&a_id, &reply3);
    assert_eq!(c3, c1, "nonce_B and req_hash must not change");
    assert_eq!(
        tag_of(&reply3),
        challenge_tag(&invite.invite_id, &invite.secret, &nonce_a, &binding2).unwrap()
    );
    assert_ne!(tag_of(&reply1), tag_of(&reply3), "tag binds the link");
    let st = status(&b).await;
    assert_eq!(st["replay_retransmits"].as_u64().unwrap(), 2);
    let entry =
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id).unwrap();
    assert_eq!(entry.challenged_count, 1, "replay must not count twice");
    assert_eq!(entry.seen_requests.len(), 1);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_peer_new_nonce_rescan_replaces_session_and_counts_attempt() {
    let mut b = Peer::new("RESCAN_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _handle) = synthetic_link(&state, "rescan-ble", 5, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let a_id = Identity::generate().unwrap();
    let nonce1 = nonce();
    let (_, _, frame1) = make_request(&a_id, &invite, nonce1, "Maya", Vec::new(), &binding);
    let reply1 = deliver_pair(&state, &ctx, &frame1, &mut rx, 1)
        .await
        .remove(0);
    let c1 = open_challenge(&a_id, &reply1);
    let session1 = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let nonce2 = nonce();
    let (_, _, frame2) = make_request(&a_id, &invite, nonce2, "Maya", Vec::new(), &binding);
    let reply2 = deliver_pair(&state, &ctx, &frame2, &mut rx, 1)
        .await
        .remove(0);
    let c2 = open_challenge(&a_id, &reply2);
    assert_ne!(c1.req_hash, c2.req_hash);
    let st = status(&b).await;
    let session2 = st["incoming"]["session_id"].as_str().unwrap().to_owned();
    assert_ne!(session1, session2);
    assert_eq!(
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id)
            .unwrap()
            .challenged_count,
        2
    );

    // Replaying the old nonce is dropped silently (old session replaced).
    deliver_pair(&state, &ctx, &frame1, &mut rx, 0).await;
    assert_eq!(status(&b).await["incoming"]["session_id"], json!(session2));
    // Old session id cannot decide the new session (F4).
    let error = pair_err(
        &b,
        Request::PairDecide {
            session_id: session1,
            digits: expected_code(&invite, a_id.public_key(), c1.req_hash, c1.nonce_b),
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert!(error.contains("wrong pairing session"), "{error}");
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_challenged_sessions_rotate_qr_on_fourth_request() {
    let mut b = Peer::new("ROTATE_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let old_id = qr["invite_id"].as_str().unwrap().to_owned();
    let old_text = qr["text"].as_str().unwrap().to_owned();
    let invite = parse_qr(&old_text);
    let (ctx, mut rx, _handle) = synthetic_link(&state, "rotate-ble", 6, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let a_id = Identity::generate().unwrap();
    for attempt in 0..3 {
        let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
        let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
            .await
            .remove(0);
        open_challenge(&a_id, &reply);
        assert_eq!(
            crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id)
                .unwrap()
                .challenged_count,
            attempt + 1
        );
    }
    // Fourth fresh valid request would exceed the hard 3-attempt cap: rotate, no challenge.
    let (_, _, frame4) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    deliver_pair(&state, &ctx, &frame4, &mut rx, 0).await;
    let st = status(&b).await;
    let new_id = st["qr"]["invite_id"].as_str().unwrap().to_owned();
    assert_ne!(new_id, old_id);
    assert_ne!(st["qr"]["text"].as_str().unwrap(), old_text);
    assert!(st["incoming"].is_null());
    assert_eq!(st["rotations"].as_u64().unwrap(), 1);
    let old =
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id).unwrap();
    assert_eq!(old.state, crate::node::pair::LedgerState::Revoked);
    assert_eq!(old.challenged_count, 3);
    // The old QR is now completely dead.
    let (_, _, old_again) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    deliver_pair(&state, &ctx, &old_again, &mut rx, 0).await;
    assert!(status(&b).await["incoming"].is_null());
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_phones_collision_rotates_and_works_before_repair_path() {
    // Part 1: first A gets challenged, a second A triggers the guard.
    let mut b = Peer::new("COLLIDE_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let old_id = qr["invite_id"].as_str().unwrap().to_owned();
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _handle) = synthetic_link(&state, "collide-ble", 7, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let a1 = Identity::generate().unwrap();
    let a2 = Identity::generate().unwrap();
    let (_, _, frame1) = make_request(&a1, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply1 = deliver_pair(&state, &ctx, &frame1, &mut rx, 1)
        .await
        .remove(0);
    open_challenge(&a1, &reply1);
    let session_id = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (_, _, frame2) = make_request(&a2, &invite, nonce(), "Eve", Vec::new(), &binding);
    deliver_pair(&state, &ctx, &frame2, &mut rx, 0).await;
    let st = status(&b).await;
    assert!(st["incoming"].is_null());
    assert_ne!(st["qr"]["invite_id"], json!(old_id));
    assert_eq!(st["collisions"].as_u64().unwrap(), 1);
    assert_eq!(b.events_named("pair_two_phones_collision").len(), 1);
    let old =
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id).unwrap();
    assert_eq!(old.state, crate::node::pair::LedgerState::Consumed);
    assert!(
        !b.node()
            .request(Request::PairDecide {
                session_id,
                digits: "000000".into(),
                also_internet: Some(false),
                name: None,
            })
            .await
            .ok
    );

    // Part 2 (N1): B already pins A1; A2 gets challenged first; then pinned A1 scans the same
    // QR. The collision guard must run BEFORE the one-sided repair path (no Finishing, rotate).
    let a1 = Identity::generate().unwrap();
    let a2 = Identity::generate().unwrap();
    let mut b2 = Peer::new("COLLIDE_REPAIR_B");
    start_synthetic_b(&mut b2, vec![a1.public_key()]).await;
    let state2 = b2.node().state.clone();
    let qr = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _handle) = synthetic_link(&state2, "collide2-ble", 8, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame2) = make_request(&a2, &invite, nonce(), "Eve", Vec::new(), &binding);
    let reply2 = deliver_pair(&state2, &ctx, &frame2, &mut rx, 1)
        .await
        .remove(0);
    open_challenge(&a2, &reply2);
    let (_, _, frame1) = make_request(&a1, &invite, nonce(), "Maya", Vec::new(), &binding);
    deliver_pair(&state2, &ctx, &frame1, &mut rx, 0).await;
    let st = status(&b2).await;
    assert!(st["incoming"].is_null());
    assert!(
        st["finishing"].as_array().unwrap().is_empty(),
        "repair path ran before collision check"
    );
    assert_ne!(st["qr"]["invite_id"], qr["invite_id"]);
    assert_eq!(b2.events_named("pair_two_phones_collision").len(), 1);
    b.stop().await;
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declined_and_timed_out_replays_are_silent() {
    let mut b = Peer::new("DECLINE_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _handle) = synthetic_link(&state, "decline-ble", 9, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let a_id = Identity::generate().unwrap();

    let nonce1 = nonce();
    let (_, _, frame1) = make_request(&a_id, &invite, nonce1, "Maya", Vec::new(), &binding);
    let reply1 = deliver_pair(&state, &ctx, &frame1, &mut rx, 1)
        .await
        .remove(0);
    open_challenge(&a_id, &reply1);
    let session1 = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pair(
        &b,
        Request::PairCancel {
            session_id: Some(session1),
            invite_id: None,
            qr: false,
        },
    )
    .await;
    assert!(status(&b).await["incoming"].is_null());
    // Declined nonce replay: silent, not counted again, no prompt.
    deliver_pair(&state, &ctx, &frame1, &mut rx, 0).await;
    assert!(status(&b).await["incoming"].is_null());
    assert_eq!(
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id)
            .unwrap()
            .challenged_count,
        1
    );

    // Timeout counts as a failed attempt and closes the active session slot.
    let nonce2 = nonce();
    let (_, _, frame2) = make_request(&a_id, &invite, nonce2, "Maya", Vec::new(), &binding);
    let reply2 = deliver_pair(&state, &ctx, &frame2, &mut rx, 1)
        .await
        .remove(0);
    open_challenge(&a_id, &reply2);
    state.pair_pass_time(121_000);
    assert!(status(&b).await["incoming"].is_null());
    deliver_pair(&state, &ctx, &frame2, &mut rx, 0).await;
    assert!(status(&b).await["incoming"].is_null());
    assert_eq!(
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id)
            .unwrap()
            .challenged_count,
        2
    );
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transport_allow_list_and_twelve_frames_per_minute_cap() {
    let mut b = Peer::new("ALLOW_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let a_id = Identity::generate().unwrap();

    // `other` link is refused by nearby_eligible.
    let (other_ctx, mut other_rx, _h) =
        synthetic_link(&state, "allow-other", 10, DiscoveryLinkKind::Other);
    let binding = *other_ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    deliver_pair(&state, &other_ctx, &frame, &mut other_rx, 0).await;
    assert!(status(&b).await["incoming"].is_null());

    // No discovery link at all (manual/fixed route or public link) is refused.
    let bare = LinkContext::new(LinkBinding::for_test(99));
    let binding_bare = *bare.binding().as_bytes();
    let (_, _, bare_frame) =
        make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding_bare);
    state
        .dispatch_network_frame_on(&bare_frame, Some(&bare))
        .await
        .unwrap();
    assert!(status(&b).await["incoming"].is_null());

    // Plain TCP (no link context) is dropped before JSON parsing.
    let (_, _, no_link) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    state
        .dispatch_network_frame_on(&no_link, None)
        .await
        .unwrap();
    assert!(status(&b).await["incoming"].is_null());

    // 12 frames/min/link cap: 12 malformed PWP1 frames consume the budget; the 13th valid
    // PairRequest on that link is dropped, while another link still works.
    let (ctx, mut rx, _h) = synthetic_link(&state, "allow-ble", 11, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    for _ in 0..12 {
        deliver_pair(&state, &ctx, b"PWP1-malformed", &mut rx, 0).await;
    }
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    deliver_pair(&state, &ctx, &frame, &mut rx, 0).await;
    assert!(status(&b).await["rate_dropped"].as_u64().unwrap() >= 1);
    assert!(status(&b).await["incoming"].is_null());

    let (ctx2, mut rx2, _h2) = synthetic_link(&state, "allow-ble2", 12, DiscoveryLinkKind::Ble);
    let binding2 = *ctx2.binding().as_bytes();
    let (_, _, frame2) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding2);
    let reply = deliver_pair(&state, &ctx2, &frame2, &mut rx2, 1)
        .await
        .remove(0);
    open_challenge(&a_id, &reply);
    assert!(status(&b).await["incoming"].is_object());
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_pwp1_never_reaches_json_or_closes_the_link() {
    let mut b = Peer::new("MALFORMED_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _handle) = synthetic_link(&state, "bad-ble", 13, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let rejected_before = b.node().status()["rejected"].as_u64().unwrap();
    for bad in [
        b"PWP1".as_slice(),
        b"PWP1\x00".as_slice(),
        b"PWP1\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".as_slice(),
        b"PWP1\x02\x01\x00\x00\x00\x00\x00\x00\x00\x00\x03\x30\x00\x00".as_slice(),
    ] {
        state
            .dispatch_network_frame_on(bad, Some(&ctx))
            .await
            .unwrap();
    }
    assert_eq!(
        b.node().status()["rejected"].as_u64().unwrap(),
        rejected_before
    );
    assert!(status(&b).await["invalid_dropped"].as_u64().unwrap() >= 4);
    // The same link still accepts a valid PairRequest after malformed frames.
    let a_id = Identity::generate().unwrap();
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    open_challenge(&a_id, &reply);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_fast_path_skips_prompt_and_reseals_fresh_on_retries() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("REPAIR_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx1, mut rx1, _h1) = synthetic_link(&state, "repair-ble1", 14, DiscoveryLinkKind::Ble);
    let binding1 = *ctx1.binding().as_bytes();
    let nonce_a = nonce();
    let (_, req_hash, frame) = make_request(&a_id, &invite, nonce_a, "Maya", Vec::new(), &binding1);

    // Drop the first PairConfirm on the floor: the durable Finishing record still exists.
    state.pair_drop_next_send();
    deliver_pair(&state, &ctx1, &frame, &mut rx1, 0).await;
    assert!(rx1.try_recv().is_err());
    let st = status(&b).await;
    assert!(
        st["incoming"].is_null(),
        "repair fast-path never opens a prompt"
    );
    assert_eq!(st["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(st["finishing"][0]["contact_saved"], false);
    assert!(st["finishing"][0]["since"].as_u64().is_some());
    assert!(b.events_named("pair_request_received").is_empty());
    assert_eq!(state.contact(&a_id.id()), Some(a_id.public_key()));

    // A second link appears: the retry worker re-seals the stored inner PairConfirm afresh
    // with the new link's tag (F2).
    let (ctx2, mut rx2, _h2) = synthetic_link(&state, "repair-ble2", 15, DiscoveryLinkKind::Ble);
    let binding2 = *ctx2.binding().as_bytes();
    let tick = tokio::spawn({
        let state = state.clone();
        async move { state.pair_tick_now().await }
    });
    let frame2 = read_frame(&mut rx2).await;
    tick.await.unwrap();
    let conf2 = open_confirm(&a_id, &frame2);
    assert_eq!(conf2.req_hash, req_hash);
    assert_eq!(conf2.nonce_b.len(), 16);
    assert!(
        conf2.b_desc.is_empty(),
        "repair path never sends descriptors"
    );
    conf2.verify(&invite.identity, &a_id.public_key()).unwrap();
    assert_eq!(
        tag_of(&frame2),
        confirm_tag(&invite.invite_id, &invite.secret, &nonce_a, &binding2).unwrap()
    );
    assert_ne!(
        tag_of(&frame2),
        confirm_tag(&invite.invite_id, &invite.secret, &nonce_a, &binding1).unwrap(),
        "tag differs per link"
    );

    // After 10 s both links retry with fresh sealing: same link-bound tag per link, different
    // ciphertext, distinct tags across links.
    state.pair_pass_time(10_000);
    let tick = tokio::spawn({
        let state = state.clone();
        async move { state.pair_tick_now().await }
    });
    let retry1 = read_frame(&mut rx1).await;
    let retry2 = read_frame(&mut rx2).await;
    tick.await.unwrap();
    assert_eq!(
        tag_of(&retry1),
        confirm_tag(&invite.invite_id, &invite.secret, &nonce_a, &binding1).unwrap()
    );
    assert_eq!(
        tag_of(&retry2),
        confirm_tag(&invite.invite_id, &invite.secret, &nonce_a, &binding2).unwrap()
    );
    assert_ne!(tag_of(&retry1), tag_of(&retry2));
    assert_ne!(retry2, frame2, "every send is freshly sealed");
    let c1 = open_confirm(&a_id, &retry1);
    let c2 = open_confirm(&a_id, &retry2);
    assert_eq!(c1, conf2);
    assert_eq!(c2, conf2);
    assert_eq!(state.contact(&a_id.id()), Some(a_id.public_key()));

    // Save (app calls pair_saved), then PairAck clears Finishing; never auto-rolled-back.
    pair(
        &b,
        Request::PairSaved {
            public_key: a_id.public_key(),
        },
    )
    .await;
    assert_eq!(status(&b).await["finishing"][0]["contact_saved"], true);
    let ack = PairAck {
        invite_id: invite.invite_id,
        nonce_a,
        nonce_b: conf2.nonce_b,
    };
    let ack_frame = ack
        .seal_frame(invite.identity, &invite.secret, &binding2)
        .unwrap();
    deliver_pair(&state, &ctx2, &ack_frame, &mut rx2, 0).await;
    assert!(status(&b).await["finishing"].as_array().unwrap().is_empty());
    assert_eq!(state.contact(&a_id.id()), Some(a_id.public_key()));
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_survives_challenged_local_on_a_and_finishing_on_b() {
    let (mut a, mut b) = (Peer::new("RESTART_A"), Peer::new("RESTART_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;

    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("B incoming", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let _a_st = wait_status_state(&a, "state", "outgoing", "challenged").await;

    // A restarts while ChallengedLocal: its pending record (including nonce_B) survives.
    a.stop().await;
    start_pair_peer(&mut a, &b, Vec::new()).await;
    let a_after = status(&a).await;
    assert_eq!(a_after["outgoing"]["state"], "challenged");
    assert!(a_after["outgoing"]["match_code"].is_null());
    assert_eq!(a_after["outgoing"]["digits_visible"], false);

    // B's restart closes its on-screen QR, while A's challenged pending record was already
    // durable. A full restart of both sides through Finishing is checked below with fresh peers.
    // Full restart test with real B Finishing: fresh pair, stop A before B decides.
    let mut a2 = Peer::new("RESTART_A2");
    let mut b2 = Peer::new("RESTART_B2");
    start_pair_peer(&mut a2, &b2, Vec::new()).await;
    start_pair_peer(&mut b2, &a2, Vec::new()).await;
    let qr = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a2,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("B2 incoming", || async {
        status(&b2).await["incoming"].is_object()
    })
    .await;
    let sid = status(&b2).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ast = wait_status_state(&a2, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");

    a2.stop().await;
    let decided = pair(
        &b2,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert_eq!(decided["approved"], true);
    let b_status = status(&b2).await;
    assert_eq!(b_status["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(b_status["finishing"][0]["contact_saved"], false);
    assert_eq!(b2.node().state.contact(&a2.id), Some(a2.key));
    pair(&b2, Request::PairSaved { public_key: a2.key }).await;
    b2.stop().await;

    // Restart both: A keeps ChallengedLocal; B keeps Finishing and re-pins A on startup.
    start_pair_peer(&mut a2, &b2, Vec::new()).await;
    assert_eq!(status(&a2).await["outgoing"]["state"], "challenged");
    start_pair_peer(&mut b2, &a2, vec![a2.key]).await;
    assert_eq!(status(&b2).await["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(
        b2.node().state.contact(&a2.id),
        Some(a2.key),
        "Finishing contact stays pinned across restart"
    );
    wait_for("restarted Finishing completes", || async {
        a2.node().state.pair_tick_now().await;
        b2.node().state.pair_tick_now().await;
        status(&b2).await["finishing"]
            .as_array()
            .unwrap()
            .is_empty()
    })
    .await;
    assert_eq!(a2.node().state.contact(&b2.id), Some(b2.key));
    assert_eq!(b2.node().state.contact(&a2.id), Some(a2.key));
    wait_pair_event(&a2, "pair_completed", 1).await;
    wait_pair_event(&b2, "pair_completed", 1).await;

    a.stop().await;
    b.stop().await;
    a2.stop().await;
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_finishing_survives_restart_with_pinned_contact() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("REPAIR_RESTART_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let repair_nonce_a;
    {
        let state = b.node().state.clone();
        let (ctx, mut rx, _h) = synthetic_link(&state, "rr-ble", 16, DiscoveryLinkKind::Ble);
        let binding = *ctx.binding().as_bytes();
        let nonce_a = nonce();
        repair_nonce_a = nonce_a;
        let (_, _, frame) = make_request(&a_id, &invite, nonce_a, "Maya", Vec::new(), &binding);
        state.pair_drop_next_send();
        deliver_pair(&state, &ctx, &frame, &mut rx, 0).await;
        assert_eq!(status(&b).await["finishing"].as_array().unwrap().len(), 1);
        let _ = nonce_a;
    }
    b.stop().await;
    start_synthetic_b(&mut b, Vec::new()).await;
    // H7: a repair record never adds a contact at startup.
    assert_eq!(
        b.node().state.contact(&a_id.id()),
        None,
        "repair Finishing must not re-add a deleted contact"
    );
    let st = status(&b).await;
    assert_eq!(st["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(st["finishing"][0]["contact_saved"], false);
    // With the contact pinned again by the app, a new link retries the stored plaintext.
    b.stop().await;
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, "rr-ble2", 17, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let tick = tokio::spawn({
        let state = state.clone();
        async move { state.pair_tick_now().await }
    });
    let retry = read_frame(&mut rx).await;
    tick.await.unwrap();
    let confirm = open_confirm(&a_id, &retry);
    confirm
        .verify(&invite.identity, &a_id.public_key())
        .unwrap();
    assert_eq!(
        tag_of(&retry),
        confirm_tag(&invite.invite_id, &invite.secret, &repair_nonce_a, &binding).unwrap()
    );
    b.stop().await;
}

async fn make_finishing(b: &Peer, a_id: &Identity, slot: &str, seed: u8) -> NearbyInvite {
    let qr = pair(
        b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, slot, seed, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let confirm = open_confirm(a_id, &reply);
    assert!(confirm.b_desc.is_empty());
    assert_eq!(status(b).await["finishing"].as_array().unwrap().len(), 1);
    invite
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finishing_is_not_cleared_by_pwp1_or_invite_traffic_but_is_by_real_traffic() {
    let a_id = Identity::generate().unwrap();
    let a_pk_b = a_id.public_key();
    let mut b = Peer::new("FINISH_TRAFFIC_B");
    start_peer_config(&mut b, |config| {
        config.discovery = true;
        config.contacts = vec![a_pk_b];
        config.links = Vec::new();
        config.nearby = false;
        config.forward_secrecy = true;
    })
    .await;
    let state = b.node().state.clone();

    // PWP1 and ReceiptRequest (not real contact traffic) leave Finishing intact.
    let invite = make_finishing(&b, &a_id, "ft-ble1", 18).await;
    pair(
        &b,
        Request::PairSaved {
            public_key: a_id.public_key(),
        },
    )
    .await;
    let (ctx, mut rx, _h) = synthetic_link(&state, "ft-ble2", 19, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, old_request) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    deliver_pair(&state, &ctx, &old_request, &mut rx, 0).await;
    let receipt_request = a_id
        .seal(
            b.key,
            Payload::ReceiptRequest {
                message_id: Uuid::new_v4(),
            },
        )
        .unwrap();
    state.received(receipt_request).await.unwrap();
    assert_eq!(status(&b).await["finishing"].as_array().unwrap().len(), 1);

    // Forward-secrecy Hello clears it.
    let hello = a_id
        .seal(
            b.key,
            Payload::Hello {
                id: 1,
                hk_public: [7; 32],
            },
        )
        .unwrap();
    let _ = state.received(hello).await;
    assert!(status(&b).await["finishing"].as_array().unwrap().is_empty());
    assert_eq!(state.contact(&a_id.id()), Some(a_id.public_key()));

    // Receipt clears a fresh Finishing record.
    make_finishing(&b, &a_id, "ft-ble3", 20).await;
    pair(
        &b,
        Request::PairSaved {
            public_key: a_id.public_key(),
        },
    )
    .await;
    let receipt = a_id
        .seal(
            b.key,
            Payload::Receipt {
                message_id: Uuid::new_v4(),
            },
        )
        .unwrap();
    let _ = state.received(receipt).await;
    assert!(status(&b).await["finishing"].as_array().unwrap().is_empty());

    // Chat text clears a fresh Finishing record.
    make_finishing(&b, &a_id, "ft-ble4", 21).await;
    pair(
        &b,
        Request::PairSaved {
            public_key: a_id.public_key(),
        },
    )
    .await;
    let text = a_id
        .seal(
            b.key,
            Payload::Text {
                sent_at_ms: 0,
                text: "hello".into(),
                reply: None,
            },
        )
        .unwrap();
    let _ = state.received(text).await;
    assert!(status(&b).await["finishing"].as_array().unwrap().is_empty());

    // A secure (forward-secrecy) chat text also clears Finishing.
    let mut b2 = Peer::new("FINISH_TRAFFIC_SEC");
    let a_pk = a_id.public_key();
    start_peer_config(&mut b2, |config| {
        config.discovery = true;
        config.contacts = vec![a_pk];
        config.links = Vec::new();
        config.nearby = false;
        config.forward_secrecy = true;
    })
    .await;
    let state2 = b2.node().state.clone();
    make_finishing(&b2, &a_id, "ft-ble5", 22).await;
    pair(
        &b2,
        Request::PairSaved {
            public_key: a_id.public_key(),
        },
    )
    .await;
    let session = pathweft_core::ratchet::start_session(
        &a_id,
        b2.key,
        None,
        *random_secret(),
        *random_secret(),
    )
    .unwrap();
    let (_, header, ciphertext) = session
        .encrypt(
            &Inner::Text {
                sent_at_ms: 0,
                id: Uuid::new_v4(),
                text: "secure hello".into(),
                reply: None,
            }
            .to_bytes()
            .unwrap(),
        )
        .unwrap();
    let secure = a_id
        .seal(b2.key, Payload::secure(&header, &ciphertext))
        .unwrap();
    let _ = state2.received(secure).await;
    assert!(
        status(&b2).await["finishing"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    b.stop().await;
    b2.stop().await;
}

/// E-126 + E-121: pairing frames and ordinary texts share the same protected link. Texts
/// sent while PairConfirm/retry frames cross the link are delivered, and a new accepted text
/// clears B's Finishing record (`via: "text"`); a replayed packet is handled but is not new
/// authenticated traffic and must not clear a fresh Finishing record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_over_a_link_carrying_texts_clears_finishing_only_on_new_text() {
    let (mut a, mut b) = (Peer::new("PAIR_TEXT_A"), Peer::new("PAIR_TEXT_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;

    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("B incoming request", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let session_id = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");

    // Drop A's next PWP1 send (the PairAck) so B stays in Finishing.
    a.node().state.pair_drop_next_send();
    let decided = pair(
        &b,
        Request::PairDecide {
            session_id,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert_eq!(decided["approved"], true);
    wait_for("A completed", || async {
        status(&a).await["completed"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["contact"] == json!(b.id)))
    })
    .await;
    assert_eq!(status(&b).await["finishing"].as_array().unwrap().len(), 1);
    // The app has saved the contact; the record still stays until an ack or real traffic
    // (PairAck was dropped), and the first new text below clears it.
    pair(&b, Request::PairSaved { public_key: a.key }).await;
    assert_eq!(status(&b).await["finishing"].as_array().unwrap().len(), 1);

    // Retry PairConfirm over the same link at the same time as two A to B texts.
    a.node().state.pair_drop_next_send(); // drop the duplicate-PairConfirm re-ack
    b.node().state.pair_pass_time(10_000);
    let ((), sent_one, sent_two) = tokio::join!(
        b.node().state.pair_tick_now(),
        a.send(&b, "text one during pairing", 8_000),
        a.send(&b, "text two during pairing", 8_000),
    );
    assert!(sent_one.ok, "{:?}", sent_one.error);
    assert!(sent_two.ok, "{:?}", sent_two.error);
    wait_for("B finishing cleared by new text", || async {
        status(&b).await["finishing"]
            .as_array()
            .is_some_and(|rows| rows.is_empty())
    })
    .await;
    let b_completed = wait_pair_event(&b, "pair_completed", 1).await;
    assert_eq!(b_completed["details"]["kind"], "local_finished");
    assert_eq!(b_completed["details"]["via"], "text");
    let received: Vec<String> = b
        .events_named("text_received")
        .iter()
        .filter_map(|e| e["details"]["text"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(received.len(), 2, "{received:?}");
    assert!(received.contains(&"text one during pairing".into()));
    assert!(received.contains(&"text two during pairing".into()));

    // A duplicate of an already accepted packet is handled (receipted again) but is not
    // new authenticated traffic: it must leave a fresh Finishing record intact.
    let a_identity = storage::load_identity(&a.dir.0.join("identity.json")).unwrap();
    let old = a_identity
        .seal(
            b.key,
            Payload::Text {
                sent_at_ms: 0,
                text: "already seen before finishing".into(),
                reply: None,
            },
        )
        .unwrap();
    b.node().state.received(old.clone()).await.unwrap();
    make_finishing(&b, &a_identity, "ft-dup-link", 23).await;
    pair(&b, Request::PairSaved { public_key: a.key }).await;
    assert_eq!(status(&b).await["finishing"].as_array().unwrap().len(), 1);
    b.node().state.received(old).await.unwrap();
    assert_eq!(
        status(&b).await["finishing"].as_array().unwrap().len(),
        1,
        "duplicate packet must not clear Finishing"
    );

    // A fresh new text from A clears it again.
    let fresh = a.send(&b, "fresh text after duplicate", 8_000).await;
    assert!(fresh.ok, "{:?}", fresh.error);
    wait_for("B finishing cleared by fresh text", || async {
        status(&b).await["finishing"]
            .as_array()
            .is_some_and(|rows| rows.is_empty())
    })
    .await;
    let b_completed = wait_pair_event(&b, "pair_completed", 2).await;
    assert_eq!(b_completed["details"]["via"], "text");

    a.stop().await;
    b.stop().await;
}

fn pair_file(peer: &Peer, suffix: &str) -> PathBuf {
    storage::state_path(&peer.dir.0.join("control.sock"), suffix).unwrap()
}

async fn deliver_work(
    store: &TransportStore,
    work: &crate::internet::invites::ControlWork,
    now: u64,
) {
    let (tx, mut rx) = mpsc::channel(1);
    let verifier = CoreEventVerifier::live(store.clone(), tx);
    let gift = nip59::wrap(&work.signer, &work.recipient, &work.body, now).unwrap();
    let event: Value = serde_json::from_str(gift.event_json().unwrap()).unwrap();
    assert!(verifier.verify(event, now).await.unwrap().is_none());
    let control = rx.try_recv().unwrap();
    let reply = store.receive(control, false, now).await.unwrap();
    assert!(reply.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clock_skewed_a_scans_b_and_b_enforces_its_own_expiry() {
    let (mut a, mut b) = (Peer::new("SKEW_A"), Peer::new("SKEW_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    // A's wall clock is two days ahead of B's: A must not reject B's invite on its clock.
    a.node().state.pair_set_wall_skew(2 * 86_400_000);
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("B incoming", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    wait_for("A completed despite skew", || async {
        status(&a).await["completed"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    })
    .await;

    // B's own clock past the invite expiry: B refuses PWP1 even though A accepts it.
    let mut a2 = Peer::new("SKEW_A2");
    let mut b2 = Peer::new("SKEW_B2");
    start_pair_peer(&mut a2, &b2, Vec::new()).await;
    start_pair_peer(&mut b2, &a2, Vec::new()).await;
    let qr = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    b2.node().state.pair_set_wall_skew(25 * 3600 * 1000);
    pair(
        &a2,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("B2 drops expired invite", || async {
        let st = status(&b2).await;
        st["qr"].is_null() && st["incoming"].is_null()
    })
    .await;
    assert!(b2.events_named("pair_request_received").is_empty());
    assert_eq!(a2.node().state.contact(&b2.id), None);
    assert_eq!(b2.node().state.contact(&a2.id), None);

    a.stop().await;
    b.stop().await;
    a2.stop().await;
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn old_contact_card_and_old_internet_invite_token_are_refused() {
    let mut a = Peer::new("OLD_A");
    start_synthetic_b(&mut a, Vec::new()).await;
    let other = Identity::generate().unwrap();
    let card = ContactCard::new(other.public_key(), Some("Ravi".into()))
        .unwrap()
        .to_string();
    let old_token = "pathweft:internet-invite/1/AQJk".to_owned();
    for (label, text) in [
        ("old card", card),
        ("damaged card", "pathweft:contact/2/bad".to_owned()),
        ("old invite token", old_token),
    ] {
        for source in [PairSource::Camera, PairSource::Paste] {
            let bad = a
                .node()
                .request(Request::PairScan {
                    source,
                    text: text.clone(),
                    also_internet: Some(false),
                })
                .await;
            assert!(!bad.ok, "{label} must be refused");
        }
    }
    assert!(status(&a).await["outgoing"].is_null());
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn also_internet_true_hands_off_descriptors_and_false_revokes_d95() {
    // True: both sides exchange signed descriptors inside PairRequest/PairConfirm.
    let (mut a, mut b) = (Peer::new("DESC_A"), Peer::new("DESC_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let a_store = attach_internet_store(&a).await;
    let b_store = attach_internet_store(&b).await;
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(true),
        },
    )
    .await;
    wait_for("B incoming", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(true),
            name: Some("Ravi".into()),
        },
    )
    .await;
    pair(&b, Request::PairSaved { public_key: a.key }).await;
    wait_for("B finishing cleared", || async {
        status(&b).await["finishing"].as_array().unwrap().is_empty()
    })
    .await;
    let now = now_secs();
    wait_for("A descriptor binding", || async {
        a_store.snapshot(now).await.unwrap().bindings.len() == 1
    })
    .await;
    wait_for("B descriptor binding", || async {
        b_store.snapshot(now).await.unwrap().bindings.len() == 1
    })
    .await;
    let completed = wait_pair_event(&a, "pair_completed", 1).await;
    assert_eq!(completed["details"]["also_internet"], true);
    a.stop().await;
    b.stop().await;

    // False: no descriptors sent or imported; B records the D-95 per-contact revoke.
    let (mut a2, mut b2) = (Peer::new("DESCF_A"), Peer::new("DESCF_B"));
    start_pair_peer(&mut a2, &b2, Vec::new()).await;
    start_pair_peer(&mut b2, &a2, Vec::new()).await;
    let a_store2 = attach_internet_store(&a2).await;
    let b_store2 = attach_internet_store(&b2).await;
    let qr = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a2,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("B2 incoming", || async {
        status(&b2).await["incoming"].is_object()
    })
    .await;
    let sid = status(&b2).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ast = wait_status_state(&a2, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    pair(
        &b2,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    pair(&b2, Request::PairSaved { public_key: a2.key }).await;
    wait_for("B2 finishing cleared", || async {
        status(&b2).await["finishing"]
            .as_array()
            .unwrap()
            .is_empty()
    })
    .await;
    let now = now_secs();
    assert!(a_store2.snapshot(now).await.unwrap().bindings.is_empty());
    let bsnap = b_store2.snapshot(now).await.unwrap();
    assert!(bsnap.bindings.is_empty());
    assert!(
        bsnap.stopped.contains(&a2.key),
        "B must record the per-contact D-95 revoke when also_internet is off"
    );
    let b_completed = wait_pair_event(&b2, "pair_completed", 1).await;
    assert_eq!(b_completed["details"]["also_internet"], false);
    a2.stop().await;
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_path_never_sends_or_imports_descriptors_even_when_available() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("REPAIR_DESC_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let b_store = attach_internet_store(&b).await;
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    // Create a valid A descriptor targeting B from a separate internet store.
    let a_root = b.dir.0.join("repair-a-store");
    let a_store = TransportStore::new(
        &a_root,
        Arc::new(Identity::from_seed(*a_id.seed_bytes()).unwrap()),
    )
    .with_pair_ledger(ledger_path(&b));
    a_store.enroll().await.unwrap();
    a_store.set_offer_policy(OfferPolicy {
        ready: true,
        advertised: vec![RELAY.to_owned()],
        default_allowed: vec![RELAY.to_owned()],
        stopped: Vec::new(),
    });
    let now = now_secs();
    let a_desc = a_store
        .pair_descriptor_bytes(b.key, now)
        .await
        .unwrap()
        .unwrap();
    assert!(a_desc.len() <= 512);
    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, "repair-desc-ble", 42, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let nonce_a = nonce();
    let (_, _, frame) = make_request(&a_id, &invite, nonce_a, "Maya", a_desc, &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let confirm = open_confirm(&a_id, &reply);
    assert!(
        confirm.b_desc.is_empty(),
        "repair path must send no descriptors"
    );
    confirm
        .verify(&invite.identity, &a_id.public_key())
        .unwrap();
    assert_eq!(status(&b).await["finishing"][0]["contact_saved"], false);
    let bsnap = b_store.snapshot(now).await.unwrap();
    assert!(
        bsnap.bindings.is_empty(),
        "repair path must not import A_desc"
    );
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_path_pwp1_and_pwi1_double_consume_refused() {
    let mut b = Peer::new("CROSS_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let b_store = attach_internet_store(&b).await;
    let now = now_secs();
    let relays = vec![RELAY.to_owned()];

    // Direction 1: pwi1 approval consumes the active on-screen invite; PWP1 then refuses.
    let created = b_store
        .invite_create(relays.clone(), 3600, now)
        .await
        .unwrap();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: Some(created.text.to_string()),
        },
    )
    .await;
    assert_eq!(qr["invite_id"], json!(hex::encode(created.id)));
    let other_root = b.dir.0.join("cross-other-1");
    let a_store = TransportStore::new(&other_root, Arc::new(Identity::generate().unwrap()))
        .with_pair_ledger(ledger_path(&b));
    a_store.enroll().await.unwrap();
    let intro = a_store
        .invite_accept(&created.text, b.key, relays.clone(), now)
        .await
        .unwrap();
    deliver_work(&b_store, &intro, now).await;
    let requests = b_store.requests(now).await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        b_store
            .request_decide(requests[0].id, Some(relays.clone()), now)
            .await
            .unwrap()
            .is_some()
    );
    let entry = crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, created.id).unwrap();
    assert_eq!(entry.state, crate::node::pair::LedgerState::Consumed);

    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, "cross-ble1", 43, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let phone = Identity::generate().unwrap();
    let secret = *pathweft_core::pair::import_internet_invite_without_clock(created.text.as_str())
        .unwrap()
        .1;
    let (req, _, _) = PairRequest::build(
        &phone,
        &b.key,
        created.id,
        &secret,
        nonce(),
        "Maya".into(),
        Vec::new(),
        &binding,
    )
    .unwrap();
    let frame = req.seal_frame(b.key, &secret, &binding).unwrap();
    deliver_pair(&state, &ctx, &frame, &mut rx, 0).await;
    assert!(status(&b).await["incoming"].is_null());

    // Direction 2: PWP1 consumes the active invite; the pwi1 Approval is refused.
    let created2 = b_store
        .invite_create(relays.clone(), 3600, now)
        .await
        .unwrap();
    let _qr2 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: Some(created2.text.to_string()),
        },
    )
    .await;
    let other_root2 = b.dir.0.join("cross-other-2");
    let a_store2 = TransportStore::new(&other_root2, Arc::new(Identity::generate().unwrap()))
        .with_pair_ledger(ledger_path(&b));
    a_store2.enroll().await.unwrap();
    let intro2 = a_store2
        .invite_accept(&created2.text, b.key, relays.clone(), now)
        .await
        .unwrap();
    deliver_work(&b_store, &intro2, now).await;

    let secret2 =
        *pathweft_core::pair::import_internet_invite_without_clock(created2.text.as_str())
            .unwrap()
            .1;
    let (ctx2, mut rx2, _h2) = synthetic_link(&state, "cross-ble2", 44, DiscoveryLinkKind::Ble);
    let binding2 = *ctx2.binding().as_bytes();
    let (req2, _, _) = PairRequest::build(
        &phone,
        &b.key,
        created2.id,
        &secret2,
        nonce(),
        "Maya".into(),
        Vec::new(),
        &binding2,
    )
    .unwrap();
    let frame2 = req2.seal_frame(b.key, &secret2, &binding2).unwrap();
    let reply = deliver_pair(&state, &ctx2, &frame2, &mut rx2, 1)
        .await
        .remove(0);
    let chal = open_challenge(&phone, &reply);
    let digits = format!(
        "{:06}",
        match_code(
            &secret2,
            &created2.id,
            &b.key,
            &phone.public_key(),
            &chal.req_hash,
            &chal.nonce_b
        )
        .unwrap()
    );
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    let entry2 =
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, created2.id).unwrap();
    assert_eq!(entry2.state, crate::node::pair::LedgerState::Consumed);
    let requests = b_store.requests(now).await.unwrap();
    let row = requests
        .iter()
        .find(|r| r.invite == created2.id)
        .expect("request for second invite");
    let error = match b_store
        .request_decide(row.id, Some(relays.clone()), now)
        .await
    {
        Err(error) => error,
        Ok(_) => panic!("approval must be refused after PWP1 consumed the invite"),
    };
    assert!(error.to_string().contains("already used"), "{error}");
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_disk_writes_send_nothing_and_pin_nothing() {
    // B Finishing write failure during pair_decide: no PairConfirm, no pin, no Finishing.
    let mut b = Peer::new("FAILFIN_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state, "failfin-ble", 45, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let a_id = Identity::generate().unwrap();
    let (_, req_hash, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let chal = open_challenge(&a_id, &reply);
    let digits = expected_code(&invite, a_id.public_key(), chal.req_hash, chal.nonce_b);
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    crate::node::pair::fail_next_write(&pair_file(&b, ".pair-finishing.json"));
    let error = pair_err(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert!(
        error.contains("injected") || error.contains("finishing"),
        "{error}"
    );
    let st = status(&b).await;
    assert!(st["finishing"].as_array().unwrap().is_empty());
    assert!(st["qr"].is_null());
    assert_eq!(state.contact(&a_id.id()), None, "nothing may be pinned");
    assert!(rx.try_recv().is_err(), "nothing may be sent");
    assert_eq!(req_hash.len(), 32);
    let entry =
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id).unwrap();
    assert_eq!(entry.state, crate::node::pair::LedgerState::Consumed);
    b.stop().await;

    // Repair path Finishing write failure: nothing sent, existing pin kept, invite consumed.
    let a2 = Identity::generate().unwrap();
    let mut b2 = Peer::new("FAILREP_B");
    start_synthetic_b(&mut b2, vec![a2.public_key()]).await;
    let state2 = b2.node().state.clone();
    let qr = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state2, "failrep-ble", 46, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a2, &invite, nonce(), "Maya", Vec::new(), &binding);
    crate::node::pair::fail_next_write(&pair_file(&b2, ".pair-finishing.json"));
    deliver_pair(&state2, &ctx, &frame, &mut rx, 0).await;
    let st = status(&b2).await;
    assert!(st["finishing"].as_array().unwrap().is_empty());
    assert_eq!(st["qr"]["invite_id"], qr["invite_id"]);
    assert_eq!(
        crate::node::pair::test_ledger_entry(&ledger_path(&b2), b2.key, invite.invite_id)
            .unwrap()
            .state,
        crate::node::pair::LedgerState::Active
    );
    assert_eq!(state2.contact(&a2.id()), Some(a2.public_key()));
    assert!(rx.try_recv().is_err());
    b2.stop().await;

    // A pending write failure during pair_scan: nothing sent, no pending state.
    let (mut a3, mut b3) = (Peer::new("FAILP_A"), Peer::new("FAILP_B"));
    start_pair_peer(&mut a3, &b3, Vec::new()).await;
    start_pair_peer(&mut b3, &a3, Vec::new()).await;
    let qr = pair(
        &b3,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    crate::node::pair::fail_next_write(&pair_file(&a3, ".pair-pending.json"));
    let error = pair_err(
        &a3,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    assert!(error.contains("injected"), "{error}");
    assert!(status(&a3).await["outgoing"].is_null());
    sleep(Duration::from_millis(150)).await;
    assert!(status(&b3).await["incoming"].is_null());
    assert_eq!(a3.node().state.contact(&b3.id), None);
    assert_eq!(b3.node().state.contact(&a3.id), None);
    a3.stop().await;
    b3.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_link_scan_records_all_req_hashes_and_accepts_challenge_for_any() {
    let (mut a, mut b) = (Peer::new("MULTI_A"), Peer::new("MULTI_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let text = qr["text"].as_str().unwrap().to_owned();
    let a_state = a.node().state.clone();
    // A second eligible link (BLE adapter) besides the real LAN link to B.
    let (dummy_ctx, mut dummy_rx, _h) =
        synthetic_link(&a_state, "multi-ble", 47, DiscoveryLinkKind::Ble);
    let binding = *dummy_ctx.binding().as_bytes();
    let scan_state = a_state.clone();
    let scan = tokio::spawn(async move {
        scan_state
            .request(Request::PairScan {
                source: PairSource::Camera,
                text,
                also_internet: Some(false),
            })
            .await
    });
    let dummy_frame = read_frame(&mut dummy_rx).await;
    assert_eq!(tag_of(&dummy_frame).len(), 8);
    let response = scan.await.unwrap();
    assert!(response.ok, "{:?}", response.error);
    let _ = binding;
    wait_for("B incoming on multi-link", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
    assert_eq!(
        ast["outgoing"]["req_hash_count"], 2,
        "both sent req_hashes must be stored"
    );
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    wait_for("multi-link A completed", || async {
        status(&a).await["completed"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    })
    .await;
    assert_eq!(a.node().state.contact(&b.id), Some(b.key));
    assert_eq!(b.node().state.contact(&a.id), Some(a.key));
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn onscreen_close_grace_restart_and_fifteen_minute_relay_revoke() {
    let b_id = Identity::generate().unwrap();
    let mut b = Peer::new("CLOSE_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    // B's identity is the node's; create a signed InternetInvite for its on-screen QR.
    let b_identity = storage::load_identity(&b.dir.0.join("identity.json")).unwrap();
    let now = now_secs();
    let invite = InternetInvite {
        identity: b_identity.public_key(),
        invite_id: [8u8; 32],
        dedicated_inbox_key: ikeys::public_key(&[9u8; 32]).unwrap(),
        relays: vec![RELAY.to_owned()],
        capabilities: 1,
        created: now,
        expires: now + 3600,
        secret: Some(zeroize::Zeroizing::new([3u8; 32])),
    };
    let text = invite.export(&b_identity, now).unwrap().to_string();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: Some(text),
        },
    )
    .await;
    let invite_id = invite.invite_id;
    assert_eq!(qr["kind"], "on_screen");
    let entry = crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite_id).unwrap();
    assert!(entry.foreground_until_ms != 0);

    // Closing the screen starts 60 s grace + 15 min relay revocation.
    pair(
        &b,
        Request::PairCancel {
            session_id: None,
            invite_id: None,
            qr: true,
        },
    )
    .await;
    let closed_entry =
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite_id).unwrap();
    assert_eq!(closed_entry.foreground_until_ms, 0);
    assert!(closed_entry.relay_revoke_at_ms > 0);

    let state = b.node().state.clone();
    let phone = Identity::generate().unwrap();
    let secret = [3u8; 32];
    let (ctx, mut rx, _h) = synthetic_link(&state, "close-ble", 48, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    state.pair_pass_time(30_000);
    let (req, _, _) = PairRequest::build(
        &phone,
        &b_identity.public_key(),
        invite_id,
        &secret,
        nonce(),
        "Maya".into(),
        Vec::new(),
        &binding,
    )
    .unwrap();
    let frame = req
        .seal_frame(b_identity.public_key(), &secret, &binding)
        .unwrap();
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    open_challenge(&phone, &reply); // accepted inside the 60 s grace
    state.pair_pass_time(40_000); // total 70 s, past grace
    let (req2, _, _) = PairRequest::build(
        &phone,
        &b_identity.public_key(),
        invite_id,
        &secret,
        nonce(),
        "Maya".into(),
        Vec::new(),
        &binding,
    )
    .unwrap();
    let frame2 = req2
        .seal_frame(b_identity.public_key(), &secret, &binding)
        .unwrap();
    deliver_pair(&state, &ctx, &frame2, &mut rx, 0).await;
    assert!(status(&b).await["qr"].is_null());

    // Past 15 minutes the ledger entry is revoked (relay door closed).
    state.pair_pass_time(15 * 60 * 1000 + 60_000);
    state.pair_tick_now().await;
    let entry = crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite_id).unwrap();
    assert_eq!(entry.state, crate::node::pair::LedgerState::Revoked);
    b.stop().await;

    // N3: restart treats a previously open on-screen invite as screen closed at once.
    let mut b2 = Peer::new("CLOSE_RESTART_B");
    start_synthetic_b(&mut b2, Vec::new()).await;
    let b2_identity = storage::load_identity(&b2.dir.0.join("identity.json")).unwrap();
    let invite2 = InternetInvite {
        identity: b2_identity.public_key(),
        invite_id: [10u8; 32],
        dedicated_inbox_key: ikeys::public_key(&[11u8; 32]).unwrap(),
        relays: vec![RELAY.to_owned()],
        capabilities: 1,
        created: now,
        expires: now + 3600,
        secret: Some(zeroize::Zeroizing::new([4u8; 32])),
    };
    let text2 = invite2.export(&b2_identity, now).unwrap().to_string();
    pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: Some(text2),
        },
    )
    .await;
    b2.stop().await;
    start_synthetic_b(&mut b2, Vec::new()).await;
    let entry2 =
        crate::node::pair::test_ledger_entry(&ledger_path(&b2), b2.key, invite2.invite_id).unwrap();
    assert_eq!(
        entry2.foreground_until_ms, 0,
        "restart must close the screen"
    );
    assert!(
        entry2.relay_revoke_at_ms > 0,
        "15-minute revoke clock starts at restart"
    );
    assert!(status(&b2).await["qr"].is_null());
    let _ = b_id;
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internet_introduction_does_not_clear_finishing() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("FIN_INTRO_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let b_store = attach_internet_store(&b).await;
    make_finishing(&b, &a_id, "fi-ble", 49).await;
    let now = now_secs();
    let created = b_store
        .invite_create(vec![RELAY.to_owned()], 3600, now)
        .await
        .unwrap();
    let other_root = b.dir.0.join("fin-intro-other");
    let other_store = TransportStore::new(&other_root, Arc::new(Identity::generate().unwrap()))
        .with_pair_ledger(ledger_path(&b));
    other_store.enroll().await.unwrap();
    let intro = other_store
        .invite_accept(&created.text, b.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_work(&b_store, &intro, now).await;
    assert_eq!(
        status(&b).await["finishing"].as_array().unwrap().len(),
        1,
        "an internet Introduction is not real authenticated contact traffic"
    );
    assert!(b.events_named("pair_completed").is_empty());
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unified_internet_link_scans_for_local_pwp1() {
    let (mut a, mut b) = (Peer::new("LINK_A"), Peer::new("LINK_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let b_identity = storage::load_identity(&b.dir.0.join("identity.json")).unwrap();
    let now = now_secs();
    let invite = InternetInvite {
        identity: b_identity.public_key(),
        invite_id: [12u8; 32],
        dedicated_inbox_key: ikeys::public_key(&[13u8; 32]).unwrap(),
        relays: vec![RELAY.to_owned()],
        capabilities: 1,
        created: now,
        expires: now + 3600,
        secret: Some(zeroize::Zeroizing::new([5u8; 32])),
    };
    let exported = invite.export(&b_identity, now).unwrap().to_string();
    let (body, _) = pathweft_core::pair::extract_invite_link_parts(&exported).unwrap();
    let link = pathweft_core::pair::build_internet_link(body, "Ravi");
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: Some(link.clone()),
        },
    )
    .await;
    assert_eq!(qr["kind"], "on_screen");
    let scanned = pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: link,
            also_internet: Some(false),
        },
    )
    .await;
    assert_eq!(scanned["kind"], "pairing");
    assert_eq!(scanned["format"], "internet_invite");
    assert_eq!(scanned["name"], "Ravi");
    wait_for("B incoming over internet link", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    wait_for("A completed over link", || async {
        status(&a).await["completed"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    })
    .await;
    // pair_saved dismisses the completed card without unpinning the contact.
    pair(&a, Request::PairSaved { public_key: b.key }).await;
    assert!(status(&a).await["completed"].as_array().unwrap().is_empty());
    assert_eq!(a.node().state.contact(&b.id), Some(b.key));
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_card_name_comes_from_app_not_node_name_and_changes() {
    let (mut a, mut b) = (Peer::new("Android_A"), Peer::new("Android_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    // Unset: the code has no name and never the general node name.
    let unset = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    assert_eq!(unset["name"], "");
    assert_eq!(parse_qr(unset["text"].as_str().unwrap()).name, "");
    assert!(!unset["text"].as_str().unwrap().contains("Android_B"));

    // The app's cleaned card name is used in the code and the request on both sides.
    assert_eq!(
        pair(
            &b,
            Request::PairSetOwnName {
                name: " \u{202E}Pix\n ".into(),
            },
        )
        .await,
        json!({"name": "Pix"})
    );
    pair(
        &a,
        Request::PairSetOwnName {
            name: "Redmi".into(),
        },
    )
    .await;
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    assert_eq!(qr["name"], "Pix");
    assert_eq!(parse_qr(qr["text"].as_str().unwrap()).name, "Pix");
    let scanned = pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    assert_eq!(scanned["name"], "Pix");
    let received = wait_pair_event(&b, "pair_request_received", 1).await;
    assert_eq!(received["details"]["name"], "Redmi");
    let challenge = wait_pair_event(&a, "pair_challenge_ready", 1).await;
    assert_eq!(challenge["details"]["name"], "Pix");
    let b_in = status(&b).await;
    assert_eq!(b_in["incoming"]["name"], "Redmi");
    let a_out = status(&a).await;
    assert_eq!(a_out["outgoing"]["name"], "Pix");

    // Changing the name makes the next code with the new name.
    pair(
        &b,
        Request::PairSetOwnName {
            name: "PixTwo".into(),
        },
    )
    .await;
    let qr2 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    assert_eq!(qr2["name"], "PixTwo");
    assert_eq!(parse_qr(qr2["text"].as_str().unwrap()).name, "PixTwo");

    // Restart loses the in-memory name (the app sets it again after every start).
    b.stop().await;
    start_synthetic_b(&mut b, Vec::new()).await;
    let after = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    assert_eq!(after["name"], "");
    assert_eq!(parse_qr(after["text"].as_str().unwrap()).name, "");
    pair(&b, Request::PairSetOwnName { name: "Pix".into() }).await;
    assert_eq!(
        pair(
            &b,
            Request::PairQrCreate {
                internet_invite: None,
            },
        )
        .await["name"],
        "Pix"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn far_apart_link_and_request_use_the_app_card_name() {
    let mut m = Peer::new("Android_M");
    let mut r = Peer::new("Android_R");
    start_synthetic_b(&mut m, Vec::new()).await;
    start_synthetic_b(&mut r, Vec::new()).await;
    let ms = attach_internet_store(&m).await;
    let _rs = attach_internet_store(&r).await;
    // Unset: no name in the link, never the node name.
    let unset = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    assert_eq!(unset["name"], "");
    assert!(!unset["text"].as_str().unwrap().contains("Android_M"));
    // Set: the share link and the pending request use Maya's card name.
    pair(&m, Request::PairSetOwnName { name: "Pix".into() }).await;
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    assert_eq!(link["name"], "Pix");
    let text = link["text"].as_str().unwrap();
    assert!(
        text.starts_with("https://pathweft.com/i#n=Pix&i="),
        "{text}"
    );
    let now = now_secs();
    let _intro = _rs
        .invite_accept(text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    let pending = pair(&r, Request::InternetPendingOutgoing).await;
    assert_eq!(pending["pending"][0]["name"], "Pix");
    let _ = &ms;
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_broken_off_scans_of_one_person_with_restart_then_a_good_one() {
    let (mut a, mut b) = (Peer::new("SCAN_A"), Peer::new("SCAN_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    pair(
        &a,
        Request::PairSetOwnName {
            name: "Redmi".into(),
        },
    )
    .await;
    pair(&b, Request::PairSetOwnName { name: "Pix".into() }).await;
    let mut last_invite = String::new();
    for i in 0..10 {
        let qr = pair(
            &b,
            Request::PairQrCreate {
                internet_invite: None,
            },
        )
        .await;
        let invite_id = qr["invite_id"].as_str().unwrap().to_owned();
        let scanned = pair(
            &a,
            Request::PairScan {
                source: PairSource::Camera,
                text: qr["text"].as_str().unwrap().to_owned(),
                also_internet: Some(false),
            },
        )
        .await;
        assert_eq!(scanned["kind"], "pairing");
        let st = wait_status_state(&a, "state", "outgoing", "challenged").await;
        assert_eq!(st["outgoing"]["invite_id"], json!(invite_id));
        last_invite = invite_id;
        if i == 4 {
            a.stop().await;
            start_pair_peer(&mut a, &b, Vec::new()).await;
            pair(
                &a,
                Request::PairSetOwnName {
                    name: "Redmi".into(),
                },
            )
            .await;
        }
    }
    let st = status(&a).await;
    assert_eq!(st["outgoing"]["invite_id"], json!(last_invite));
    assert_eq!(st["outgoing"]["state"], "challenged");
    let file: Value =
        serde_json::from_slice(&std::fs::read(pair_file(&a, ".pair-pending.json")).unwrap())
            .unwrap();
    let rows = file["entries"].as_array().unwrap();
    assert!(rows.iter().filter(|e| e["superseded"] == true).count() >= 9);
    assert!(rows.iter().all(|e| e["b_pk"] == json!(b.key)));

    // The next (good) scan is not refused and completes despite the ten older rows.
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let good_invite = qr["invite_id"].as_str().unwrap().to_owned();
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    let a_st = wait_status_state(&a, "state", "outgoing", "challenged").await;
    assert_eq!(a_st["outgoing"]["invite_id"], json!(good_invite));
    let digits = a_st["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    let b_in = status(&b).await;
    let sid = b_in["incoming"]["session_id"].as_str().unwrap().to_owned();
    let decided = pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert_eq!(decided["finishing"], true);
    wait_for("A completes the good scan", || async {
        status(&a).await["completed"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    })
    .await;
    assert_eq!(a.node().state.contact(&b.id), Some(b.key));
    assert_eq!(b.node().state.contact(&a.id), Some(a.key));
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_status_offers_a_saved_pending_name_for_a_contact_still_on_the_phone() {
    let (mut a, mut b) = (Peer::new("NAME_A"), Peer::new("NAME_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    pair(
        &a,
        Request::PairSetOwnName {
            name: "Redmi".into(),
        },
    )
    .await;
    pair(&b, Request::PairSetOwnName { name: "Pix".into() }).await;
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("B incoming request", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let b_status = status(&b).await;
    let session_id = b_status["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let a_status = wait_status_state(&a, "state", "outgoing", "challenged").await;
    assert_eq!(a_status["outgoing"]["name"], "Pix");
    let code = a_status["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    pair(
        &b,
        Request::PairDecide {
            session_id,
            digits: code,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    wait_for("A completed", || async {
        status(&a).await["completed"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["name"] == "Pix"))
    })
    .await;
    pair(&a, Request::PairSaved { public_key: b.key }).await;
    let after = status(&a).await;
    assert!(after["completed"].as_array().unwrap().is_empty());
    let names = after["saved_names"].as_array().unwrap();
    assert!(
        names
            .iter()
            .any(|row| row["public_key"] == json!(b.key) && row["name"] == "Pix"),
        "saved pending name missing: {names:?}"
    );
    // A deleted contact is never offered a name back.
    pair(&a, Request::ContactForget { contact: b.id }).await;
    assert!(
        status(&a).await["saved_names"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    a.stop().await;
    b.stop().await;
}

mod far;
mod security;
mod security2;
