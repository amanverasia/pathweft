//! Desktop app writes must still be authorized once the group transaction can run.
use super::super::group_messages::{group_of, send, wait_delivered};
use super::reads::{deliveries, grant, message, read};
use super::*;

fn cancel(pass: &AppPass, group: NodeId, id: &str) -> AppRequest {
    AppRequest::GroupOutboxCancel {
        pass: copy_of(pass),
        group,
        message_id: id.into(),
    }
}

fn forget(pass: &AppPass, group: NodeId, id: &str) -> AppRequest {
    AppRequest::GroupOutboxForget {
        pass: copy_of(pass),
        group,
        message_id: id.into(),
    }
}

pub(super) async fn change_while_waiting(
    a: &Peer,
    group: NodeId,
    query: AppRequest,
    change: Request,
) {
    let state = &a.node().state;
    let hold = state.groups.hold_group_for_test(group).await;
    let mut pending = std::pin::pin!(state.app_request(query));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(pending.as_mut().poll(&mut cx).is_pending());
    request(a, change).await;
    drop(hold);
    let refused = pending.await;
    assert!(
        !refused.ok && refused.result.is_none(),
        "{:?}",
        refused.result
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_group_outbox_checks_grant_at_commit_and_forgetting_keeps_history() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let group = create(&a, "Chat", "org.example.chat").await;
    add(&a, group, &b).await;
    let id = send(&a, group, "keep the original").await;
    let (request_id, pass) = grant(&a, "org.example.chat", b.id).await;
    let (_, other) = grant(&a, "org.example.other", b.id).await;
    let second = create(&a, "Second", "org.example.chat").await;
    let other_id = send(&a, second, "another group").await;
    for edit in [cancel, forget] {
        let wrong = app_call(&a, &edit(&other, group, &id)).await;
        assert_eq!(
            wrong.error.as_deref(),
            Some("group unavailable to this app")
        );
        assert!(!app_call(&a, &edit(&pass, group, &other_id)).await.ok);
        assert!(!app_call(&a, &edit(&pass, group, "no")).await.ok);
    }
    assert!(!app_call(&a, &forget(&pass, group, &id)).await.ok);
    change_while_waiting(
        &a,
        group,
        cancel(&pass, group, &id),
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
    assert_eq!(read(&a, cancel(&pass, group, &id)).await["cancelled"], 1);
    assert_eq!(read(&a, cancel(&pass, group, &id)).await["cancelled"], 0);
    change_while_waiting(
        &a,
        group,
        forget(&pass, group, &id),
        Request::AppRevoke { request_id },
    )
    .await;
    let (_, pass) = grant(&a, "org.example.chat", b.id).await;
    let page = read(&a, deliveries(&pass, group, 0)).await;
    assert_eq!(page["records"][0]["deliveries"][0]["state"], "cancelled");
    assert_eq!(read(&a, forget(&pass, group, &id)).await["forgotten"], true);
    a.stop().await;
    start(&mut a, &[&b], false, true).await;
    assert_eq!(
        read(&a, deliveries(&pass, group, 0)).await["records"],
        json!([])
    );
    let original = read(&a, message(&pass, group, &id)).await;
    assert_eq!(original["text"], "keep the original");
    assert!(original.get("deliveries").is_none());
    assert_eq!(
        read(&a, deliveries(&pass, second, 0)).await["records"][0]["message_id"],
        other_id
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_group_outbox_cancel_leaves_delivered_copies_and_stops_after_leave() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true, true).await;
    start(&mut b, &[&a], true, false).await;
    let group = group_of(&a, &[&b]).await;
    let (_, pass) = grant(&a, "test.groups", b.id).await;
    let id = send(&a, group, "arrived").await;
    wait_delivered(&a, group, &id, 1).await;
    assert_eq!(read(&a, cancel(&pass, group, &id)).await["cancelled"], 0);
    let row = read(&a, message(&pass, group, &id)).await;
    assert_eq!(row["deliveries"][0]["state"], "delivered");
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    request(&a, Request::GroupLeave { group }).await;
    for edit in [cancel, forget] {
        let refused = app_call(&a, &edit(&pass, group, &id)).await;
        assert_eq!(
            refused.error.as_deref(),
            Some("group unavailable to this app")
        );
    }
}
