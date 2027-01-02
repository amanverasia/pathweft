//! Phase 5C-1 (A8–A11): group invitations over internet bindings. No relays: each test moves
//! the one-shot internet queue (A2) by hand into the other node's endpoint, so every request and
//! every reply is seen, counted or dropped on purpose.
use super::group_messages as gm;
use super::internet_chat::{now, offline_group, services, services_at, wait_for};
use super::*;
use crate::groups::Operation;
use crate::internet::core_adapter::PeerRoute;
use crate::internet::journal::Store;
use crate::internet::publisher::Target;
use crate::internet::service::InternetService;
use crate::internet::service::StaticRoutes;
use crate::internet::service::chat_relay::settings;
use pathweft_core::group::EventBody;
use pathweft_core::group_invite::{Invitation, InvitationBinding, InvitationKind, InvitationPage};
use pathweft_core::internet::keys::{Purpose, TransportMasterSecret};
use std::sync::atomic::AtomicU64;

/// One simulated internet clock for the whole file (the services take a plain `fn`), so the
/// tests take turns: one moving it hours ahead must not race another resetting it.
static CLOCK: AtomicU64 = AtomicU64::new(0);
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
fn clock() -> u64 {
    CLOCK.load(Ordering::Relaxed)
}

async fn pair() -> (Peer, Peer) {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start(&[&b], &[]).await;
    b.start(&[&a], &[]).await;
    (a, b)
}

/// A relay hop takes longer than the 10-second spacing (A10), so the receiver's pacing moves on.
fn later(to: &Peer) {
    to.node()
        .state
        .invitations
        .advance_pacing_for_test(Duration::from_secs(11));
}

