//! App history and delivery queries over the desktop app socket.
use super::super::group_messages::{group_of, send, wait_delivered};
use super::*;

pub(super) fn history(pass: &AppPass, group: NodeId, start: usize) -> AppRequest {
    AppRequest::GroupMessages {
        pass: copy_of(pass),
        group,
        start,
    }
}

pub(super) fn message(pass: &AppPass, group: NodeId, id: &str) -> AppRequest {
    AppRequest::GroupMessageRead {
        pass: copy_of(pass),
        group,
        message_id: id.into(),
    }
}

pub(super) fn deliveries(pass: &AppPass, group: NodeId, start: usize) -> AppRequest {
    AppRequest::GroupOutbox {
        pass: copy_of(pass),
        group,
        start,
    }
}

pub(in crate::node::tests) async fn grant(
    a: &Peer,
    channel: &str,
    contact: NodeId,
) -> (Uuid, AppPass) {
    let (id, pass) = approved_app(a, channel, contact).await;
    request(
        a,
        Request::AppGroups {
            request_id: id,
            enabled: true,
        },
    )
    .await;
    (id, pass)
}

pub(in crate::node::tests) async fn read(a: &Peer, query: AppRequest) -> Value {
    let response = app_call(a, &query).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_reads_need_current_membership_and_the_pass_own_signed_channel() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let group = create(&a, "Chat", "org.example.chat").await;
    add(&a, group, &b).await;
    let id = send(&a, group, "visible once").await;
    let (_, chat) = grant(&a, "org.example.chat", b.id).await;
    let (_, notes) = grant(&a, "org.example.notes", b.id).await;
    let other = create(&a, "Notes", "org.example.notes").await;
    let (_, off) = approved_app(&a, "org.example.off", b.id).await;
    let queries = |pass: &AppPass| {
        [
            history(pass, group, 0),
            message(pass, group, &id),
            deliveries(pass, group, 0),
        ]
    };
    for query in queries(&off) {
        let failed = app_call(&a, &query).await;
        assert_eq!(failed.error.as_deref(), Some(APP_NO_GROUPS_PERMISSION));
        assert!(failed.result.is_none());
    }
    for query in queries(&notes) {
        let failed = app_call(&a, &query).await;
        assert_eq!(
            failed.error.as_deref(),
            Some("group unavailable to this app")
        );
        assert!(failed.result.is_none());
    }
    // The app cannot supply another channel, contact list or owner-only controls.
    for query in queries(&chat) {
        let mut value = serde_json::to_value(query).unwrap();
        value["channel"] = json!("org.example.notes");
        assert!(serde_json::from_value::<AppRequest>(value).is_err());
    }
    let unknown = app_call(&a, &message(&notes, other, &id)).await;
    assert_eq!(unknown.error.as_deref(), Some("message unavailable"));
    assert!(!app_call(&a, &message(&chat, group, "bad")).await.ok);
    let row = read(&a, message(&chat, group, &id)).await;
    assert_eq!(row["text"], "visible once");
    assert_eq!(read(&a, history(&chat, group, 0)).await["messages"][0], row);
    let retract = request(
        &a,
        Request::GroupMessageRetract {
            group,
            target: id.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    let marker = read(&a, message(&chat, group, &id)).await;
    assert_eq!(marker["kind"], "retracted");
    assert!(marker.get("text").is_none());
    let control = message(&chat, group, retract["message_id"].as_str().unwrap());
    assert_eq!(app_call(&a, &control).await.error, unknown.error);
    let outbox = read(&a, deliveries(&chat, group, 0)).await;
    let control_row = outbox["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["message_id"] == retract["message_id"])
        .unwrap();
    assert_eq!(control_row["kind"], "retract");
    assert_eq!(control_row["fanout_copies"], 1);
    assert!(!outbox.to_string().contains("visible once"));
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    request(&a, Request::GroupLeave { group }).await;
    for query in queries(&chat) {
        assert!(!app_call(&a, &query).await.ok);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_reads_fit_the_app_socket_even_for_escaped_text_and_24_recipients() {
    let mut a = Peer::new("a");
    let members: Vec<_> = (0..24).map(|i| Peer::new(&format!("m{i}"))).collect();
    let contacts: Vec<_> = members.iter().collect();
    start(&mut a, &contacts, false, true).await;
    let group = create(&a, "Big", "org.example.chat").await;
    for member in &members {
        add(&a, group, member).await;
    }
    let (_, pass) = grant(&a, "org.example.chat", members[0].id).await;
    let text = "\u{1}".repeat(512);
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(send(&a, group, &text).await);
    }
    for (query, field) in [
        (
            history as fn(&AppPass, NodeId, usize) -> AppRequest,
            "messages",
        ),
        (deliveries, "records"),
    ] {
        let mut seen = Vec::new();
        let mut start = 0;
        loop {
            let page = read(&a, query(&pass, group, start)).await;
            for row in page[field].as_array().unwrap() {
                seen.push(row["message_id"].as_str().unwrap().to_owned());
                if field == "messages" {
                    assert_eq!(row["text"], text);
                } else {
                    assert!(row.get("text").is_none());
                }
                let copies = row["deliveries"].as_array().unwrap();
                assert_eq!(copies.len(), 24);
                for copy in copies {
                    assert!(matches!(
                        copy["state"].as_str(),
                        Some("queued" | "in_flight")
                    ));
                    assert!(copy["member"].is_string());
                    assert_eq!(copy.as_object().unwrap().len(), 2);
                }
            }
            let Some(next) = page["next_start"].as_u64() else {
                break;
            };
            assert!(next as usize > start && next < 5);
            start = next as usize;
        }
        assert!(start > 0);
        seen.sort();
        ids.sort();
        assert_eq!(seen, ids);
        let past = read(&a, query(&pass, group, usize::MAX)).await;
        assert_eq!(past[field], json!([]));
        assert!(past["next_start"].is_null());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_reads_recheck_permission_if_a_grant_changes_during_the_read() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let group = create(&a, "Chat", "org.example.chat").await;
    let id = send(&a, group, "never return after revoke").await;
    let (request_id, pass) = grant(&a, "org.example.chat", b.id).await;
    let state = &a.node().state;
    for revoke in [false, true] {
        let hold = state.groups.hold_group_for_test(group).await;
        let query = if revoke {
            message(&pass, group, &id)
        } else {
            history(&pass, group, 0)
        };
        let mut pending = std::pin::pin!(state.app_request(query));
        // Advance the actual request past its first grant check to the held group lock.
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        let change = if revoke {
            Request::AppRevoke { request_id }
        } else {
            Request::AppGroups {
                request_id,
                enabled: false,
            }
        };
        request(&a, change).await;
        drop(hold);
        let failed = pending.await;
        assert!(!failed.ok && failed.result.is_none());
        if !revoke {
            assert_eq!(failed.error.as_deref(), Some(APP_NO_GROUPS_PERMISSION));
            request(
                &a,
                Request::AppGroups {
                    request_id,
                    enabled: true,
                },
            )
            .await;
            assert_eq!(
                read(&a, history(&pass, group, 0)).await["messages"][0]["message_id"],
                id
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_reads_restart_a_page_if_a_block_changes_its_offset() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true, false).await;
    start(&mut b, &[&a], true, true).await;
    let group = group_of(&a, &[&b]).await;
    let (_, pass) = grant(&b, "test.groups", a.id).await;
    let mut kept = Vec::new();
    for text in ["oldest", "two", "three", "four"] {
        kept.push(send(&b, group, text).await);
    }
    let newest = send(&a, group, "becomes hidden").await;
    wait_delivered(&a, group, &newest, 1).await;
    let page = read(&b, history(&pass, group, 0)).await;
    assert_eq!(page["next_start"], 4);
    assert_eq!(page["messages"][3]["message_id"], newest);

    let state = &b.node().state;
    let hold = state.groups.hold_group_for_test(group).await;
    let mut pending = std::pin::pin!(state.app_request(history(&pass, group, 0)));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(pending.as_mut().poll(&mut cx).is_pending());
    request(&b, Request::ContactBlock { contact: a.id }).await;
    drop(hold);
    let stale = pending.await;
    assert!(!stale.ok && stale.result.is_none(), "{:?}", stale.result);

    let fresh = read(&b, history(&pass, group, 0)).await;
    assert!(fresh["next_start"].is_null());
    let visible: Vec<_> = fresh["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["message_id"].as_str().unwrap())
        .collect();
    assert_eq!(visible, kept);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_reads_hide_blocked_authors_by_id_and_in_history() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true, false).await;
    start(&mut b, &[&a], true, true).await;
    let group = group_of(&a, &[&b]).await;
    let (_, pass) = grant(&b, "test.groups", a.id).await;
    let first = send(&a, group, "before block").await;
    wait_delivered(&a, group, &first, 1).await;
    let received = read(&b, message(&pass, group, &first)).await;
    assert_eq!(received["text"], "before block");
    assert_eq!(received["can_retract"], false);
    assert!(received.get("deliveries").is_none());
    assert_eq!(
        read(&b, deliveries(&pass, group, 0)).await["records"],
        json!([])
    );
    request(&b, Request::ContactBlock { contact: a.id }).await;
    let hidden = send(&a, group, "hidden on arrival").await;
    wait_delivered(&a, group, &hidden, 1).await;
    for id in [&first, &hidden] {
        let failed = app_call(&b, &message(&pass, group, id)).await;
        assert_eq!(failed.error.as_deref(), Some("message unavailable"));
    }
    assert_eq!(
        read(&b, history(&pass, group, 0)).await["messages"],
        json!([])
    );
    request(&b, Request::ContactUnblock { contact: a.id }).await;
    assert!(!app_call(&b, &message(&pass, group, &hidden)).await.ok);
}
