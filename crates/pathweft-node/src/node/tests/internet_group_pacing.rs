//! Phase 5B-2 (A5, A7): when internet group summaries start, their saved pacing and the
//! per-pair cap (lab relays, no local route, a simulated internet clock).
use super::group_messages as gm;
use super::internet_chat::{
    now, offline_group, services, services_at, services_with_groups, wait_for,
};
use super::*;
use crate::groups::Operation;
use crate::internet::service::chat_relay::{Mock, settings};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use pathweft_core::group::EventBody;

fn counter(peer: &Peer, name: &str) -> u64 {
    peer.node().state.group_network.status()[name]
        .as_u64()
        .unwrap()
}

fn relay_events(relays: &[Mock]) -> usize {
    relays.iter().map(|m| m.events.lock().unwrap().len()).sum()
}

async fn pair() -> (Peer, Peer, Peer) {
    let (mut a, mut b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    a.start(&[&b, &c], &[]).await;
    b.start(&[&a, &c], &[]).await;
    (a, b, c)
}

/// An add of `member` written without being published: the log changes, nothing is sent.
async fn quiet_add(owner: &Peer, group: NodeId, member: &Peer) {
    owner
        .node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: member.key,
                replaces: None,
                label: String::new(),
            }),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn start_one_fires_once_for_a_newly_reachable_peer() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);
    let (a, b, _c) = pair().await;
    let _group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    // The first worker start of the process only records who is reachable (here nobody: no bit 1).
    let (mut old, _) = services_at(&a, &b, &relays, clock, 2);
    old.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    old.stop().await;
    assert_eq!(counter(&a, "internet_starts"), 0);
    // A descriptor change makes B reachable: one start per shared group.
    let (mut sa, _) = services(&a, &b, &relays, clock);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert_eq!(counter(&a, "internet_starts"), 1);
    wait_for(|| counter(&a, "internet_summaries_sent") == 1).await;
    // Another worker start with the same reachable set starts nothing.
    sa.stop().await;
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sa.sync().await.unwrap();
    assert_eq!(counter(&a, "internet_starts"), 1);
    assert_eq!(counter(&a, "internet_summaries_sent"), 1);
    sa.stop().await;
}

#[tokio::test]
async fn a_restart_within_the_hour_sends_no_summary_but_a_changed_log_does() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);
    let (mut a, b, c) = pair().await;
    let group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    {
        let (mut sa, _) = services(&a, &b, &relays, clock);
        sa.enable(settings(&relays, Default::default()))
            .await
            .unwrap();
        // Start 2: the first history scan of the process (none for over an hour before it).
        wait_for(|| counter(&a, "internet_summaries_sent") == 1).await;
        sa.sync().await.unwrap();
        sa.stop().await;
    }
    // Restart within the hour: the saved pacing holds.
    CLOCK.fetch_add(600, Ordering::Relaxed);
    a.stop().await;
    a.start(&[&b, &c], &[]).await;
    let (mut sa, _) = services(&a, &b, &relays, clock);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sa.sync().await.unwrap();
    a.node().state.internet_session_started(b.id);
    sleep(Duration::from_millis(300)).await;
    assert_eq!(counter(&a, "internet_summaries_sent"), 0);
    assert!(counter(&a, "internet_starts_paced") >= 1);
    // A changed log is not paced.
    quiet_add(&a, group, &c).await;
    a.node().state.internet_session_started(b.id);
    wait_for(|| counter(&a, "internet_summaries_sent") == 1).await;
    sa.stop().await;
}

#[tokio::test]
async fn the_history_scan_start_needs_more_than_an_hour_without_a_scan() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);
    let (a, b, _c) = pair().await;
    let _group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let (mut sa, _) = services(&a, &b, &relays, clock);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| counter(&a, "internet_starts") == 1).await;
    let state = &a.node().state;
    // Scans every half hour (a phone that stays online): no further start, ever.
    for _ in 0..4 {
        CLOCK.fetch_add(1800, Ordering::Relaxed);
        state.internet_history_scanned();
    }
    assert_eq!(counter(&a, "internet_starts"), 1);
    // Over an hour without a scan (the phone was offline): one start.
    CLOCK.fetch_add(3601, Ordering::Relaxed);
    state.internet_history_scanned();
    assert_eq!(counter(&a, "internet_starts"), 2);
    state.internet_history_scanned();
    assert_eq!(counter(&a, "internet_starts"), 2);
    sa.stop().await;
}

