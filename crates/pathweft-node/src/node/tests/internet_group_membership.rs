//! Phase 5B-1: group membership over internet bindings (lab relays, no local route).
use super::group_messages as gm;
use super::internet_chat::{
    now, offline_group, offline_group_with_rows, services, services_at, wait_for,
};
use super::*;
use crate::groups::Operation;
use crate::internet::service::chat_relay::{Mock, settings};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use pathweft_core::group::EventBody;
use std::sync::atomic::AtomicU64;

async fn three() -> (Peer, Peer, Peer) {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    a.start(&[&b, &c], &[]).await;
    b.start(&[&a, &c], &[]).await;
    c.start(&[&a, &b], &[]).await;
    (a, b, c)
}

fn members(peer: &Peer, group: NodeId) -> std::collections::BTreeSet<NodeId> {
    peer.node()
        .state
        .groups
        .group_members(group)
        .unwrap_or_default()
}

/// The owner's pinned-contact group control rows to `to`.
fn log_rows(from: &Peer, to: &Peer) -> Vec<outbox::Entry> {
    from.node()
        .state
        .internet_log_rows()
        .into_iter()
        .filter(|r| r.packet.destination == to.id)
        .collect()
}

fn live_log_rows(from: &Peer, to: &Peer) -> usize {
    let now_ms = outbox::now_ms().unwrap();
    log_rows(from, to)
        .iter()
        .filter(|r| r.internet_log_live(now_ms))
        .count()
}

#[allow(dead_code)]
fn dump(a: &Peer, b: &Peer) {
    let now_ms = outbox::now_ms().unwrap();
    for r in log_rows(a, b) {
        eprintln!(
            "row state={:?} notice={} live={} due={} attempted={}",
            r.state,
            r.removal_notice,
            r.internet_log_live(now_ms),
            a.node().state.internet_log_due(r.packet.id, now_ms),
            r.internet_attempted()
        );
    }
    eprintln!("a net {}", a.node().state.group_network.status());
    eprintln!("b net {}", b.node().state.group_network.status());
    eprintln!(
        "a membership(b)={}",
        a.node().state.internet_membership(b.id)
    );
    for g in a.node().state.groups.held_groups() {
        eprintln!(
            "group members a={} b={} complete b={:?} rev a={:?} b={:?}",
            members(a, g).len(),
            members(b, g).len(),
            b.node().state.groups.group_membership_complete(g),
            a.node().state.groups.group_revision(g),
            b.node().state.groups.group_revision(g),
        );
    }
}

