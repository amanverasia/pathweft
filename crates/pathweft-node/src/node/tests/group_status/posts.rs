//! Queued group posts from the desktop app socket, including a revoke at the group lock.
use super::super::group_messages::{group_of, messages, outbox, send, wait_delivered};
use super::reads::{deliveries, grant, message, read};
use super::writes::change_while_waiting;
use super::*;

pub(in crate::node::tests) fn post(pass: &AppPass, group: NodeId, text: &str) -> AppRequest {
    AppRequest::GroupSend {
        pass: copy_of(pass),
        group,
        text: text.into(),
        lifetime_ms: None,
        hops: None,
    }
}

pub(in crate::node::tests) fn retract(pass: &AppPass, group: NodeId, id: &str) -> AppRequest {
    AppRequest::GroupRetract {
        pass: copy_of(pass),
        group,
        target_msg_id: id.into(),
        lifetime_ms: None,
        hops: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_posts_recheck_grants_before_pruning_or_spending_a_number() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let group = create(&a, "Chat", "org.example.chat").await;
    let (request_id, pass) = grant(&a, "org.example.chat", b.id).await;
    let (_, other) = grant(&a, "org.example.other", b.id).await;
    // The next valid send will have to remove a delivery record. A refused
    // request cannot do so, even if it had permission when the call began.
    let first = send(&a, group, "first").await;
    for _ in 1..16 {
        send(&a, group, "fill").await;
    }
    let full = outbox(&a, group).await;
    assert_eq!(full["total"], 16);
    for query in [post(&other, group, "wrong"), retract(&other, group, &first)] {
        let failed = app_call(&a, &query).await;
        assert_eq!(
            failed.error.as_deref(),
            Some("group unavailable to this app")
        );
    }
    change_while_waiting(
        &a,
        group,
        post(&pass, group, "permission lost"),
        Request::AppGroups {
            request_id,
            enabled: false,
        },
    )
    .await;
    request(
        &a,
        Request::AppGroups {
            request_id,
            enabled: true,
        },
    )
    .await;
    change_while_waiting(
        &a,
        group,
        retract(&pass, group, &first),
        Request::AppRevoke { request_id },
    )
    .await;
    assert_eq!(outbox(&a, group).await, full);
    let (_, pass) = grant(&a, "org.example.chat", b.id).await;
    assert_eq!(
        read(&a, message(&pass, group, &first)).await["text"],
        "first"
    );
    let answer = read(&a, post(&pass, group, "authorized")).await;
    assert_eq!(answer["seq"], 17);
    assert_eq!(answer["queued"], true);
    assert_eq!(outbox(&a, group).await["total"], 16);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_posts_enforce_bounds_and_preserve_delivery_options_after_restart() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let group = create(&a, "Chat", "org.example.chat").await;
    add(&a, group, &b).await;
    let (_, pass) = grant(&a, "org.example.chat", b.id).await;
    let send_with = |ms, hops| AppRequest::GroupSend {
        pass: copy_of(&pass),
        group,
        text: "é".repeat(256),
        lifetime_ms: Some(ms),
        hops: Some(hops),
    };
    for invalid in [
        send_with(999, 8),
        send_with(604_800_001, 1),
        send_with(1000, 0),
        send_with(1000, 9),
        post(&pass, group, ""),
        post(&pass, group, "nul\0"),
        post(&pass, group, &"é".repeat(257)),
        retract(&pass, group, "not an id"),
        retract(&pass, group, &"ab".repeat(32)),
    ] {
        assert!(!app_call(&a, &invalid).await.ok);
    }
    assert!(messages(&a, group).await.is_empty());
    let result = read(&a, send_with(604_800_000, 1)).await;
    assert_eq!(result["queued"], true);
    assert_eq!(result["seq"], 1);
    assert_eq!(result["fanout_copies"], 1);
    assert_eq!(result["first_flight_members"], json!([]));
    assert_eq!(result["skipped_pending_keys"], json!([]));
    assert!(result.get("text").is_none() && result.get("skipped").is_none());
    let id = result["msg_id"].as_str().unwrap();
    a.stop().await;
    start(&mut a, &[&b], false, true).await;
    assert_eq!(
        read(&a, message(&pass, group, id)).await["text"],
        "é".repeat(256)
    );
    let page = read(&a, deliveries(&pass, group, 0)).await;
    assert_eq!(page["records"].as_array().unwrap().len(), 1);
    assert_eq!(page["records"][0]["message_id"], id);
    let boxes = a.node().state.groupmsg.outboxes.lock().unwrap();
    let record = &boxes.get(group).unwrap().records()[0];
    assert_eq!(record.hops, 1);
    assert_eq!(record.expires_at_ms - record.created_at_ms, 604_800_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_posts_retract_visible_messages_as_author_or_admin_only() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true, true).await;
    start(&mut b, &[&a], true, true).await;
    let group = group_of(&a, &[&b]).await;
    let (_, admin) = grant(&a, "test.groups", b.id).await;
    let (_, member) = grant(&b, "test.groups", a.id).await;
    let first = read(&a, post(&admin, group, "from admin")).await;
    let id = first["msg_id"].as_str().unwrap();
    wait_delivered(&a, group, id, 1).await;
    let denied = app_call(&b, &retract(&member, group, id)).await;
    assert!(!denied.ok);
    assert_eq!(
        read(&b, message(&member, group, id)).await["text"],
        "from admin"
    );
    assert_eq!(outbox(&b, group).await["total"], 0);
    for as_admin in [false, true] {
        let sent = read(&b, post(&member, group, "visible")).await;
        let target = sent["msg_id"].as_str().unwrap();
        wait_delivered(&b, group, target, 1).await;
        let (writer, pass, peer, reader) = if as_admin {
            request(&a, Request::ContactBlock { contact: b.id }).await;
            let hidden = app_call(&a, &retract(&admin, group, target)).await;
            assert_eq!(hidden.error.as_deref(), Some("message unavailable"));
            request(&a, Request::ContactUnblock { contact: b.id }).await;
            (&a, &admin, &b, &member)
        } else {
            (&b, &member, &a, &admin)
        };
        let result = read(writer, retract(pass, group, target)).await;
        assert_eq!(result["queued"], true);
        let proof = result["msg_id"].as_str().unwrap();
        wait_delivered(writer, group, proof, 1).await;
        let marker = read(peer, message(reader, group, target)).await;
        assert_eq!(marker["kind"], "retracted");
        assert!(marker.get("text").is_none());
        for rejected in [target, proof] {
            let error = app_call(writer, &retract(pass, group, rejected)).await;
            assert_eq!(error.error.as_deref(), Some("message unavailable"));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_posts_repair_a_failed_enqueue_with_the_original_limits() {
    use std::sync::atomic::Ordering;
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let group = create(&a, "Chat", "org.example.chat").await;
    add(&a, group, &b).await;
    let (_, pass) = grant(&a, "org.example.chat", b.id).await;
    // Stop after the item save and before the outbox save. Suppress the
    // background repair until the next start to require a real disk reload.
    let state = &a.node().state;
    state.groupmsg.no_store_repair.store(true, Ordering::SeqCst);
    state.groupmsg.fail_enqueue.store(1, Ordering::SeqCst);
    let response = app_call(
        &a,
        &AppRequest::GroupSend {
            pass: copy_of(&pass),
            group,
            text: "limit the retry".into(),
            lifetime_ms: Some(30_000),
            hops: Some(2),
        },
    )
    .await;
    assert!(
        !response.ok
            && response
                .error
                .unwrap()
                .contains("saved but could not be queued")
    );
    assert_eq!(outbox(&a, group).await["total"], 0);
    let original = messages(&a, group).await.remove(0);
    a.stop().await;
    start(&mut a, &[&b], false, true).await;
    // The next send must finish repair before advancing the outbox watermark.
    send(&a, group, "next").await;
    let records = outbox(&a, group).await;
    assert_eq!(records["total"], 2);
    let repaired = &records["records"][0];
    assert_eq!(repaired["message_id"], original["message_id"]);
    assert_eq!(repaired["hops"], 2);
    assert_eq!(repaired["created_at_ms"], original["received_at_ms"]);
    assert_eq!(
        repaired["expires_at_ms"],
        original["received_at_ms"].as_u64().unwrap() + 30_000
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_posts_count_a_skipped_key_without_disclosing_private_details() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let group = create(&a, "Chat", "org.example.chat").await;
    add(&a, group, &b).await;
    let (_, pass) = grant(&a, "org.example.chat", b.id).await;
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    let successor = Identity::generate().unwrap();
    a.node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: successor.public_key(),
                replaces: Some(b.id),
                label: "private_contact".into(),
            }),
        )
        .await
        .unwrap();
    let result = read(&a, post(&pass, group, "not for the pending key")).await;
    assert_eq!(result["queued"], true);
    assert_eq!(result["fanout_copies"], 0);
    assert_eq!(result["skipped_count"], 1);
    assert_eq!(result["skipped_pending_keys"], json!([successor.id()]));
    assert!(result.get("skipped").is_none());
    assert!(!result.to_string().contains("private_contact"));
    let page = read(&a, deliveries(&pass, group, 0)).await;
    assert_eq!(
        page["records"][0]["deliveries"],
        json!([{"member": successor.id(), "state":"skipped"}])
    );
}