#[tokio::test]
async fn frequent_scans_save_the_scan_time_only_every_ten_minutes() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);
    let (a, b, _c) = pair().await;
    let _group = offline_group(&a, &[&b]).await;
    a.node().hold_internet_starts(true);
    let (mut sa, _) = services(&a, &b, &[], clock);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    let state = &a.node().state;
    // A start-2 scan saves its time at once (here: the first scan ever).
    CLOCK.fetch_add(1, Ordering::Relaxed);
    state.internet_history_scanned();
    assert!(
        state
            .take_dirty_pacing()
            .is_some_and(|p| p.last_scan == clock())
    );
    // Scans every five minutes: only every second one changes what is saved.
    let mut saved = 0;
    for _ in 0..6 {
        CLOCK.fetch_add(300, Ordering::Relaxed);
        state.internet_history_scanned();
        if state.take_dirty_pacing().is_some() {
            saved += 1;
        }
    }
    assert_eq!(saved, 3);
    sa.stop().await;
}

#[tokio::test]
async fn the_cap_defers_rows_and_drops_a_summary_until_the_hour_allows() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);
    let (a, b, c) = pair().await;
    let group = offline_group(&a, &[&b]).await;
    a.node().hold_internet_starts(true);
    b.node().hold_internet_starts(true);
    let relays = [Mock::new().await];
    let (mut sa, mut sb) = services(&a, &b, &relays, clock);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    a.node().state.fill_internet_cap_for_test(b.id, group);
    // A summary over the cap is not queued (and not retried).
    let have = {
        let value = a
            .node()
            .state
            .group_operation_raw(Some(group), Operation::Summary { peer: b.id })
            .await
            .unwrap();
        serde_json::from_value::<Payload>(value["have"].clone()).unwrap()
    };
    a.node().state.send_group_control(b.id, have).await.unwrap();
    assert_eq!(counter(&a, "internet_capped"), 1);
    assert_eq!(counter(&a, "internet_summaries_sent"), 0);
    // A batch row waits: it is not cancelled.
    gm::request(
        &a,
        Request::GroupAdd {
            group,
            contact: c.id,
            label: String::new(),
        },
    )
    .await;
    sleep(Duration::from_millis(500)).await;
    sa.sync().await.unwrap();
    assert_eq!(relay_events(&relays), 0);
    let now_ms = outbox::now_ms().unwrap();
    let rows: Vec<_> = a
        .node()
        .state
        .internet_log_rows()
        .into_iter()
        .filter(|r| r.packet.destination == b.id && r.internet_log_live(now_ms))
        .collect();
    assert_eq!(rows.len(), 1);
    // Once the hour allows, the row goes and B learns the add.
    CLOCK.fetch_add(3601, Ordering::Relaxed);
    sa.sync().await.unwrap();
    wait_for(|| {
        b.node()
            .state
            .groups
            .group_members(group)
            .is_some_and(|m| m.contains(&c.id))
    })
    .await;
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn no_membership_traffic_over_an_idle_simulated_day() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);
    let (a, b, _c) = pair().await;
    let _group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let (mut sa, mut sb) = services(&a, &b, &relays, clock);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    // The first scans start each side once; let that settle.
    wait_for(|| {
        counter(&a, "internet_summaries_sent") >= 1 && counter(&b, "internet_summaries_sent") >= 1
    })
    .await;
    sleep(Duration::from_millis(500)).await;
    sa.sync().await.unwrap();
    sb.sync().await.unwrap();
    let settled = relay_events(&relays);
    let starts = counter(&a, "internet_starts") + counter(&b, "internet_starts");
    // A day of half-hourly scans on two phones that stay online.
    for _ in 0..48 {
        CLOCK.fetch_add(1800, Ordering::Relaxed);
        a.node().state.internet_history_scanned();
        b.node().state.internet_history_scanned();
        sa.sync().await.unwrap();
        sb.sync().await.unwrap();
    }
    assert_eq!(
        counter(&a, "internet_starts") + counter(&b, "internet_starts"),
        starts
    );
    assert_eq!(relay_events(&relays), settled);
    sa.stop().await;
    sb.stop().await;
}