async fn wait_or_dump(a: &Peer, b: &Peer, check: impl Fn() -> bool) {
    if timeout(Duration::from_secs(12), async {
        while !check() {
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .is_err()
    {
        dump(a, b);
        panic!("timed out");
    }
}

fn relay_events(relays: &[Mock]) -> usize {
    relays.iter().map(|m| m.events.lock().unwrap().len()).sum()
}

fn counter(peer: &Peer, name: &str) -> u64 {
    peer.node().state.group_network.status()[name]
        .as_u64()
        .unwrap()
}

async fn add(owner: &Peer, group: NodeId, member: &Peer) {
    gm::request(
        owner,
        Request::GroupAdd {
            group,
            contact: member.id,
            label: String::new(),
        },
    )
    .await;
}

async fn summary(from: &Peer, to: &Peer, group: NodeId) -> Payload {
    let value = from
        .node()
        .state
        .group_operation_raw(Some(group), Operation::Summary { peer: to.id })
        .await
        .unwrap();
    serde_json::from_value(value["have"].clone()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_added_while_far_away_is_verified_and_the_batch_is_receipted() {
    let (a, b, c) = three().await;
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await, Mock::new().await, Mock::new().await];
    // 5B-2 summary starts are held: this test counts batches only.
    a.node().hold_internet_starts(true);
    let (mut sa, mut sb) = services(&a, &b, &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert!(a.node().state.internet_membership(b.id));
    assert!(!a.node().state.internet_membership(c.id));
    add(&a, group, &c).await;
    // B, reachable only over the internet, verifies the add.
    wait_for(|| members(&b, group).contains(&c.id)).await;
    // The batch to B is receipted over the internet and its row confirmed.
    wait_for(|| live_log_rows(&a, &b) == 0).await;
    assert!(counter(&b, "internet_receipts_sent") >= 1);
    // C has no binding: its row never qualifies for the internet.
    let now_ms = outbox::now_ms().unwrap();
    for row in log_rows(&a, &c) {
        assert!(!a.node().state.internet_log_due(row.packet.id, now_ms));
    }
    // Nothing went through the one-shot queue for a batch.
    assert_eq!(counter(&a, "internet_summaries_sent"), 0);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_summary_goes_through_the_queue_and_its_answer_comes_back_as_rows() {
    let (a, b, c) = three().await;
    let group = offline_group(&a, &[&b]).await;
    // An add written without being published: only a summary exchange can bring it to B.
    a.node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: c.key,
                replaces: None,
                label: String::new(),
            }),
        )
        .await
        .unwrap();
    let relays = [Mock::new().await, Mock::new().await];
    let (mut sa, mut sb) = services(&a, &b, &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert!(!members(&b, group).contains(&c.id));
    b.node().state.group_network.announce(a.id, group);
    wait_for(|| members(&b, group).contains(&c.id)).await;
    assert!(counter(&b, "internet_summaries_sent") >= 1);
    assert!(counter(&a, "summaries_received") >= 1);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn the_queue_is_bounded_and_a_full_queue_refuses_before_sealing() {
    let (a, b, c) = three().await;
    let group = offline_group(&a, &[&b]).await;
    // No relays: queued items stay, so the bounds can be read.
    let (mut sa, _) = services(&a, &b, &[], now);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    let state = &a.node().state;
    let dummy = |to: &Peer| {
        state
            .identity
            .seal(
                to.key,
                Payload::Text {
                    sent_at_ms: 0,
                    reply: None,
                    text: "x".into(),
                },
            )
            .unwrap()
    };
    for _ in 0..internet::SENDS_PER_PEER {
        assert!(state.queue_internet_send(dummy(&b), group));
    }
    assert!(!state.internet_send_room(b.id));
    assert!(!state.queue_internet_send(dummy(&b), group));
    // Another peer still has room.
    assert!(state.internet_send_room(c.id));
    // A summary to B is refused before anything is sealed or counted.
    let have = summary(&a, &b, group).await;
    let sent = counter(&a, "summaries_sent");
    assert!(state.send_group_control(b.id, have).await.is_err());
    assert_eq!(counter(&a, "summaries_sent"), sent);
    assert_eq!(state.internet_sends(now()).len(), internet::SENDS_PER_PEER);
    sa.stop().await;
}

#[tokio::test]
async fn readiness_cursors_never_go_over_the_internet() {
    let (a, b, _c) = three().await;
    let group = offline_group(&a, &[&b]).await;
    let (mut sa, _) = services(&a, &b, &[], now);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    let state = &a.node().state;
    for cursor in [[0x52; 32], [0x41; 32]] {
        let Payload::GroupHave {
            group_id,
            tips,
            count,
            digest,
            version_hint,
            ..
        } = summary(&a, &b, group).await
        else {
            panic!("summary expected");
        };
        let have = Payload::GroupHave {
            group_id,
            tips,
            count,
            digest,
            version_hint,
            after: cursor,
        };
        assert!(state.send_group_control(b.id, have).await.is_err());
    }
    assert!(state.internet_sends(now()).is_empty());
    // An ordinary summary is queued.
    let have = summary(&a, &b, group).await;
    state.send_group_control(b.id, have).await.unwrap();
    assert_eq!(state.internet_sends(now()).len(), 1);
    sa.stop().await;
}

#[tokio::test]
async fn a_group_of_nine_sends_no_membership_over_the_internet() {
    let mut a = Peer::new("owner");
    let mut others: Vec<_> = (0..9).map(|i| Peer::new(&format!("m{i}"))).collect();
    for m in &mut others {
        m.start(&[&a], &[]).await;
    }
    let refs: Vec<_> = others.iter().collect();
    a.start(&refs, &[]).await;
    let group = offline_group(&a, &refs[..8]).await;
    assert_eq!(members(&a, group).len(), 9);
    let relays = [Mock::new().await];
    let (mut sa, _) = services(&a, refs[0], &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert!(a.node().state.internet_membership(refs[0].id));
    let have = summary(&a, refs[0], group).await;
    assert!(
        a.node()
            .state
            .send_group_control(refs[0].id, have)
            .await
            .is_err()
    );
    add(&a, group, refs[8]).await;
    sleep(Duration::from_millis(500)).await;
    sa.sync().await.unwrap();
    let now_ms = outbox::now_ms().unwrap();
    for row in log_rows(&a, refs[0]) {
        assert!(!a.node().state.internet_log_due(row.packet.id, now_ms));
    }
    assert_eq!(relay_events(&relays), 0);
    sa.stop().await;
}

#[tokio::test]
async fn a_peer_without_bit_one_gets_no_membership() {
    let (a, b, c) = three().await;
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    // Version 2 routes advertise no group support (bit 1 off).
    let (mut sa, mut sb) = services_at(&a, &b, &relays, now, 2);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert!(!a.node().state.internet_membership(b.id));
    add(&a, group, &c).await;
    sleep(Duration::from_millis(500)).await;
    sa.sync().await.unwrap();
    assert_eq!(relay_events(&relays), 0);
    // An injected batch from A is not taken by B either.
    let batch = latest_batch(&a, group).await;
    let packet = a.node().state.identity.seal(b.key, batch.clone()).unwrap();
    assert!(
        b.node()
            .state
            .receive_internet(packet)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!members(&b, group).contains(&c.id));
    // Control: the very same batch is valid, as a direct local copy shows.
    let mut local = a.node().state.identity.seal(b.key, batch).unwrap();
    local.remaining_hops = 0;
    b.node().state.received(local).await.unwrap();
    wait_for(|| members(&b, group).contains(&c.id)).await;
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_member_learns_its_removal_and_its_return_over_the_internet() {
    let (a, b, _c) = three().await;
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await, Mock::new().await];
    let (mut sa, mut sb) = services(&a, &b, &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    // The add of B, still waiting for a local route, is delivered first.
    wait_for(|| live_log_rows(&a, &b) == 0).await;
    gm::request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    // The admin's own batch carrying B's removal reaches B over the internet.
    wait_or_dump(&a, &b, || !members(&b, group).contains(&b.id)).await;
    wait_or_dump(&a, &b, || live_log_rows(&a, &b) == 0).await;
    // A network batch that puts B back reaches B over the internet (D-81).
    add(&a, group, &b).await;
    wait_or_dump(&a, &b, || members(&b, group).contains(&b.id)).await;
    wait_or_dump(&a, &b, || live_log_rows(&a, &b) == 0).await;
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_removed_member_gets_only_its_removal_over_the_internet() {
    let (a, b, _c) = three().await;
    let group = offline_group_with_rows(&a, &[&b]).await;
    // The add of B still waits for a local route when B is removed.
    let earlier: Vec<Uuid> = log_rows(&a, &b).iter().map(|r| r.packet.id).collect();
    assert!(!earlier.is_empty());
    gm::request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    let relays = [Mock::new().await];
    let (mut sa, _) = services(&a, &b, &relays, now);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    let removal = log_rows(&a, &b)
        .into_iter()
        .find(|r| !earlier.contains(&r.packet.id))
        .expect("removal batch queued");
    wait_for(|| {
        a.node()
            .state
            .internet_log_due(removal.packet.id, outbox::now_ms().unwrap())
            || relay_events(&relays) > 0
    })
    .await;
    // The earlier rows carry more than B's removal: they never go to the removed B.
    let now_ms = outbox::now_ms().unwrap();
    for id in &earlier {
        assert!(!a.node().state.internet_log_due(*id, now_ms));
    }
    sa.sync().await.unwrap();
    assert_eq!(relay_events(&relays), 1);
    sa.stop().await;
}

/// `from`'s latest event in `group` as a wire batch.
async fn latest_batch(from: &Peer, group: NodeId) -> Payload {
    let log = gm::request(from, Request::GroupExport { group, start: 0 }).await;
    let events: Vec<String> = serde_json::from_value(log["events"].clone()).unwrap();
    Payload::GroupEvents {
        group_id: group,
        events: vec![URL_SAFE_NO_PAD.encode(hex::decode(events.last().unwrap()).unwrap())],
    }
}

/// A's latest event reaches B as a direct network batch (as on a local link), so B's intake
/// passes a removal on (E-70), which a manual ingest does not.
async fn latest_to(from: &Peer, to: &Peer, group: NodeId) {
    let batch = latest_batch(from, group).await;
    let mut packet = from.node().state.identity.seal(to.key, batch).unwrap();
    packet.remaining_hops = 0;
    to.node().state.received(packet).await.unwrap();
}

/// A removes C. B, a member and C's contact, takes the removal in and owes it to C (E-70). B and
/// C are connected only over the internet.
async fn owed_removal() -> (Peer, Peer, Peer, NodeId, outbox::Entry) {
    let (a, b, c) = three().await;
    let group = offline_group(&a, &[&b, &c]).await;
    gm::request(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    latest_to(&a, &b, group).await;
    assert!(!members(&b, group).contains(&c.id));
    let mut notice = None;
    timeout(Duration::from_secs(12), async {
        loop {
            notice = log_rows(&b, &c).into_iter().find(|r| r.removal_notice);
            if notice.is_some() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("B never queued the removal notice");
    (a, b, c, group, notice.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owed_removal_notice_goes_over_the_internet() {
    let (_a, b, c, group, notice) = owed_removal().await;
    let relays = [Mock::new().await, Mock::new().await];
    let (mut sb, mut sc) = services(&b, &c, &relays, now);
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sc.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    // C is no member in B's log: only `removal_holds` lets the notice out.
    assert!(!members(&b, group).contains(&c.id));
    wait_or_dump(&b, &c, || !members(&c, group).contains(&c.id)).await;
    wait_or_dump(&b, &c, || {
        !log_rows(&b, &c).iter().any(|r| {
            r.packet.id == notice.packet.id && r.internet_log_live(outbox::now_ms().unwrap())
        })
    })
    .await;
    sb.stop().await;
    sc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owed_removal_notice_that_no_longer_holds_never_goes_out() {
    let (a, b, c, group, notice) = owed_removal().await;
    // C is added again and B takes the re-add in before the internet is on.
    add(&a, group, &c).await;
    latest_to(&a, &b, group).await;
    assert!(members(&b, group).contains(&c.id));
    let relays = [Mock::new().await];
    let (mut sb, _) = services(&b, &c, &relays, now);
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert!(
        !b.node()
            .state
            .internet_log_due(notice.packet.id, outbox::now_ms().unwrap())
    );
    sb.sync().await.unwrap();
    // The cancelled notice is no internet row any more, and C still counts itself a member.
    assert!(
        !log_rows(&b, &c)
            .iter()
            .any(|r| r.packet.id == notice.packet.id
                && r.internet_log_live(outbox::now_ms().unwrap()))
    );
    assert!(members(&c, group).contains(&c.id));
    sb.stop().await;
}

#[tokio::test]
async fn a_lost_batch_receipt_is_recovered_by_the_thirty_minute_query() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let (a, b, c) = three().await;
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let (mut sa, mut sb) = services(&a, &b, &relays, || CLOCK.load(Ordering::Relaxed));
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    add(&a, group, &c).await;
    // Every batch to B is written before B's receipts are refused.
    let rows = log_rows(&a, &b).len();
    wait_for(|| relay_events(&relays) >= rows).await;
    // B's receipt writes are refused: the batches are taken but A never hears.
    relays[0].refusals.store(3, Ordering::Relaxed);
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_or_dump(&a, &b, || members(&b, group).contains(&c.id)).await;
    wait_for(|| relays[0].attempts.load(Ordering::Relaxed) >= 2).await;
    sb.sync().await.unwrap();
    assert!(live_log_rows(&a, &b) > 0);
    relays[0].refusals.store(0, Ordering::Relaxed);
    CLOCK.fetch_add(1801, Ordering::Relaxed);
    sa.sync().await.unwrap();
    wait_for(|| live_log_rows(&a, &b) == 0).await;
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn ratcheted_batches_and_summaries_work_over_the_internet() {
    let (mut a, mut b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    a.start_custom(vec![b.key, c.key], vec![], true).await;
    b.start_custom(vec![a.key, c.key], vec![], true).await;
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
    add(&a, group, &c).await;
    wait_or_dump(&a, &b, || members(&b, group).contains(&c.id)).await;
    wait_or_dump(&a, &b, || live_log_rows(&a, &b) == 0).await;
    assert!(counter(&b, "internet_receipts_sent") >= 1);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn a_queued_summary_is_dropped_when_its_member_is_removed_before_the_write() {
    let (a, b, _c) = three().await;
    let group = offline_group(&a, &[&b]).await;
    // No relays: the summary stays queued, so its guard can be read before any write.
    let (mut sa, _) = services(&a, &b, &[], now);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    let state = &a.node().state;
    let have = summary(&a, &b, group).await;
    state.send_group_control(b.id, have).await.unwrap();
    let queued = state.internet_sends(now());
    assert_eq!(queued.len(), 1);
    assert!(state.internet_send_due(&queued[0]));
    gm::request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    // B is still a pinned internet contact, but no longer a member: the summary must not go.
    assert!(state.internet_membership(b.id));
    assert!(!state.internet_send_due(&queued[0]));
    sa.stop().await;
}

#[tokio::test]
async fn a_blocked_contact_gets_no_group_log_taken_over_the_internet() {
    let (a, b, c) = three().await;
    let group = offline_group(&a, &[&b]).await;
    let (mut sa, mut sb) = services(&a, &b, &[], now);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    sb.enable(settings(&[], Default::default())).await.unwrap();
    assert!(b.node().state.internet_membership(a.id));
    add(&a, group, &c).await;
    let batch = latest_batch(&a, group).await;
    let have = summary(&a, &b, group).await;
    b.node().state.contact_block(a.id).await.unwrap();
    for body in [batch.clone(), have] {
        let packet = a.node().state.identity.seal(b.key, body).unwrap();
        assert!(
            b.node()
                .state
                .receive_internet(packet)
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert!(!members(&b, group).contains(&c.id));
    // Control: once unblocked, the same batch is taken and receipted over the internet.
    b.node().state.contact_unblock(a.id).unwrap();
    let packet = a.node().state.identity.seal(b.key, batch).unwrap();
    let replies = b.node().state.receive_internet(packet).await.unwrap();
    assert!(members(&b, group).contains(&c.id));
    assert_eq!(replies.len(), 1);
    sa.stop().await;
    sb.stop().await;
}
