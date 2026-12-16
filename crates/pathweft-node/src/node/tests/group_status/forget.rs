//! Local deletion hides the signed header and stops serving or retrying its body.
use super::super::group_live_retract::{assert_scrubbed, pause_before_write};
use super::super::group_messages::{group_of, messages, send, wait_delivered};
use super::reads::{deliveries, grant, history, message, read};
use super::writes::change_while_waiting;
use super::*;
use crate::groups::messages::{Intake, Served, ServedCatchup};
use std::fs;

fn forget(pass: &AppPass, group: NodeId, id: &str) -> AppRequest {
    AppRequest::GroupMessageForget {
        pass: copy_of(pass),
        group,
        message_id: id.into(),
    }
}

fn records(peer: &Peer, group: NodeId) -> Vec<Value> {
    let path = peer
        .dir
        .0
        .join("control.sock.group-messages")
        .join(format!("{group}.json"));
    let file: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    file["records"].as_array().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_forget_text_stops_a_prepared_write_and_repairs_an_interrupted_scrub() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true, true).await;
    start(&mut b, &[&a], true, false).await;
    let group = group_of(&a, &[&b]).await;
    let (_, pass) = grant(&a, "test.groups", b.id).await;
    let (ready, release) = pause_before_write(&a, &b);
    let id = send(&a, group, "private draft").await;
    timeout(Duration::from_secs(20), ready.notified())
        .await
        .unwrap();
    let state = &a.node().state;
    let path = state.with_boxes(|boxes| boxes.path(group));
    let before = fs::read(&path).unwrap();
    let record = records(&a, group).remove(0);
    assert!(record.get("sealed").is_some());
    assert_eq!(
        read(&a, forget(&pass, group, &id)).await,
        json!({"forgotten":true})
    );
    let after = records(&a, group);
    assert_eq!(after.len(), 1, "no signed retraction was issued");
    assert_eq!(after[0]["signed"], record["signed"]);
    assert!(after[0].get("sealed").is_none());
    assert_scrubbed(&a, group, &id);
    release.notify_one();
    let next = send(&a, group, "still here").await;
    wait_delivered(&a, group, &next, 1).await;
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|row| row["message_id"] != id)
    );
    // Repair a mixed pair left by the earlier history-first save order.
    a.stop().await;
    fs::write(path, before).unwrap();
    start(&mut a, &[&b], true, true).await;
    assert_scrubbed(&a, group, &id);
    let rows = read(&a, deliveries(&pass, group, 0)).await;
    assert_eq!(rows["records"][0]["deliveries"][0]["state"], "cancelled");
    assert!(!app_call(&a, &message(&pass, group, &id)).await.ok);
    let state = &a.node().state;
    let repair = state
        .groups
        .message_own_items_after(Arc::clone(&state.identity), group, 0)
        .await
        .unwrap();
    assert_eq!(repair.len(), 1);
    assert_eq!(hex::encode(repair[0].id), next);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_forget_text_preserves_receipt_evidence_without_replaying_or_serving_text() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true, false).await;
    start(&mut b, &[&a], true, true).await;
    let group = group_of(&a, &[&b]).await;
    let (request_id, pass) = grant(&b, "test.groups", a.id).await;
    let (_, wrong) = grant(&b, "test.other", a.id).await;
    let target = send(&a, group, "from another member").await;
    wait_delivered(&a, group, &target, 1).await;
    let state = &b.node().state;
    let id = hex::decode(&target).unwrap().try_into().unwrap();
    let offered = state
        .groups
        .message_served(Arc::clone(&state.identity), group, id)
        .await
        .unwrap();
    let Some(Served::Message { wire }) = offered else {
        panic!("missing original")
    };
    let fingerprint = id[..16].try_into().unwrap();
    let offer = || vec![(fingerprint, ServedCatchup::Message { wire: wire.clone() })];
    assert!(
        state
            .groups
            .message_catchup_reply_valid(Arc::clone(&state.identity), group, offer())
            .await
            .unwrap()
    );
    let denied = app_call(&b, &forget(&wrong, group, &target)).await;
    assert_eq!(
        denied.error.as_deref(),
        Some("group unavailable to this app")
    );
    change_while_waiting(
        &b,
        group,
        forget(&pass, group, &target),
        Request::ContactBlock { contact: a.id },
    )
    .await;
    request(&b, Request::ContactUnblock { contact: a.id }).await;
    change_while_waiting(
        &b,
        group,
        forget(&pass, group, &target),
        Request::AppRevoke { request_id },
    )
    .await;
    let (_, pass) = grant(&b, "test.groups", a.id).await;
    assert_eq!(
        read(&b, message(&pass, group, &target)).await["text"],
        "from another member"
    );
    read(&b, forget(&pass, group, &target)).await;
    b.stop().await;
    start(&mut b, &[&a], true, true).await;
    let state = &b.node().state;
    assert!(
        !state
            .groups
            .message_catchup_reply_valid(Arc::clone(&state.identity), group, offer())
            .await
            .unwrap()
    );
    let replay = state
        .groups
        .message_intake(Arc::clone(&state.identity), group, wire, |_| false)
        .await
        .unwrap();
    assert_eq!(replay, Intake::Duplicate { id });
    assert!(replay.receipt_allowed());
    assert!(
        state
            .groups
            .message_served(Arc::clone(&state.identity), group, id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        read(&b, history(&pass, group, 0)).await["messages"],
        json!([])
    );
    assert_eq!(
        app_call(&b, &forget(&pass, group, &target))
            .await
            .error
            .as_deref(),
        Some("message unavailable")
    );
    assert_eq!(messages(&a, group).await[0]["text"], "from another member");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_forget_text_hides_a_retracted_row_but_keeps_its_signed_proof() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let group = create(&a, "Chat", "test.groups").await;
    let (_, pass) = grant(&a, "test.groups", b.id).await;
    let target = send(&a, group, "already withdrawn").await;
    let proof = request(
        &a,
        Request::GroupMessageRetract {
            group,
            target: target.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    let proof_id = proof["message_id"].as_str().unwrap();
    assert!(!app_call(&a, &forget(&pass, group, proof_id)).await.ok);
    assert_eq!(
        read(&a, message(&pass, group, &target)).await["kind"],
        "retracted"
    );
    read(&a, forget(&pass, group, &target)).await;
    assert!(
        records(&a, group)
            .iter()
            .all(|row| row.get("sealed").is_none())
    );
    assert_eq!(
        read(&a, history(&pass, group, 0)).await["messages"],
        json!([])
    );
    let state = &a.node().state;
    let id = hex::decode(&target).unwrap().try_into().unwrap();
    let served = state
        .groups
        .message_served(Arc::clone(&state.identity), group, id)
        .await
        .unwrap();
    assert!(matches!(served, Some(Served::RetractedStub { .. })));
}
