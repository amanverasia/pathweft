//! Step 4d: the message store, the durable delivery rows and real live writes.
use super::group_messages::{
    group_of, messages, request, send, start, wait_delivered, wait_message,
};
use super::scoped_group::{route, secured_trio, wait_for};
use super::*;
use crate::groups::message_outbox::{Delivery, GroupOutboxes, Reason, State as DeliveryState, Via};
use crate::groups::messages::{EntryKind, Sent};
use std::fs;

fn id(target: &str) -> [u8; 32] {
    hex::decode(target).unwrap().try_into().unwrap()
}

fn row(author: &Peer, group: NodeId, target: &str, recipient: &Peer) -> Delivery {
    author.node().state.with_boxes(|boxes| {
        boxes
            .get(group)
            .unwrap()
            .record(&id(target))
            .unwrap()
            .row(recipient.id)
            .unwrap()
            .clone()
    })
}

pub(super) fn assert_scrubbed(author: &Peer, group: NodeId, target: &str) {
    let state = &author.node().state;
    let path = state.with_boxes(|boxes| {
        let record = boxes.get(group).unwrap().record(&id(target)).unwrap();
        assert!(record.finished());
        assert!(record.deliveries.iter().all(|row| row.packet.is_none()));
        assert!(record.wire(&state.identity, group).is_err());
        boxes.path(group)
    });
    let disk: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(disk["version"], storage::version::GROUP_OUTBOX);
    let record = disk["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["message"] == target)
        .unwrap();
    assert_eq!(record["sealed"], "");
    assert!(
        record["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row.get("packet").is_none())
    );
}

async fn retract(peer: &Peer, group: NodeId, target: &str) -> String {
    let saved = request(
        peer,
        Request::GroupMessageRetract {
            group,
            target: target.to_owned(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    saved["message_id"].as_str().unwrap().to_owned()
}

/// The withdrawn text never arrived as a message: any copy at the peer is only the text-free
/// retracted stub (or absent altogether).
async fn assert_withdrawn_not_shown(peer: &Peer, group: NodeId, target: &str) {
    let id: [u8; 32] = id(target);
    let entries = peer
        .node()
        .state
        .groups
        .message_entries(Arc::clone(&peer.node().state.identity), group)
        .await
        .unwrap();
    assert!(
        entries
            .iter()
            .all(|entry| entry.id != id || entry.kind == EntryKind::RetractedStub),
        "a withdrawn message reached the peer as a message"
    );
    assert!(
        peer.events_named("group_message_received")
            .iter()
            .all(|event| event["details"]["message_id"] != json!(target)),
        "the peer was told the withdrawn message arrived"
    );
    for row in messages(peer, group).await {
        if row["message_id"] == target {
            assert_eq!(row["kind"], "retracted");
            assert!(row.get("text").is_none(), "withdrawn text is shown: {row}");
        }
    }
}

pub(super) fn pause_before_write(sender: &Peer, recipient: &Peer) -> (Arc<Notify>, Arc<Notify>) {
    let (ready, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *sender
        .node()
        .state
        .groupmsg
        .before_admission
        .lock()
        .unwrap() = Some((recipient.id, Arc::clone(&ready), Arc::clone(&release)));
    (ready, release)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_retract_beats_prepared_write_and_restart_repairs_old_v1_outbox() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let (ready, release) = pause_before_write(&a, &b);
    let target = send(&a, group, "withdrawn before write").await;
    timeout(Duration::from_secs(20), ready.notified())
        .await
        .unwrap();
    let path = a.node().state.with_boxes(|boxes| boxes.path(group));
    let before = fs::read(&path).unwrap();
    assert!(row(&a, group, &target, &b).holds_packet());
    let proof = retract(&a, group, &target).await;
    assert_scrubbed(&a, group, &target);
    let cancelled = row(&a, group, &target, &b);
    assert_eq!(cancelled.state, DeliveryState::Cancelled);
    assert!(!cancelled.written);
    assert_eq!(
        a.node().state.with_boxes(|boxes| boxes.window_used(group)),
        0
    );
    release.notify_one();
    wait_delivered(&a, group, &proof, 1).await;
    assert_withdrawn_not_shown(&b, group, &target).await;

    // Restore precisely the crash cut: the message-store rename succeeded,
    // neither the target scrub nor the new retract enqueue reached disk.
    a.stop().await;
    fs::write(&path, before).unwrap();
    start(&mut a, &[&b]).await;
    assert_scrubbed(&a, group, &target);
    // No volatile knowledge of the interrupted write survives a restart.
    assert!(row(&a, group, &target, &b).written);
    wait_delivered(&a, group, &proof, 1).await;
    assert_scrubbed(&a, group, &target);
    assert_eq!(row(&a, group, &target, &b).state, DeliveryState::Cancelled);
    assert_withdrawn_not_shown(&b, group, &target).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_forget_crash_cannot_revive_a_copy_on_reimport() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let log = request(&a, Request::GroupExport { group, start: 0 }).await;
    let (ready, release) = pause_before_write(&b, &a);
    let old = send(&b, group, "before forget").await;
    timeout(Duration::from_secs(20), ready.notified())
        .await
        .unwrap();
    let path = b.node().state.with_boxes(|boxes| boxes.path(group));
    let original = fs::read(&path).unwrap();
    assert!(row(&b, group, &old, &a).holds_packet());
    request(&b, Request::GroupForget { group }).await;
    assert!(!path.exists());
    release.notify_one();
    b.stop().await;

    // Old builds could crash with both history files gone but the packet still
    // present. Check the actual startup transaction before a worker can help.
    let control = b.dir.0.join("control.sock");
    storage::write_private_state(&path, b.id, &original, 1 << 20).unwrap();
    let groups = crate::groups::Groups::new(&control, b.id, false).unwrap();
    assert!(groups.message_outboxes.lock().unwrap().get(group).is_none());
    assert!(!groups.knows_group(group));
    assert_eq!(groups.admission.message_note(group), Some(1));
    drop(groups);
    assert!(!path.exists());

    start(&mut b, &[&a]).await;
    request(
        &b,
        Request::GroupIngest {
            group,
            contact: a.id,
            events: serde_json::from_value(log["events"].clone()).unwrap(),
        },
    )
    .await;
    let fresh = send(&b, group, "after import").await;
    wait_delivered(&b, group, &fresh, 1).await;
    assert!(
        b.node()
            .state
            .with_boxes(|boxes| boxes.get(group).unwrap().record(&id(&old)).is_none())
    );
    let received = messages(&a, group).await;
    assert_eq!(received.len(), 1);
    assert_eq!(received[0]["message_id"], fresh);
    assert_eq!(received[0]["seq"], 2);
    request(&b, Request::GroupForget { group }).await;
    assert!(!path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_history_retires_only_the_orphan_and_preserves_newer_records() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let kept = group_of(&a, &[&b]).await;
    b.stop().await;
    // The note is from a previous admission, not a forget of this new send.
    a.node()
        .state
        .groups
        .admission
        .note_message_number(group, 1)
        .unwrap();
    let newer = send(&a, group, "not covered by the note").await;
    let other = send(&a, kept, "keep delivering").await;
    let path = a.node().state.with_boxes(|boxes| boxes.path(group));
    a.stop().await;
    let control = a.dir.0.join("control.sock");
    for suffix in [".groups", ".group-messages"] {
        let dir = storage::state_path(&control, suffix).unwrap();
        fs::remove_file(dir.join(format!("{group}.json"))).unwrap();
    }
    // Inspect the persisted cleanup with no worker or in-flight file writes.
    let groups = crate::groups::Groups::new(&control, a.id, false).unwrap();
    assert!(groups.knows_group(group));
    drop(groups);
    let disk = GroupOutboxes::open(&control, a.id).unwrap();
    assert!(
        disk.get(group)
            .unwrap()
            .record(&id(&newer))
            .unwrap()
            .finished()
    );
    assert_eq!(disk.live_recipients(), vec![(kept, b.id)]);
    start(&mut b, &[&a]).await;
    start(&mut a, &[&b]).await;
    assert_eq!(
        row(&a, group, &newer, &b).state,
        DeliveryState::CancelledRemoved
    );
    request(&a, Request::GroupForget { group }).await;
    assert!(!path.exists());
    assert_eq!(a.node().state.groups.admission.message_note(group), Some(2));
    wait_delivered(&a, kept, &other, 1).await;
    assert!(messages(&b, group).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_forget_must_remove_the_outbox_before_erasing_history() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let (ready, release) = pause_before_write(&a, &b);
    let target = send(&a, group, "awaiting forget").await;
    timeout(Duration::from_secs(20), ready.notified())
        .await
        .unwrap();
    let path = a.node().state.with_boxes(|boxes| boxes.path(group));
    let backup = path.with_extension("backup");
    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(!a.node().request(Request::GroupForget { group }).await.ok);
    assert!(row(&a, group, &target, &b).holds_packet());
    assert_eq!(messages(&a, group).await[0]["message_id"], target);
    fs::remove_dir(&path).unwrap();
    fs::rename(backup, &path).unwrap();
    request(&a, Request::GroupForget { group }).await;
    assert!(!path.exists());
    assert!(
        a.node()
            .state
            .with_boxes(|boxes| boxes.get(group).is_none())
    );
    release.notify_one();
    a.stop().await;
    assert!(messages(&b, group).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_group_forget_leaves_the_group_extras_intact() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    // One delivered message, so the group outbox file the refusal below relies on exists.
    let sent = send(&a, group, "awaiting forget").await;
    wait_delivered(&a, group, &sent, 1).await;
    let state = &a.node().state;
    let chat = crate::chat_extras::ChatId::group(group);
    let target = crate::chat_extras::TargetId::group([9; 32]);
    state
        .chat_extras
        .apply_reaction(chat, target, b.id, 1, 1)
        .unwrap();
    state.chat_extras.save_blocking(chat).unwrap();
    let extras_path = crate::chat_extras::ChatExtras::directory_for(&state.control_socket)
        .unwrap()
        .join(format!("group-{group}.json"));
    assert!(extras_path.exists());
    // Refuse the forget the way the test above does: the group outbox cannot be removed.
    let path = a.node().state.with_boxes(|boxes| boxes.path(group));
    let backup = path.with_extension("backup");
    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(!a.node().request(Request::GroupForget { group }).await.ok);
    assert!(
        extras_path.exists(),
        "a refused forget must not delete the group's extras"
    );
    assert_eq!(state.chat_extras.reactions_for(chat, target).len(), 1);
    fs::remove_dir(&path).unwrap();
    fs::rename(backup, &path).unwrap();
    request(&a, Request::GroupForget { group }).await;
    assert!(!extras_path.exists());
    assert!(state.chat_extras.reactions_for(chat, target).is_empty());
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn received_admin_retract_cancels_a_written_unconfirmed_copy() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    a.node()
        .state
        .groupmsg
        .drop_receipts
        .store(10, Ordering::SeqCst);
    let target = send(&b, group, "receipt lost").await;
    wait_message(&a, group, "receipt lost").await;
    let before = row(&b, group, &target, &a);
    assert!(before.written && before.holds_packet());
    let (ready, release) = pause_before_write(&b, &a);
    b.node().state.with_boxes(|boxes| {
        boxes
            .tick(before.last_attempt_ms.unwrap() + 10_001)
            .unwrap();
        // The one query has already gone unanswered. Make the redelivery
        // due now and stop it after dialing with its own wrapped ciphertext.
        boxes.query_attempt(group, &id(&target), a.id, 0).unwrap();
    });
    b.node().state.groupmsg.wake.notify_one();
    timeout(Duration::from_secs(20), ready.notified())
        .await
        .unwrap();
    let proof = retract(&a, group, &target).await;
    wait_delivered(&a, group, &proof, 1).await;
    assert_scrubbed(&b, group, &target);
    let cancelled = row(&b, group, &target, &a);
    assert_eq!(cancelled.state, DeliveryState::Cancelled);
    assert!(cancelled.written);
    b.node().state.with_boxes(|boxes| {
        assert!(
            !boxes
                .confirm(group, a.id, before.delivery_id, Via::Contact)
                .unwrap()
        );
        assert!(!boxes.reseal_now(group, &id(&target), a.id).unwrap());
        assert!(!boxes.reserve_seal(group, &id(&target), a.id).unwrap());
        assert!(boxes.sealed_for(a.id).is_empty());
        assert!(boxes.next_work(u64::MAX).is_none());
    });
    release.notify_one();
    a.node()
        .state
        .groupmsg
        .drop_receipts
        .store(0, Ordering::SeqCst);
    let next = send(&b, group, "next live copy").await;
    wait_delivered(&b, group, &next, 1).await;
    assert!(
        b.events_named("redelivery_sent")
            .iter()
            .all(|event| { event["details"]["message_id"] != json!(before.delivery_id) })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoped_copy_cannot_acquire_a_write_after_retract() {
    let t = secured_trio().await;
    for peer in [&t.a, &t.b, &t.c] {
        peer.node().state.quiet_catchup_for_test();
    }
    let (ready, release) = pause_before_write(&t.b, &t.c);
    let target = send(&t.b, t.group, "held scoped packet").await;
    timeout(Duration::from_secs(25), ready.notified())
        .await
        .unwrap();
    assert_eq!(row(&t.b, t.group, &target, &t.c).path, Via::Scoped);
    let proof = retract(&t.b, t.group, &target).await;
    assert_scrubbed(&t.b, t.group, &target);
    release.notify_one();
    wait_for("scoped retract receipt", &t.b, || {
        row(&t.b, t.group, &proof, &t.c).state == DeliveryState::Delivered
    })
    .await;
    assert!(!row(&t.b, t.group, &target, &t.c).written);
    assert!(
        messages(&t.c, t.group)
            .await
            .iter()
            .all(|item| item["message_id"] != target)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restoring_a_scoped_route_only_delivers_the_retracts() {
    let t = secured_trio().await;
    for peer in [&t.a, &t.b, &t.c] {
        peer.node().state.quiet_catchup_for_test();
    }
    request(
        &t.b,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.c.id,
        },
    )
    .await;
    let expired = send(&t.b, t.group, "expired before retract").await;
    t.b.node()
        .state
        .with_boxes(|boxes| boxes.tick(u64::MAX).unwrap());
    let queued = send(&t.b, t.group, "withdrawn before route").await;
    wait_for("waiting for a scoped route", &t.b, || {
        row(&t.b, t.group, &queued, &t.c).reason == Some(Reason::NoRoute)
    })
    .await;
    let first = retract(&t.b, t.group, &expired).await;
    let second = retract(&t.b, t.group, &queued).await;
    assert_scrubbed(&t.b, t.group, &expired);
    assert_scrubbed(&t.b, t.group, &queued);
    // Startup catch-up may have used C's answer slot before we quieted it.
    // Require a real new capability exchange without waiting out that probe.
    assert!(!t.b.node().state.groupmsg.supports_scoped(t.group, t.c.id));
    t.c.node().state.groupmsg.free_answer_slot(t.b.id);
    assert!(route(&t.b, &t.c, t.group).await.ok);
    wait_for("both scoped retract receipts", &t.b, || {
        [&first, &second]
            .iter()
            .all(|proof| row(&t.b, t.group, proof, &t.c).state == DeliveryState::Delivered)
    })
    .await;
    assert!(t.b.node().state.groupmsg.supports_scoped(t.group, t.c.id));
    assert_eq!(
        row(&t.b, t.group, &expired, &t.c).state,
        DeliveryState::Expired
    );
    let cancelled = row(&t.b, t.group, &queued, &t.c);
    assert_eq!(cancelled.state, DeliveryState::Cancelled);
    assert!(!cancelled.written);
    assert!(
        messages(&t.c, t.group)
            .await
            .iter()
            .all(|item| { item["message_id"] != expired && item["message_id"] != queued })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_admin_retract_scrubs_the_authors_delivered_record() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start_direct(&[&b], false).await;
    b.start_direct(&[&a], false).await;
    let group = group_of(&a, &[&b]).await;
    a.node().state.speed_up_catchup();
    let target = send(&b, group, "admin withdraws during absence").await;
    wait_delivered(&b, group, &target, 1).await;
    b.stop().await;
    // Save a valid admin retract with no live delivery at all.
    let admin = &a.node().state;
    let sent = admin
        .groups
        .message_retract(Arc::clone(&admin.identity), group, id(&target))
        .await
        .unwrap();
    assert!(matches!(sent, Sent::Saved(_)));
    assert!(admin.with_boxes(|boxes| boxes.total_records() == 0));
    b.start_direct(&[&a], false).await;
    b.node().state.speed_up_catchup();
    wait_for("admin retract over Sync", &b, || {
        b.node().state.catchup_stats().items_stored > 0
    })
    .await;
    assert_scrubbed(&b, group, &target);
    assert_eq!(row(&b, group, &target, &a).state, DeliveryState::Delivered);
    assert!(
        messages(&b, group)
            .await
            .iter()
            .any(|item| { item["message_id"] == target && item["kind"] == "retracted" })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_scrub_blocks_pruning_and_final_admission_retries_it() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let (ready, release) = pause_before_write(&a, &b);
    let target = send(&a, group, "must stay local").await;
    timeout(Duration::from_secs(20), ready.notified())
        .await
        .unwrap();
    let state = &a.node().state;
    let path = state.with_boxes(|boxes| boxes.path(group));
    let backup = path.with_extension("backup");
    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();
    let saved = state
        .groups
        .message_retract(Arc::clone(&state.identity), group, id(&target))
        .await;
    assert!(saved.is_err());
    assert!(
        state
            .groups
            .message_expire(Arc::clone(&state.identity), group)
            .await
            .is_err()
    );
    assert!(!a.node().request(Request::GroupForget { group }).await.ok);
    fs::remove_dir(&path).unwrap();
    fs::rename(backup, &path).unwrap();
    release.notify_one();
    wait_for("durable retry of the scrub", &a, || {
        row(&a, group, &target, &b).state == DeliveryState::Cancelled
    })
    .await;
    assert_scrubbed(&a, group, &target);
    // The failed scrub left the retract saved for retry, so catch-up may already carry
    // the retract and its text-free stub to B; the withdrawn text itself must never
    // have arrived as a message.
    assert_withdrawn_not_shown(&b, group, &target).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreadable_store_defers_a_prepared_copy_without_spending_another_seal() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let (ready, release) = pause_before_write(&a, &b);
    let target = send(&a, group, "wait for the store").await;
    timeout(Duration::from_secs(20), ready.notified())
        .await
        .unwrap();
    let path = crate::groups::messages_api::directory(&a.dir.0.join("control.sock"))
        .unwrap()
        .join(format!("{group}.json"));
    let original = fs::read(&path).unwrap();
    fs::write(&path, b"broken").unwrap();
    release.notify_one();
    wait_for("failed closed", &a, || {
        let delivery = row(&a, group, &target, &b);
        !delivery.written && delivery.reseals == 1 && !delivery.holds_packet()
    })
    .await;
    assert!(messages(&b, group).await.is_empty());
    fs::write(&path, original).unwrap();
    let proof = retract(&a, group, &target).await;
    wait_delivered(&a, group, &proof, 1).await;
    assert_scrubbed(&a, group, &target);
    assert_eq!(row(&a, group, &target, &b).state, DeliveryState::Cancelled);
    assert_withdrawn_not_shown(&b, group, &target).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_v1_wire_rejected_for_live_messages_and_retracts() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let target = send(&a, group, "test validation").await;
    let proof = retract(&a, group, &target).await;
    wait_delivered(&a, group, &proof, 1).await;
    let path = a.node().state.with_boxes(|boxes| boxes.path(group));
    let control = a.dir.0.join("control.sock");
    a.stop().await;
    let mut disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    GroupOutboxes::open(&control, a.id).unwrap();
    disk["records"][0]["deliveries"][0]["state"] = json!("queued");
    fs::write(&path, serde_json::to_vec(&disk).unwrap()).unwrap();
    assert!(GroupOutboxes::open(&control, a.id).is_err());
    disk["records"][0]["deliveries"][0]["state"] = json!("cancelled");
    disk["records"][1]["sealed"] = json!("");
    fs::write(&path, serde_json::to_vec(&disk).unwrap()).unwrap();
    assert!(GroupOutboxes::open(&control, a.id).is_err());
}