/// What the relays would carry from `from` to `to`: every queued request, and each reply straight
/// back. Returns the replies per request; each request gets at most one.
async fn pump(from: &Peer, to: &Peer) -> Vec<usize> {
    let mut counts = vec![];
    for send in from.node().state.internet_sends(clock()) {
        from.node().state.finish_internet_send(send.packet.id);
        later(to);
        let replies = to.node().state.receive_internet(send.packet).await.unwrap();
        assert!(replies.len() <= 1, "one reply per request at most");
        counts.push(replies.len());
        for (reply, _, _) in replies {
            assert!(
                from.node()
                    .state
                    .receive_internet(reply)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
    }
    counts
}

/// As `pump`, but the replies are lost on the way back.
async fn pump_losing_replies(from: &Peer, to: &Peer) -> Vec<usize> {
    let mut counts = vec![];
    for send in from.node().state.internet_sends(clock()) {
        from.node().state.finish_internet_send(send.packet.id);
        later(to);
        counts.push(
            to.node()
                .state
                .receive_internet(send.packet)
                .await
                .unwrap()
                .len(),
        );
    }
    counts
}

/// Skip the 10-second spacing on both sides, then run each node's invitation pass.
async fn pass(peers: &[&Peer]) {
    for peer in peers {
        peer.node()
            .state
            .invitations
            .advance_pacing_for_test(Duration::from_secs(11));
    }
    for peer in peers {
        peer.node().state.invitation_pass().await;
    }
}

fn queued(peer: &Peer) -> usize {
    peer.node().state.internet_sends(clock()).len()
}

/// The saved open stage of `group`'s first offer, as the node wrote it to disk.
fn saved_stage(peer: &Peer, group: NodeId) -> Value {
    let path = peer
        .dir
        .0
        .join(format!("control.sock.group-invite-{group}.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// A fresh, correctly signed and sealed Fetch for `offer`, from `b` to `a`.
fn fresh_fetch(
    a: &Peer,
    b: &Peer,
    group: NodeId,
    offer: Uuid,
    page: u16,
) -> pathweft_core::Envelope {
    let fetch = Invitation::sign(
        &b.node().state.identity,
        a.key,
        group,
        offer,
        InvitationKind::Fetch,
        &page.to_be_bytes(),
        None,
    )
    .unwrap();
    b.node()
        .state
        .identity
        .seal(a.key, Payload::GroupInvitation(fetch))
        .unwrap()
}

/// The owner's invitation row for `offer`.
async fn row(peer: &Peer, offer: Uuid) -> Value {
    let list = gm::request(peer, Request::GroupInvitations).await;
    list["invitations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["offer"] == json!(offer))
        .cloned()
        .unwrap_or(Value::Null)
}

async fn invite(admin: &Peer, to: &Peer, group: NodeId) -> Uuid {
    invite_for(admin, to, group, None).await
}

async fn invite_for(admin: &Peer, to: &Peer, group: NodeId, lifetime_ms: Option<u64>) -> Uuid {
    let result = gm::request(
        admin,
        Request::GroupInvite {
            group,
            contact: Some(to.id),
            card: None,
            label: String::new(),
            via: None,
            lifetime_ms,
        },
    )
    .await;
    serde_json::from_value(result["offer"].clone()).unwrap()
}

fn members(peer: &Peer, group: NodeId) -> std::collections::BTreeSet<NodeId> {
    peer.node()
        .state
        .groups
        .group_members(group)
        .unwrap_or_default()
}

/// `a`'s endpoint with a route to each of `peers`, so each looks reachable over the internet
/// from `a` (the other side needs no running service for that).
fn service_to(a: &Peer, peers: &[&Peer], clock: fn() -> u64) -> InternetService {
    let derive = |owner: &Peer, peer: &Peer| {
        TransportMasterSecret::generate()
            .derive(owner.id, Purpose::Pairwise(peer.id), 1)
            .unwrap()
    };
    let mut pairs = Vec::new();
    for peer in peers {
        let (mine, _mine_public) = derive(a, peer);
        let (_, their_public) = derive(peer, a);
        pairs.push((
            PeerRoute {
                receiving_secret: mine.clone(),
                sender_transport_key: their_public,
                sender_public_key: peer.key,
            },
            Target {
                recipient: their_public,
                signer: mine,
                relays: Vec::new(),
            },
        ));
    }
    let routes = StaticRoutes {
        version: 1,
        pairs,
        group_copies: true,
        delay: 0,
    };
    InternetService::new(
        a.node(),
        Store::new(&a.dir.0, *a.id.as_bytes()),
        Arc::new(routes),
        clock,
    )
}

/// An add of a stranger written into the log without being sent.
async fn quiet_add(owner: &Peer, group: NodeId) -> PublicKey {
    let key = Identity::generate().unwrap().public_key();
    owner
        .node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: key,
                replaces: None,
                label: String::new(),
            }),
        )
        .await
        .unwrap();
    key
}

/// Both nodes connected over the internet (bit 1 on), no relays, a group held by `a` alone.
async fn setup() -> (Peer, Peer, NodeId, InternetService, InternetService) {
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b) = pair().await;
    let group = offline_group(&a, &[]).await;
    let (mut sa, mut sb) = services(&a, &b, &[], clock);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    sb.enable(settings(&[], Default::default())).await.unwrap();
    assert!(a.node().state.internet_membership(b.id));
    assert!(b.node().state.internet_membership(a.id));
    (a, b, group, sa, sb)
}

/// Offer, then every page: B ends with an invitation ready to accept.
async fn offer_and_pages(a: &Peer, b: &Peer, group: NodeId) -> Uuid {
    offer_and_pages_for(a, b, group, None).await
}

async fn offer_and_pages_for(a: &Peer, b: &Peer, group: NodeId, lifetime_ms: Option<u64>) -> Uuid {
    let offer = invite_for(a, b, group, lifetime_ms).await;
    // The offer goes over the internet at once and gets no reply.
    assert_eq!(pump(a, b).await, vec![0]);
    assert_eq!(row(b, offer).await["phase"], "collecting");
    assert_eq!(row(a, offer).await["phase"], "outbound");
    while row(b, offer).await["phase"] == "collecting" {
        pass(&[b]).await;
        assert_eq!(pump(b, a).await, vec![1], "each Fetch gets its page");
    }
    assert_eq!(row(b, offer).await["phase"], "ready");
    // A8.4: the first Fetch showed that the offer arrived.
    assert_eq!(row(a, offer).await["phase"], "delivered");
    assert_eq!(row(a, offer).await["lane"], "internet");
    assert_eq!(row(b, offer).await["lane"], "internet");
    offer
}

#[tokio::test]
async fn an_internet_contact_is_invited_accepts_hours_later_and_joins() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = offer_and_pages(&a, &b, group).await;
    // The owner decides hours later; nothing goes out meanwhile.
    CLOCK.fetch_add(3 * 3600, Ordering::Relaxed);
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert_eq!(row(&b, offer).await["phase"], "joined");
    assert!(members(&a, group).contains(&b.id));
    assert!(members(&b, group).contains(&a.id) && members(&b, group).contains(&b.id));
    // Nothing more is asked once joined.
    pass(&[&a, &b]).await;
    assert_eq!(queued(&b), 0);
    // The new member posts, and the post goes to the admin over 5A.
    assert!(b.node().state.internet_group(group, a.id));
    gm::send(&b, group, "hello").await;
    wait_for(|| !b.node().state.internet_group_rows().is_empty()).await;
    let copy = b.node().state.internet_group_rows()[0].packet.clone();
    a.node().state.receive_internet(copy).await.unwrap();
    assert_eq!(gm::messages(&a, group).await.len(), 1);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_decline_over_the_internet_is_closed_on_both_sides() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = offer_and_pages(&a, &b, group).await;
    gm::request(&b, Request::GroupInviteDecline { group, offer }).await;
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert_eq!(row(&a, offer).await["phase"], "declined");
    assert_eq!(row(&b, offer).await["phase"], "declined");
    assert!(!members(&a, group).contains(&b.id));
    pass(&[&a, &b]).await;
    assert_eq!(queued(&a) + queued(&b), 0);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn an_accept_and_its_decline_arriving_together_are_both_answered() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = offer_and_pages(&a, &b, group).await;
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    let accept = b.node().state.internet_sends(clock()).pop().unwrap();
    b.node().state.finish_internet_send(accept.packet.id);
    // A answers the Accept; its reply is kept for later.
    let replies = a
        .node()
        .state
        .receive_internet(accept.packet)
        .await
        .unwrap();
    assert_eq!(replies.len(), 1);
    // The Decline follows within milliseconds, with no later() in between.
    gm::request(&b, Request::GroupInviteDecline { group, offer }).await;
    pass(&[&b]).await;
    let decline = b.node().state.internet_sends(clock()).pop().unwrap();
    b.node().state.finish_internet_send(decline.packet.id);
    let replies = a
        .node()
        .state
        .receive_internet(decline.packet)
        .await
        .unwrap();
    assert_eq!(replies.len(), 1, "the Decline is answered too");
    // The Accept added B, and the Decline's leave removed it again.
    assert!(!members(&a, group).contains(&b.id));
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_joined_member_who_declines_leaves_over_the_internet() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = offer_and_pages(&a, &b, group).await;
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    // The confirmation is lost: B stays accepted, and then changes its mind.
    assert_eq!(pump_losing_replies(&b, &a).await, vec![1]);
    assert!(members(&a, group).contains(&b.id));
    gm::request(&b, Request::GroupInviteDecline { group, offer }).await;
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    // The decline carried B's leave, so A no longer counts B.
    assert!(!members(&a, group).contains(&b.id));
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_lost_confirmation_is_recovered_by_the_reissued_accept() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = offer_and_pages(&a, &b, group).await;
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    assert_eq!(pump_losing_replies(&b, &a).await, vec![1]);
    assert_eq!(row(&b, offer).await["phase"], "accepted");
    // Not on the 10-second tick: nothing is sent again before 30 minutes.
    CLOCK.fetch_add(29 * 60, Ordering::Relaxed);
    pass(&[&b]).await;
    assert_eq!(queued(&b), 0);
    CLOCK.fetch_add(60, Ordering::Relaxed);
    pass(&[&b]).await;
    // The same signed Accept in a fresh envelope gets the same confirmation.
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert_eq!(row(&b, offer).await["phase"], "joined");
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_lost_page_is_recovered_by_the_reissued_fetch_on_the_schedule() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = invite(&a, &b, group).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    pass(&[&b]).await;
    assert_eq!(pump_losing_replies(&b, &a).await, vec![1]);
    assert_eq!(row(&b, offer).await["phase"], "collecting");
    // 30 minutes, then 2 hours, then every 6 hours.
    for gap in [30 * 60, 2 * 3600, 6 * 3600, 6 * 3600] {
        CLOCK.fetch_add(gap - 1, Ordering::Relaxed);
        pass(&[&b]).await;
        assert_eq!(queued(&b), 0, "nothing before the next re-issue");
        CLOCK.fetch_add(1, Ordering::Relaxed);
        pass(&[&b]).await;
        assert_eq!(pump_losing_replies(&b, &a).await, vec![1]);
    }
    CLOCK.fetch_add(6 * 3600, Ordering::Relaxed);
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert_eq!(row(&b, offer).await["phase"], "ready");
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_replayed_request_gets_no_reply() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    invite(&a, &b, group).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    pass(&[&b]).await;
    let fetch = b.node().state.internet_sends(clock()).pop().unwrap();
    b.node().state.finish_internet_send(fetch.packet.id);
    assert_eq!(
        a.node()
            .state
            .receive_internet(fetch.packet.clone())
            .await
            .unwrap()
            .len(),
        1
    );
    // An hour on, pacing allows the envelope again: only the replay check can drop it.
    a.node()
        .state
        .invitations
        .advance_pacing_for_test(Duration::from_secs(3600));
    assert!(
        a.node()
            .state
            .receive_internet(fetch.packet)
            .await
            .unwrap()
            .is_empty()
    );
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn the_sixty_fifth_repeated_internet_request_in_an_hour_gets_no_reply() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = invite(&a, &b, group).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    // The first Fetch is honest progress; repeated requests for the same page use the small
    // bound of 64 an hour (E-143 review). Back to back, with no later(): a relay may deliver a
    // batch at once after an offline phone, so the ten-second spacing does not apply.
    for request in 0..65 {
        assert_eq!(
            a.node()
                .state
                .receive_internet(fresh_fetch(&a, &b, group, offer, 0))
                .await
                .unwrap()
                .len(),
            1,
            "request {request}"
        );
    }
    // The sixty-fifth repeat (after the honest first page) is just as valid and still gets
    // nothing.
    assert!(
        a.node()
            .state
            .receive_internet(fresh_fetch(&a, &b, group, offer, 0))
            .await
            .unwrap()
            .is_empty()
    );
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_link_proof_over_the_internet_is_dropped() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = invite(&a, &b, group).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    let link = pathweft_core::link::LinkBinding::for_test(1);
    let proof = Invitation::sign(
        &b.node().state.identity,
        a.key,
        group,
        offer,
        InvitationKind::LinkProof,
        &[],
        Some(InvitationBinding::Protected(&link)),
    )
    .unwrap();
    let packet = b
        .node()
        .state
        .identity
        .seal(a.key, Payload::GroupInvitation(proof))
        .unwrap();
    assert!(
        a.node()
            .state
            .receive_internet(packet)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(row(&a, offer).await["phase"], "outbound");
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn requests_from_a_blocked_unpinned_or_public_relay_sender_get_no_reply() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = invite(&a, &b, group).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    // Blocked. The block is written straight into the list, so the stage stays open and only
    // the request path can refuse the Fetch.
    a.node().state.blocks.lock().unwrap().block(b.id).unwrap();
    later(&a);
    assert!(
        a.node()
            .state
            .receive_internet(fresh_fetch(&a, &b, group, offer, 0))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(row(&a, offer).await["phase"], "outbound");
    a.node().state.blocks.lock().unwrap().unblock(b.id).unwrap();
    // Not a pinned contact.
    assert!(
        a.node()
            .state
            .contacts
            .write()
            .unwrap()
            .remove(&b.id)
            .is_some()
    );
    later(&a);
    assert!(
        a.node()
            .state
            .receive_internet(fresh_fetch(&a, &b, group, offer, 0))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(row(&a, offer).await["phase"], "outbound");
    a.node().state.contacts.write().unwrap().insert(b.id, b.key);
    sa.stop().await;
    sb.stop().await;

    // A public relay answers no invitation request, even from a pinned peer.
    let mut c = Peer::new("c");
    start_peer_config(&mut c, |config| config.public_relay = true).await;
    c.node().state.contacts.write().unwrap().insert(b.id, b.key);
    let mut sc = service_to(&c, &[&b], clock);
    sc.enable(settings(&[], Default::default())).await.unwrap();
    later(&c);
    assert!(
        c.node()
            .state
            .receive_internet(fresh_fetch(&c, &b, group, offer, 0))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(queued(&c), 0);
    sc.stop().await;
    c.stop().await;
}

#[tokio::test]
async fn an_answer_that_matches_no_request_is_dropped() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = offer_and_pages(&a, &b, group).await;
    // B waits on nothing (ready, undecided): a page or a confirmation from A changes nothing.
    let stale = Invitation::sign(
        &a.node().state.identity,
        b.key,
        group,
        offer,
        InvitationKind::Closed,
        &[0; 64],
        None,
    )
    .unwrap();
    let packet = a
        .node()
        .state
        .identity
        .seal(b.key, Payload::GroupInvitation(stale))
        .unwrap();
    assert!(
        b.node()
            .state
            .receive_internet(packet)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(row(&b, offer).await["phase"], "ready");
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_proof_over_twenty_four_events_waits_for_nearby() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    // 26 more events: stranger adds and their removals keep the group small.
    for _ in 0..13 {
        let key = quiet_add(&a, group).await;
        a.node()
            .state
            .group_operation_raw(
                Some(group),
                Operation::Write(EventBody::Remove(key.node_id())),
            )
            .await
            .unwrap();
    }
    assert!(members(&a, group).len() < 8);
    let offer = invite(&a, &b, group).await;
    pass(&[&a]).await;
    assert_eq!(queued(&a), 0);
    let row = row(&a, offer).await;
    assert_eq!(row["phase"], "outbound");
    assert_eq!(row["internet_proof_too_long"], true);
    assert_eq!(row["lane"], "nearby");
    sa.stop().await;
    sb.stop().await;
}

/// Adds and removes strangers so the group's proof grows by two events each round.
async fn grow(a: &Peer, group: NodeId, rounds: usize) {
    for _ in 0..rounds {
        let key = quiet_add(a, group).await;
        a.node()
            .state
            .group_operation_raw(
                Some(group),
                Operation::Write(EventBody::Remove(key.node_id())),
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn twenty_four_proof_events_fit_the_internet_and_twenty_five_do_not() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    grow(&a, group, 11).await;
    quiet_add(&a, group).await;
    let offer = invite(&a, &b, group).await;
    assert_eq!(
        saved_stage(&a, group)["proof"].as_array().unwrap().len(),
        24
    );
    assert_eq!(row(&a, offer).await["internet_proof_too_long"], false);
    assert_eq!(pump(&a, &b).await, vec![0]);
    for page in 0..8 {
        pass(&[&b]).await;
        assert_eq!(pump(&b, &a).await, vec![1], "page {page}");
    }
    assert_eq!(row(&b, offer).await["phase"], "ready");
    assert_eq!(
        saved_stage(&b, group)["proof"].as_array().unwrap().len(),
        24
    );
    sa.stop().await;
    sb.stop().await;

    // One event more: the inviter gives no reply to an internet Fetch at all.
    let (a, b, group, mut sa, mut sb) = setup().await;
    grow(&a, group, 12).await;
    let offer = invite(&a, &b, group).await;
    assert_eq!(
        saved_stage(&a, group)["proof"].as_array().unwrap().len(),
        25
    );
    assert_eq!(row(&a, offer).await["internet_proof_too_long"], true);
    later(&a);
    assert!(
        a.node()
            .state
            .receive_internet(fresh_fetch(&a, &b, group, offer, 0))
            .await
            .unwrap()
            .is_empty()
    );
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn pages_past_the_internet_limit_are_refused() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    grow(&a, group, 11).await;
    quiet_add(&a, group).await;
    let offer = invite(&a, &b, group).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    let stage = saved_stage(&a, group);
    let signed: Invitation = serde_json::from_value(stage["signed_offer"].clone()).unwrap();
    let digest = signed.offer_digest(a.key, b.key).unwrap();
    let proof: Vec<Vec<u8>> = stage["proof"]
        .as_array()
        .unwrap()
        .iter()
        .map(|wire| hex::decode(wire.as_str().unwrap()).unwrap())
        .collect();
    assert_eq!(proof.len(), 24);
    // The inviter signs every page itself, none of them final, so B keeps collecting.
    let page = |index: u16| {
        let start = index as usize * 3 % proof.len();
        InvitationPage {
            digest,
            index,
            final_page: false,
            events: proof[start..][..3].iter().map(Vec::as_slice).collect(),
        }
        .encode()
        .unwrap()
    };
    let deliver = |index: u16| {
        let answer = Invitation::sign(
            &a.node().state.identity,
            b.key,
            group,
            offer,
            InvitationKind::Page,
            &page(index),
            None,
        )
        .unwrap();
        a.node()
            .state
            .identity
            .seal(b.key, Payload::GroupInvitation(answer))
            .unwrap()
    };
    for index in 0..8 {
        later(&b);
        assert!(
            b.node()
                .state
                .receive_internet(deliver(index))
                .await
                .unwrap()
                .is_empty(),
            "page {index} is taken"
        );
        assert_eq!(saved_stage(&b, group)["page"], u64::from(index) + 1);
    }
    let before = saved_stage(&b, group);
    assert_eq!(before["page"], 8);
    assert_eq!(before["proof"].as_array().unwrap().len(), 24);
    // A ninth page, valid apart from the internet's limit.
    later(&b);
    assert!(
        b.node()
            .state
            .receive_internet(deliver(8))
            .await
            .unwrap()
            .is_empty()
    );
    let after = saved_stage(&b, group);
    assert_eq!(after["page"], 8);
    assert_eq!(after["proof"].as_array().unwrap().len(), 24);
    // Past the limit no further Fetch is queued, now or on the re-issue schedule.
    pass(&[&b]).await;
    assert_eq!(queued(&b), 0);
    CLOCK.fetch_add(31 * 60, Ordering::Relaxed);
    pass(&[&b]).await;
    assert_eq!(queued(&b), 0);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_ninth_member_is_invited_only_nearby() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    for _ in 0..7 {
        quiet_add(&a, group).await;
    }
    assert_eq!(members(&a, group).len(), 8);
    let offer = invite(&a, &b, group).await;
    pass(&[&a]).await;
    assert_eq!(queued(&a), 0);
    assert_eq!(row(&a, offer).await["phase"], "outbound");
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_peer_without_bit_one_is_invited_only_nearby() {
    let _serial = SERIAL.lock().await;
    // Without bit 1 the offer stays nearby; with it the same steps queue it (the control).
    for (version, reachable) in [(2, false), (1, true)] {
        CLOCK.store(now(), Ordering::Relaxed);
        let (a, b) = pair().await;
        let group = offline_group(&a, &[]).await;
        let (mut sa, mut sb) = services_at(&a, &b, &[], clock, version);
        sa.enable(settings(&[], Default::default())).await.unwrap();
        sb.enable(settings(&[], Default::default())).await.unwrap();
        assert_eq!(
            a.node().state.internet_membership(b.id),
            reachable,
            "bit 1 of the peer"
        );
        let offer = invite(&a, &b, group).await;
        pass(&[&a]).await;
        assert_eq!(queued(&a), usize::from(reachable), "bit 1 of the peer");
        assert_eq!(row(&a, offer).await["phase"], "outbound");
        sa.stop().await;
        sb.stop().await;
    }
}

#[tokio::test]
async fn the_network_view_says_who_can_be_invited_over_the_internet() {
    let _serial = SERIAL.lock().await;
    let (a, b, _group, mut sa, mut sb) = setup().await;
    let view = gm::request(
        &a,
        Request::Network {
            contact: Some(b.id),
            after: None,
            watching: false,
            start: 0,
        },
    )
    .await;
    assert_eq!(view["people"][0]["internet_reachable"], true);
    sa.stop().await;
    let view = gm::request(
        &a,
        Request::Network {
            contact: Some(b.id),
            after: None,
            watching: false,
            start: 0,
        },
    )
    .await;
    assert!(view["people"][0].get("internet_reachable").is_none());
    sb.stop().await;
}

#[tokio::test]
async fn an_expired_offer_sends_nothing_more_over_the_internet() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    // The pages arrive, but B decides nothing before the offer runs out.
    let offer = offer_and_pages_for(&a, &b, group, Some(3_000)).await;
    sleep(Duration::from_millis(3_100)).await;
    CLOCK.fetch_add(31 * 60, Ordering::Relaxed);
    pass(&[&a, &b]).await;
    assert_eq!(queued(&a) + queued(&b), 0);
    assert_eq!(row(&a, offer).await["phase"], "expired");
    assert_eq!(row(&b, offer).await["phase"], "expired");
    // A Fetch for the expired offer that still reaches A gets no answer at all.
    later(&a);
    let replies = a
        .node()
        .state
        .receive_internet(fresh_fetch(&a, &b, group, offer, 0))
        .await
        .unwrap();
    assert!(replies.is_empty());
    assert_eq!(row(&a, offer).await["phase"], "expired");
    assert!(!members(&a, group).contains(&b.id));

    // A Fetch is outstanding (sent, its page lost) when the offer runs out: no re-issue.
    let offer = invite_for(&a, &b, group, Some(3_000)).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    pass(&[&b]).await;
    assert_eq!(pump_losing_replies(&b, &a).await, vec![1]);
    assert_eq!(row(&b, offer).await["phase"], "collecting");
    sleep(Duration::from_millis(3_100)).await;
    CLOCK.fetch_add(31 * 60, Ordering::Relaxed);
    pass(&[&a, &b]).await;
    assert_eq!(queued(&a) + queued(&b), 0, "no re-issue follows");
    assert_eq!(row(&b, offer).await["phase"], "expired");
    // The late Fetch of the outstanding request gets an empty reply.
    later(&a);
    assert!(
        a.node()
            .state
            .receive_internet(fresh_fetch(&a, &b, group, offer, 0))
            .await
            .unwrap()
            .is_empty()
    );
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_direct_exchange_envelope_without_an_internet_worker_waits() {
    let _serial = SERIAL.lock().await;
    CLOCK.store(now(), Ordering::Relaxed);
    // No internet binding at all: the pair only ever meets nearby.
    let (a, b) = pair().await;
    let group = offline_group(&a, &[]).await;
    let offer = invite(&a, &b, group).await;
    // A Fetch sealed exactly as a direct exchange seals it (`packet_for`).
    let fetch = Invitation::sign(
        &b.node().state.identity,
        a.key,
        group,
        offer,
        InvitationKind::Fetch,
        &0_u16.to_be_bytes(),
        None,
    )
    .unwrap();
    let mut packet = b
        .node()
        .state
        .identity
        .seal(a.key, Payload::GroupInvitation(fetch))
        .unwrap();
    packet.remaining_hops = 0;
    // No worker is installed: this is a wait for one, not a refusal. Nothing
    // is accepted and no invitation state changes.
    let err = a.node().state.receive_internet(packet).await.unwrap_err();
    assert!(
        err.downcast_ref::<crate::node::internet::RoutesStale>()
            .is_some()
    );
    assert_eq!(row(&a, offer).await["phase"], "outbound");
}

#[tokio::test]
async fn a_removed_member_is_invited_again_over_the_internet() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = offer_and_pages(&a, &b, group).await;
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert!(members(&a, group).contains(&b.id));
    // D-82: removed, with the removal applied on both sides.
    gm::request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    let log = gm::request(&a, Request::GroupExport { group, start: 2 }).await;
    gm::request(
        &b,
        Request::GroupIngest {
            group,
            contact: a.id,
            events: serde_json::from_value(log["events"].clone()).unwrap(),
        },
    )
    .await;
    assert!(!members(&b, group).contains(&b.id));
    // Leftover summaries from the removal are not part of the exchange.
    for peer in [&a, &b] {
        for send in peer.node().state.internet_sends(clock()) {
            peer.node().state.finish_internet_send(send.packet.id);
        }
    }
    let again = offer_and_pages(&a, &b, group).await;
    assert_ne!(again, offer);
    assert_eq!(row(&b, again).await["preview"]["former"], "removed");
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer: again,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert_eq!(row(&b, again).await["phase"], "joined");
    assert!(members(&a, group).contains(&b.id));
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_decline_withdraws_a_queued_accept() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = offer_and_pages(&a, &b, group).await;
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    let accept = b.node().state.internet_sends(clock()).pop().unwrap();
    assert!(b.node().state.internet_send_due(&accept));
    // B changes its mind before the Accept is written.
    gm::request(&b, Request::GroupInviteDecline { group, offer }).await;
    assert!(!b.node().state.internet_send_due(&accept));
    // The stale Accept is dropped and the Decline goes out instead.
    b.node().state.finish_internet_send(accept.packet.id);
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert!(!members(&a, group).contains(&b.id));
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_queued_offer_goes_only_while_the_stage_may_still_use_the_internet() {
    let _serial = SERIAL.lock().await;
    for case in 0..4 {
        let (a, b, group, mut sa, mut sb) = setup().await;
        let offer = invite_for(&a, &b, group, Some(3_000)).await;
        let send = a.node().state.internet_sends(clock()).pop().unwrap();
        assert!(a.node().state.internet_send_due(&send), "case {case}");
        match case {
            // Still open: due.
            0 => {}
            // The invitee is blocked.
            1 => {
                gm::request(&a, Request::ContactBlock { contact: b.id }).await;
            }
            // The group fills to eight members.
            2 => {
                for _ in 0..7 {
                    quiet_add(&a, group).await;
                }
                assert_eq!(members(&a, group).len(), 8);
            }
            // The offer expired and its stage closed.
            _ => {
                sleep(Duration::from_millis(3_100)).await;
                pass(&[&a]).await;
                assert_eq!(row(&a, offer).await["phase"], "expired");
            }
        }
        assert_eq!(
            a.node().state.internet_send_due(&send),
            case == 0,
            "case {case}"
        );
        sa.stop().await;
        sb.stop().await;
    }
}

#[tokio::test]
async fn a_seventh_member_fills_the_group_over_the_internet() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    for _ in 0..6 {
        quiet_add(&a, group).await;
    }
    assert_eq!(members(&a, group).len(), 7);
    let offer = offer_and_pages(&a, &b, group).await;
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert_eq!(members(&a, group).len(), 8);
    assert!(members(&a, group).contains(&b.id));
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_second_open_offer_waits_for_the_first_over_the_internet() {
    let _serial = SERIAL.lock().await;
    CLOCK.store(now(), Ordering::Relaxed);
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    let c = Peer::new("c");
    a.start(&[&b, &c], &[]).await;
    b.start(&[&a], &[]).await;
    let group = offline_group(&a, &[]).await;
    for _ in 0..6 {
        quiet_add(&a, group).await;
    }
    assert_eq!(members(&a, group).len(), 7);
    let mut sa = service_to(&a, &[&b, &c], clock);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    assert!(a.node().state.internet_membership(b.id));
    assert!(a.node().state.internet_membership(c.id));
    let first = invite(&a, &b, group).await;
    assert_eq!(queued(&a), 1);
    let second = invite(&a, &c, group).await;
    // Seven members, the first offer and this one would make nine: only the first goes.
    assert_eq!(queued(&a), 1);
    let sends = a.node().state.internet_sends(clock());
    assert_eq!(sends[0].request.unwrap().offer, first);
    assert_eq!(row(&a, second).await["lane"], "nearby");
    sa.stop().await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn a_second_offer_with_a_shorter_lifetime_waits_for_the_first() {
    let _serial = SERIAL.lock().await;
    CLOCK.store(now(), Ordering::Relaxed);
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    let c = Peer::new("c");
    a.start(&[&b, &c], &[]).await;
    b.start(&[&a], &[]).await;
    let group = offline_group(&a, &[]).await;
    for _ in 0..6 {
        quiet_add(&a, group).await;
    }
    assert_eq!(members(&a, group).len(), 7);
    let mut sa = service_to(&a, &[&b, &c], clock);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    let first = invite(&a, &b, group).await;
    assert_eq!(queued(&a), 1);
    // The second expires sooner, but the first has already gone out, so it still comes first.
    let second = invite_for(&a, &c, group, Some(60_000)).await;
    assert_eq!(queued(&a), 1, "the sent offer still holds the place");
    let sends = a.node().state.internet_sends(clock());
    assert_eq!(sends[0].request.unwrap().offer, first);
    assert_eq!(row(&a, second).await["lane"], "nearby");
    sa.stop().await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn two_sent_offers_do_not_block_each_other() {
    let _serial = SERIAL.lock().await;
    CLOCK.store(now(), Ordering::Relaxed);
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    let c = Peer::new("c");
    a.start(&[&b, &c], &[]).await;
    b.start(&[&a], &[]).await;
    let group = offline_group(&a, &[]).await;
    for _ in 0..4 {
        quiet_add(&a, group).await;
    }
    assert_eq!(members(&a, group).len(), 5);
    let mut sa = service_to(&a, &[&b, &c], clock);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    // Five members leave room for both: the longer-lived offer first, then a shorter one.
    let first = invite_for(&a, &b, group, Some(600_000)).await;
    assert_eq!(queued(&a), 1);
    let second = invite_for(&a, &c, group, Some(300_000)).await;
    assert_eq!(queued(&a), 2, "both are queued at five members");
    // Two more members join: seven now, and both offers are sent and still open.
    quiet_add(&a, group).await;
    quiet_add(&a, group).await;
    assert_eq!(members(&a, group).len(), 7);
    assert_eq!(queued(&a), 2);
    let due: Vec<Uuid> = a
        .node()
        .state
        .internet_sends(clock())
        .iter()
        .filter(|send| a.node().state.internet_send_due(send))
        .filter_map(|send| send.request.map(|request| request.offer))
        .collect();
    // One place is left, so exactly one stays: the one with the smaller
    // (expiry, offer) key, here the shorter-lived second offer.
    assert_eq!(due, vec![second], "exactly one offer stays ahead");
    assert!(!due.contains(&first));
    sa.stop().await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn a_full_group_takes_no_further_fetch_or_accept_over_the_internet() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    for _ in 0..6 {
        quiet_add(&a, group).await;
    }
    let offer = offer_and_pages(&a, &b, group).await;
    quiet_add(&a, group).await;
    assert_eq!(members(&a, group).len(), 8);
    // A Fetch gets no page.
    later(&a);
    let fetch = Invitation::sign(
        &b.node().state.identity,
        a.key,
        group,
        offer,
        InvitationKind::Fetch,
        &0_u16.to_be_bytes(),
        None,
    )
    .unwrap();
    let packet = b
        .node()
        .state
        .identity
        .seal(a.key, Payload::GroupInvitation(fetch))
        .unwrap();
    assert!(
        a.node()
            .state
            .receive_internet(packet)
            .await
            .unwrap()
            .is_empty()
    );
    // An Accept gets no reply and adds nobody.
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![0]);
    assert!(!members(&a, group).contains(&b.id));
    assert_eq!(members(&a, group).len(), 8);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_group_of_seven_answers_a_fetch_and_accepts_one_more() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    for _ in 0..6 {
        quiet_add(&a, group).await;
    }
    let offer = offer_and_pages(&a, &b, group).await;
    // Control for the Fetch: with seven members the page is produced.
    later(&a);
    let fetch = Invitation::sign(
        &b.node().state.identity,
        a.key,
        group,
        offer,
        InvitationKind::Fetch,
        &0_u16.to_be_bytes(),
        None,
    )
    .unwrap();
    let packet = b
        .node()
        .state
        .identity
        .seal(a.key, Payload::GroupInvitation(fetch))
        .unwrap();
    assert_eq!(
        a.node().state.receive_internet(packet).await.unwrap().len(),
        1
    );
    // Control for the Accept: the eighth member joins.
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert!(members(&a, group).contains(&b.id));
    assert_eq!(members(&a, group).len(), 8);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_repeated_accept_for_a_published_offer_is_answered_at_eight_members() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    for _ in 0..6 {
        quiet_add(&a, group).await;
    }
    let offer = offer_and_pages(&a, &b, group).await;
    gm::request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        },
    )
    .await;
    pass(&[&b]).await;
    let accept = b.node().state.internet_sends(clock()).pop().unwrap();
    b.node().state.finish_internet_send(accept.packet.id);
    let replies = a
        .node()
        .state
        .receive_internet(accept.packet.clone())
        .await
        .unwrap();
    assert_eq!(replies.len(), 1);
    assert!(members(&a, group).contains(&b.id));
    assert_eq!(members(&a, group).len(), 8);
    // B is removed and someone else takes the place: the group is full without B. This state
    // is reachable, so the repeated Accept is tested, not skipped.
    gm::request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    quiet_add(&a, group).await;
    assert_eq!(members(&a, group).len(), 8);
    assert!(!members(&a, group).contains(&b.id));
    // The same Accept arrives again: its confirmation may have been lost. A published offer
    // is still answered at 8 members without B, though the log now calls the add stale.
    let payload = a
        .node()
        .state
        .identity
        .open_authenticated(b.key, &accept.packet)
        .unwrap();
    let fresh = b.node().state.identity.seal(a.key, payload).unwrap();
    let replies = a.node().state.receive_internet(fresh).await.unwrap();
    assert_eq!(replies.len(), 1);
    let (reply, _, _) = replies.into_iter().next().unwrap();
    let opened = b
        .node()
        .state
        .identity
        .open_authenticated(a.key, &reply)
        .unwrap();
    match opened {
        Payload::GroupInvitation(invite) => {
            assert_eq!(invite.packet_kind, InvitationKind::Stale)
        }
        other => panic!("unexpected reply {other:?}"),
    }
    assert_eq!(members(&a, group).len(), 8);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn an_answer_is_matched_to_the_saved_stage_not_the_track() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    // Two proof pages.
    grow(&a, group, 2).await;
    let offer = invite(&a, &b, group).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    pass(&[&b]).await;
    // B's Fetch 0 is tracked, and A answers it.
    let fetch = b.node().state.internet_sends(clock()).pop().unwrap();
    b.node().state.finish_internet_send(fetch.packet.id);
    later(&a);
    let replies = a.node().state.receive_internet(fetch.packet).await.unwrap();
    assert_eq!(replies.len(), 1);
    let (page0, _, _) = replies.into_iter().next().unwrap();
    // A page for the next index, asked of A directly.
    later(&a);
    let replies = a
        .node()
        .state
        .receive_internet(fresh_fetch(&a, &b, group, offer, 1))
        .await
        .unwrap();
    assert_eq!(replies.len(), 1);
    let (page1, _, _) = replies.into_iter().next().unwrap();
    // The wrong kind is dropped.
    let closed = Invitation::sign(
        &a.node().state.identity,
        b.key,
        group,
        offer,
        InvitationKind::Closed,
        &[0; 64],
        None,
    )
    .unwrap();
    let packet = a
        .node()
        .state
        .identity
        .seal(b.key, Payload::GroupInvitation(closed))
        .unwrap();
    later(&b);
    assert!(
        b.node()
            .state
            .receive_internet(packet)
            .await
            .unwrap()
            .is_empty()
    );
    // The wrong page index is dropped.
    later(&b);
    assert!(
        b.node()
            .state
            .receive_internet(page1.clone())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(row(&b, offer).await["phase"], "collecting");
    // The right page is taken while the track still waits on Fetch 0.
    later(&b);
    assert!(
        b.node()
            .state
            .receive_internet(page0)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(saved_stage(&b, group)["page"], 1);
    assert_eq!(row(&b, offer).await["phase"], "collecting");
    // After a restart there is no track, and the next page is still taken.
    b.node().state.invitations.clear_tracks_for_test();
    let payload = b
        .node()
        .state
        .identity
        .open_authenticated(a.key, &page1)
        .unwrap();
    let fresh = a.node().state.identity.seal(b.key, payload).unwrap();
    later(&b);
    assert!(
        b.node()
            .state
            .receive_internet(fresh)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(row(&b, offer).await["phase"], "ready");
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_restarted_node_shows_a_waiting_offer_as_internet() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    let offer = invite(&a, &b, group).await;
    // Tracks are in memory only: after a restart the row must still see the internet lane.
    a.node().state.invitations.clear_tracks_for_test();
    assert_eq!(row(&a, offer).await["lane"], "internet");
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_sent_offer_keeps_its_place_across_a_restart() {
    let _serial = SERIAL.lock().await;
    CLOCK.store(now(), Ordering::Relaxed);
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    let c = Peer::new("c");
    a.start(&[&b, &c], &[]).await;
    b.start(&[&a], &[]).await;
    let group = offline_group(&a, &[]).await;
    for _ in 0..6 {
        quiet_add(&a, group).await;
    }
    assert_eq!(members(&a, group).len(), 7);
    let mut sa = service_to(&a, &[&b, &c], clock);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    let first = invite_for(&a, &b, group, Some(600_000)).await;
    assert_eq!(queued(&a), 1);
    let second = invite_for(&a, &c, group, Some(300_000)).await;
    assert_eq!(queued(&a), 1, "the sent offer still holds the place");
    assert_eq!(row(&a, second).await["lane"], "nearby");
    // A real restart: tracks and the one-shot queue are memory only, stages reload from disk.
    sa.stop().await;
    a.stop().await;
    a.start(&[&b, &c], &[]).await;
    let mut sa = service_to(&a, &[&b, &c], clock);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    pass(&[&a]).await;
    let sends = a.node().state.internet_sends(clock());
    assert_eq!(sends.len(), 1, "only one may go");
    assert_eq!(
        sends[0].request.unwrap().offer,
        first,
        "the sent offer is still first"
    );
    assert_eq!(row(&a, second).await["lane"], "nearby");
    sa.stop().await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn a_delivered_offer_holds_its_place_against_a_shorter_lifetime() {
    let _serial = SERIAL.lock().await;
    CLOCK.store(now(), Ordering::Relaxed);
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    let c = Peer::new("c");
    a.start(&[&b, &c], &[]).await;
    b.start(&[&a], &[]).await;
    let group = offline_group(&a, &[]).await;
    for _ in 0..6 {
        quiet_add(&a, group).await;
    }
    let (mut sa, mut sb) = (
        service_to(&a, &[&b, &c], clock),
        service_to(&b, &[&a], clock),
    );
    sa.enable(settings(&[], Default::default())).await.unwrap();
    sb.enable(settings(&[], Default::default())).await.unwrap();
    let first = invite_for(&a, &b, group, Some(600_000)).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert_eq!(row(&a, first).await["phase"], "delivered");
    // The shorter-lived offer would sort first by expiry, but the delivered one comes first.
    let second = invite_for(&a, &c, group, Some(60_000)).await;
    assert_eq!(queued(&a), 0, "the delivered offer is first");
    assert_eq!(row(&a, second).await["lane"], "nearby");
    sa.stop().await;
    sb.stop().await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn a_delivered_internet_offer_shows_its_lane_after_a_restart() {
    let _serial = SERIAL.lock().await;
    let (mut a, mut b, group, mut sa, mut sb) = setup().await;
    let offer = invite(&a, &b, group).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    pass(&[&b]).await;
    assert_eq!(pump(&b, &a).await, vec![1]);
    assert_eq!(row(&a, offer).await["phase"], "delivered");
    assert_eq!(row(&a, offer).await["lane"], "internet");
    // Restart without the internet service running.
    sa.stop().await;
    a.stop().await;
    a.start(&[&b], &[]).await;
    assert!(!a.node().state.internet_membership(b.id));
    assert_eq!(row(&a, offer).await["lane"], "internet");
    sb.stop().await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn the_send_guard_refuses_an_expired_offer() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    invite_for(&a, &b, group, Some(3_000)).await;
    let send = a.node().state.internet_sends(clock()).pop().unwrap();
    assert!(a.node().state.internet_send_due(&send));
    sleep(Duration::from_millis(3_100)).await;
    // No pass reaped or closed the stage: only the guard's expiry check can refuse it.
    assert!(!a.node().state.internet_send_due(&send));
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_clock_step_back_does_not_delay_the_reissue() {
    let _serial = SERIAL.lock().await;
    let (a, b, group, mut sa, mut sb) = setup().await;
    invite(&a, &b, group).await;
    assert_eq!(pump(&a, &b).await, vec![0]);
    pass(&[&b]).await;
    assert_eq!(queued(&b), 1);
    // The clock steps back a day: the saved send time is now in the future.
    CLOCK.fetch_sub(24 * 3600, Ordering::Relaxed);
    pass(&[&b]).await;
    assert_eq!(queued(&b), 2, "due again, not delayed");
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn an_unused_flag_is_not_written_and_an_old_stage_file_loads() {
    let _serial = SERIAL.lock().await;
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start(&[&b], &[]).await;
    b.start(&[&a], &[]).await;
    let group = offline_group(&a, &[]).await;
    let offer = invite(&a, &b, group).await;
    let saved = saved_stage(&a, group);
    assert!(
        saved.get("internet_sent").is_none(),
        "a stage that never used the internet is written as before"
    );
    // The same file, as an older build wrote it, still loads after a restart.
    a.stop().await;
    a.start(&[&b], &[]).await;
    assert_eq!(row(&a, offer).await["phase"], "outbound");
    b.stop().await;
    a.stop().await;
}