#[tokio::test]
async fn the_live_check_hold_suppresses_every_start() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);
    let (a, b, _c) = pair().await;
    let _group = offline_group(&a, &[&b]).await;
    a.node().hold_internet_starts(true);
    let relays = [Mock::new().await];
    let (mut old, _) = services_at(&a, &b, &relays, clock, 2);
    old.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    old.stop().await;
    let (mut sa, _) = services(&a, &b, &relays, clock);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    CLOCK.fetch_add(7200, Ordering::Relaxed);
    a.node().state.internet_history_scanned();
    a.node().state.internet_session_started(b.id);
    sleep(Duration::from_millis(300)).await;
    sa.sync().await.unwrap();
    assert_eq!(counter(&a, "internet_starts"), 0);
    assert_eq!(counter(&a, "internet_summaries_sent"), 0);
    assert_eq!(relay_events(&relays), 0);
    sa.stop().await;
}

/// A summary from `from` to `to` carrying `cursor` as its page cursor.
async fn summary_with(from: &Peer, to: &Peer, group: NodeId, cursor: [u8; 32]) -> Payload {
    let value = from
        .node()
        .state
        .group_operation_raw(Some(group), Operation::Summary { peer: to.id })
        .await
        .unwrap();
    match serde_json::from_value(value["have"].clone()).unwrap() {
        Payload::GroupHave {
            group_id,
            tips,
            count,
            digest,
            version_hint,
            ..
        } => Payload::GroupHave {
            group_id,
            tips,
            count,
            digest,
            version_hint,
            after: cursor,
        },
        _ => panic!("summary expected"),
    }
}

#[tokio::test]
async fn a_peer_already_reachable_at_the_first_worker_start_starts_once() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);
    let (a, b, _c) = pair().await;
    let _group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    // B is already reachable at the first worker start. A5: the set starts empty, so the first
    // pass only records it, and start 2 (the first scan) is the one that sends.
    let (mut sa, _) = services(&a, &b, &relays, clock);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    assert!(a.node().state.internet_membership(b.id));
    wait_for(|| counter(&a, "internet_summaries_sent") == 1).await;
    sa.sync().await.unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(counter(&a, "internet_starts"), 1);
    // The first pass did not start at all: the scan's start was not a paced duplicate of one.
    assert_eq!(counter(&a, "internet_starts_paced"), 0);
    // Another worker start with the same reachable set: the pair gets no second summary start.
    sa.stop().await;
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sa.sync().await.unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(counter(&a, "internet_starts"), 1);
    assert_eq!(counter(&a, "internet_summaries_sent"), 1);
    sa.stop().await;
}

#[tokio::test]
async fn internet_groups_off_writes_no_membership_pacing() {
    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);
    let (a, b, _c) = pair().await;
    let _group = offline_group(&a, &[&b]).await;
    let relays = [Mock::new().await];
    let journal = a.dir.0.join(hex::encode(a.id.as_bytes()));
    let membership = journal.join("membership");
    // A scan writes its partition file on begin and again on commit, when its checkpoint is
    // recorded and no page is pending. Wait for the commit so the save after it has run.
    let scan_committed = || {
        std::fs::read_dir(&journal)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy() != "membership")
            .filter_map(|e| std::fs::read(e.path()).ok())
            .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .any(|v| v["checkpoint"].is_number() && v["pending"] == serde_json::json!([]))
    };
    let (mut sa, _) = services_with_groups(&a, &b, &relays, clock, false);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(scan_committed).await;
    sleep(Duration::from_millis(300)).await;
    assert!(!membership.exists());
    sa.stop().await;
    // Control: the same steps with the setting on do write it.
    let (mut sa, _) = services_with_groups(&a, &b, &relays, clock, true);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| membership.exists()).await;
    sa.stop().await;
}

/// A's latest event in `group` as a wire batch.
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

#[tokio::test]
async fn the_cap_does_not_count_a_retry_or_a_removal_notice_but_counts_a_new_item() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    a.start(&[&b, &c], &[]).await;
    b.start(&[&a, &c], &[]).await;
    c.start(&[&a, &b], &[]).await;
    let group = offline_group(&a, &[&b, &c]).await;
    // A removes C. B is C's contact, takes the removal in and owes C a notice (E-70).
    gm::request(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    latest_to(&a, &b, group).await;
    let notice = timeout(Duration::from_secs(12), async {
        loop {
            if let Some(row) = b
                .node()
                .state
                .internet_log_rows()
                .into_iter()
                .find(|r| r.packet.destination == c.id && r.removal_notice)
            {
                break row;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("B never queued the removal notice");
    let (mut sb, _sc) = services(&b, &c, &[], now);
    sb.enable(settings(&[], Default::default())).await.unwrap();
    let state = &b.node().state;
    let mut counted = Vec::new();
    for _ in 0..crate::node::internet_pacing::CAP - 1 {
        let id = Uuid::new_v4();
        state.count_internet_item(c.id, group, id);
        counted.push(id);
    }
    // An E-70 removal notice does not count: the last place is still free.
    state.count_internet_log(notice.packet.id);
    let fresh = Uuid::new_v4();
    assert!(state.internet_cap_room(c.id, group, fresh));
    // Control: a new, different membership item does count, filling the cap.
    state.count_internet_item(c.id, group, fresh);
    let another = Uuid::new_v4();
    assert!(!state.internet_cap_room(c.id, group, another));
    // A retry of an item already counted keeps its place and adds nothing.
    let retry = counted[0];
    assert!(state.internet_cap_room(c.id, group, retry));
    state.count_internet_item(c.id, group, retry);
    assert!(state.internet_cap_room(c.id, group, retry));
    assert!(!state.internet_cap_room(c.id, group, another));
    sb.stop().await;
}

#[tokio::test]
async fn the_cap_counts_a_summary_answer_notice_but_not_an_owed_one() {
    let (mut a, mut b, mut c) = pair().await;
    c.start(&[&a, &b], &[]).await;
    let group = offline_group(&a, &[&b, &c]).await;
    let (mut sb, _sc) = services(&b, &c, &[], now);
    sb.enable(settings(&[], Default::default())).await.unwrap();
    let state = &b.node().state;
    let payload = Payload::GroupEvents {
        group_id: group,
        events: vec![URL_SAFE_NO_PAD.encode([1, 2, 3])],
    };
    let queue = |answer: bool| -> Uuid {
        let packet = state.identity.seal(c.key, payload.clone()).unwrap();
        let id = packet.id;
        state
            .outbox
            .lock()
            .unwrap()
            .enqueue_group_copy(
                &state.identity,
                packet,
                Some(&payload),
                outbox::now_ms().unwrap(),
                crate::node::GROUP_RESERVE_SLOTS,
                true,
                answer,
            )
            .unwrap();
        id
    };
    for _ in 0..crate::node::internet_pacing::CAP - 1 {
        state.count_internet_item(c.id, group, Uuid::new_v4());
    }
    // An owed notice stays exempt.
    state.count_internet_log(queue(false));
    assert!(state.internet_cap_room(c.id, group, Uuid::new_v4()));
    // A notice made by answering the removed peer's summary counts: it can be made again.
    state.count_internet_log(queue(true));
    assert!(!state.internet_cap_room(c.id, group, Uuid::new_v4()));
    sb.stop().await;
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

#[tokio::test]
async fn a_readiness_cursor_from_the_internet_is_only_a_summary() {
    let (a, b, _c) = pair().await;
    let group = offline_group(&a, &[&b]).await;
    let (mut sa, mut sb) = services(&a, &b, &[], now);
    sa.enable(settings(&[], Default::default())).await.unwrap();
    sb.enable(settings(&[], Default::default())).await.unwrap();
    assert!(b.node().state.internet_membership(a.id));
    let acks = || {
        b.node()
            .state
            .group_network
            .acks_requested
            .load(Ordering::Relaxed)
    };
    // Equal logs: a readiness request over the internet asks for no ack (5B-1 review A L1).
    let request = summary_with(&a, &b, group, [0x52; 32]).await;
    let packet = a
        .node()
        .state
        .identity
        .seal(b.key, request.clone())
        .unwrap();
    b.node().state.receive_internet(packet).await.unwrap();
    assert_eq!(counter(&b, "summaries_received"), 1);
    assert_eq!(acks(), 0);
    // Every internet lane (plain, Secure, redelivered) reaches the group intake the same way:
    // there too, a fresh request is only a summary.
    let fresh = a
        .node()
        .state
        .identity
        .seal(b.key, request.clone())
        .unwrap();
    internet::as_internet(b.node().state.receive_group(
        a.id,
        &fresh,
        fresh.id,
        request.clone(),
        true,
    ))
    .await
    .unwrap();
    assert_eq!(acks(), 0);
    // Control: the same request on a direct local link does ask for one.
    let mut local = a.node().state.identity.seal(b.key, request).unwrap();
    local.remaining_hops = 0;
    b.node().state.received(local).await.unwrap();
    wait_for(|| acks() == 1).await;
    sa.stop().await;
    sb.stop().await;
}
