//! A platform host (Android) keeps its own grants and hands over the verified channel, the
//! granted contacts and the groups permission. Its apps pass the same checks and get the same
//! replies as a desktop app, and an uninstall erases their text (D-17).
use super::super::group_live_retract::assert_scrubbed;
use super::super::group_messages::{group_of, send, wait_delivered, wait_message};
use super::reads::{deliveries, grant, history, message, read};
use super::*;
use crate::AppOperation as Op;
use std::fs;

const APP: &str = "test.groups";

async fn ask(peer: &Peer, channel: &str, contacts: &[NodeId], operation: Op) -> Response {
    peer.node()
        .request_for_app_grant(channel.parse().unwrap(), contacts, true, operation)
        .await
}

async fn answer(peer: &Peer, contacts: &[NodeId], operation: Op) -> Value {
    let response = ask(peer, APP, contacts, operation).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

fn text(group: NodeId, text: &str) -> Op {
    Op::GroupSend {
        group,
        text: text.into(),
        lifetime_ms: None,
        hops: None,
    }
}

/// Every group operation that names an existing group.
fn on_group(group: NodeId, contact: NodeId, id: &str) -> Vec<Op> {
    let message_id = || id.to_owned();
    vec![
        Op::GroupAdd { group, contact },
        text(group, "not allowed"),
        Op::GroupRetract {
            group,
            target_msg_id: message_id(),
            lifetime_ms: None,
            hops: None,
        },
        Op::GroupMessages {
            group,
            start: 0,
            since: None,
        },
        Op::GroupMessageRead {
            group,
            message_id: message_id(),
        },
        Op::GroupMessageForget {
            group,
            message_id: message_id(),
        },
        Op::GroupOutbox { group, start: 0 },
        Op::GroupOutboxCancel {
            group,
            message_id: message_id(),
        },
        Op::GroupOutboxForget {
            group,
            message_id: message_id(),
        },
        Op::GroupActivity { group },
    ]
}

fn saved(peer: &Peer, folder: &str, group: NodeId) -> Value {
    let path = peer.dir.0.join(folder).join(format!("{group}.json"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn history_file(peer: &Peer, group: NodeId) -> Vec<Value> {
    let file = saved(peer, "control.sock.group-messages", group);
    file["records"].as_array().unwrap().clone()
}

fn bodies(peer: &Peer, group: NodeId) -> usize {
    let records = history_file(peer, group);
    records.iter().filter(|r| r.get("sealed").is_some()).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_group_operations_need_the_permission_and_the_signed_channel() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, false).await;
    let group = create(&a, "Chat", APP).await;
    add(&a, group, &b).await;
    let id = send(&a, group, "kept").await;
    let before = (
        history_file(&a, group),
        saved(&a, "control.sock.groups", group),
    );
    let mut all = on_group(group, b.id, &id);
    all.extend([
        Op::GroupStatus { start: 0 },
        Op::GroupCreate {
            name: "Another".into(),
        },
    ]);
    for operation in all {
        let channel = APP.parse().unwrap();
        let refused = a
            .node()
            .request_for_app_grant(channel, &[b.id], false, operation)
            .await;
        assert_eq!(refused.error.as_deref(), Some(APP_NO_GROUPS_PERMISSION));
        assert!(refused.result.is_none());
    }
    for operation in on_group(group, b.id, &id) {
        let refused = ask(&a, "org.example.other", &[b.id], operation).await;
        assert_eq!(
            refused.error.as_deref(),
            Some("group unavailable to this app")
        );
        assert!(refused.result.is_none());
    }
    let other = ask(
        &a,
        "org.example.other",
        &[b.id],
        Op::GroupStatus { start: 0 },
    )
    .await;
    assert!(other.ok && rows(&other).is_empty());
    let after = (
        history_file(&a, group),
        saved(&a, "control.sock.groups", group),
    );
    assert_eq!(before, after, "a refused request changed something");
    assert_eq!(a.node().state.groups.held_groups(), [group]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_group_replies_match_the_desktop_app_socket() {
    let (mut a, mut b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c], true, true).await;
    start(&mut b, &[&a], true, false).await;
    let group = group_of(&a, &[&b]).await;
    // The same channel has a desktop pass, so both transports can be asked the same question.
    let (_, pass) = grant(&a, APP, c.id).await;
    let granted = [c.id];

    let created = answer(&a, &granted, Op::GroupCreate { name: "New".into() }).await;
    assert_eq!(created.as_object().unwrap().len(), 1);
    let new: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    assert_eq!(show(&a, new).await["channel"], APP);

    let stranger = Op::GroupAdd {
        group: new,
        contact: b.id,
    };
    let refused = ask(&a, APP, &granted, stranger).await;
    assert_eq!(
        refused.error.as_deref(),
        Some("recipient is outside the app grant")
    );
    let invite = || Op::GroupAdd {
        group: new,
        contact: c.id,
    };
    assert_eq!(
        answer(&a, &granted, invite()).await,
        json!({"invited": true}),
        "no proof, reference or route"
    );
    // A second invitation of the same person waits for the first (E-74); the built-in chat shows
    // this reason to the owner.
    assert_eq!(
        ask(&a, APP, &granted, invite()).await.error.as_deref(),
        Some("this person already has an outstanding invitation to the group")
    );
    // Only the invited person can accept, so the membership is unchanged.
    assert_eq!(show(&a, new).await["members"].as_array().unwrap().len(), 1);

    let limited = Op::GroupSend {
        group,
        text: "two hops".into(),
        lifetime_ms: Some(60_000),
        hops: Some(2),
    };
    let sent = answer(&a, &granted, limited).await;
    let desktop = read(
        &a,
        AppRequest::GroupSend {
            pass: copy_of(&pass),
            group,
            text: "from the desktop".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    let fields =
        |value: &Value| -> Vec<String> { value.as_object().unwrap().keys().cloned().collect() };
    assert_eq!(fields(&sent), fields(&desktop));
    assert_eq!(sent["fanout_copies"], 1);
    let id = sent["msg_id"].as_str().unwrap().to_owned();
    for id in [&id, desktop["msg_id"].as_str().unwrap()] {
        wait_delivered(&a, group, id, 1).await;
    }
    let read_one = |id: &str| Op::GroupMessageRead {
        group,
        message_id: id.into(),
    };
    assert_eq!(
        answer(&a, &granted, read_one(&id)).await,
        read(&a, message(&pass, group, &id)).await
    );
    assert_eq!(
        answer(
            &a,
            &granted,
            Op::GroupMessages {
                group,
                start: 0,
                since: None
            }
        )
        .await,
        read(&a, history(&pass, group, 0)).await
    );
    let outbox = answer(&a, &granted, Op::GroupOutbox { group, start: 0 }).await;
    assert_eq!(outbox, read(&a, deliveries(&pass, group, 0)).await);
    let row = outbox["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["message_id"] == id)
        .unwrap();
    let lifetime = row["expires_at_ms"].as_u64().unwrap() - row["created_at_ms"].as_u64().unwrap();
    assert_eq!(lifetime, 60_000);
    assert!(!outbox.to_string().contains("two hops"));

    // An invalid text is an error, not a queued:false answer, and nothing is saved.
    let count = history_file(&a, group).len();
    assert!(!ask(&a, APP, &granted, text(group, "")).await.ok);
    assert_eq!(history_file(&a, group).len(), count);

    let forget_record = Op::GroupOutboxForget {
        group,
        message_id: id.clone(),
    };
    assert_eq!(
        answer(&a, &granted, forget_record).await,
        json!({"forgotten": true})
    );
    assert_eq!(
        answer(&a, &granted, read_one(&id)).await["text"],
        "two hops",
        "forgetting the delivery record keeps the text"
    );
    let retract = Op::GroupRetract {
        group,
        target_msg_id: id.clone(),
        lifetime_ms: None,
        hops: None,
    };
    let retracted = answer(&a, &granted, retract).await;
    assert_eq!(fields(&retracted), fields(&desktop));
    assert_eq!(
        answer(&a, &granted, read_one(&id)).await["kind"],
        "retracted"
    );
    let second = desktop["msg_id"].as_str().unwrap();
    let forget_text = Op::GroupMessageForget {
        group,
        message_id: second.into(),
    };
    assert_eq!(
        answer(&a, &granted, forget_text).await,
        json!({"forgotten": true})
    );
    assert!(!ask(&a, APP, &granted, read_one(second)).await.ok);

    b.stop().await;
    let waiting = answer(&a, &granted, text(group, "cancel me")).await;
    let cancel = Op::GroupOutboxCancel {
        group,
        message_id: waiting["msg_id"].as_str().unwrap().into(),
    };
    // A copy that may already have been written is left to finish.
    let cancelled = answer(&a, &granted, cancel).await["cancelled"].clone();
    assert!(cancelled == 0 || cancelled == 1, "{cancelled}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uninstalled_app_loses_its_text_but_keeps_its_groups() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true, false).await;
    start(&mut b, &[&a], true, false).await;
    let group = group_of(&a, &[&b]).await;
    let other = create(&a, "Other app", "org.example.other").await;
    send(&a, other, "another app's text").await;
    send(&b, group, "received").await;
    wait_message(&a, group, "received").await;
    let delivered = send(&a, group, "delivered").await;
    wait_delivered(&a, group, &delivered, 1).await;
    let withdrawn = send(&a, group, "withdrawn").await;
    wait_delivered(&a, group, &withdrawn, 1).await;
    b.stop().await;
    request(
        &a,
        Request::GroupMessageRetract {
            group,
            target: withdrawn.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    let waiting = send(&a, group, "never sent").await;
    let headers: Vec<_> = history_file(&a, group)
        .into_iter()
        .map(|record| record["signed"].clone())
        .collect();
    // A phone may keep the body of a retracted message until it is forgotten (spec section 5).
    assert_eq!(bodies(&a, group), 4);

    let gone = || Request::GroupForgetApp {
        channel: APP.parse().unwrap(),
    };
    let done = request(&a, gone()).await;
    assert_eq!(
        done,
        json!({"channel": APP, "groups": 1, "erased": 4, "unreadable": 0})
    );
    assert_eq!(bodies(&a, group), 0);
    let kept: Vec<_> = history_file(&a, group)
        .into_iter()
        .map(|record| record["signed"].clone())
        .collect();
    assert_eq!(kept, headers, "the signed headers and the retraction stay");
    for id in [&delivered, &withdrawn, &waiting] {
        assert_scrubbed(&a, group, id);
    }
    assert_eq!(bodies(&a, other), 1, "another app's text is untouched");
    assert_eq!(
        show(&a, group).await["members"].as_array().unwrap().len(),
        2
    );

    // A restart, a member that still holds the old text and the interrupted outbox bring nothing
    // back. The pending retraction still goes out, and the group still works.
    a.stop().await;
    start(&mut a, &[&b], true, false).await;
    start(&mut b, &[&a], true, false).await;
    let next = send(&a, group, "after the uninstall").await;
    wait_delivered(&a, group, &next, 1).await;
    send(&b, group, "still a member").await;
    wait_message(&a, group, "still a member").await;
    timeout(Duration::from_secs(20), async {
        loop {
            let rows = super::super::group_messages::messages(&b, group).await;
            assert!(rows.iter().all(|row| row["message_id"] != waiting));
            let row = rows.iter().find(|row| row["message_id"] == withdrawn);
            if row.unwrap().get("text").is_none() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the queued retraction is delivered after the uninstall");
    assert_eq!(bodies(&a, group), 2);
    assert_eq!(request(&a, gone()).await["erased"], 2);

    // Text of a group the person has left is erased too.
    send(&a, group, "before leaving").await;
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    request(&a, Request::GroupLeave { group }).await;
    assert_eq!(request(&a, gone()).await["erased"], 1);
    assert_eq!(bodies(&a, group), 0);
    assert_eq!(request(&a, gone()).await["erased"], 0);
    assert_eq!(bodies(&a, other), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uninstall_cleanup_does_what_it_can_and_counts_what_it_cannot_read() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true, false).await;
    start(&mut b, &[&a], true, false).await;
    // The history of this one is damaged below, while a copy of its message still waits.
    let lost = group_of(&a, &[&b]).await;
    b.stop().await;
    let waiting = send(&a, lost, "erase me").await;
    let good = create(&a, "Good", APP).await;
    let damaged = create(&a, "Damaged group", APP).await;
    for group in [good, damaged] {
        send(&a, group, "erase me").await;
    }
    let file = |folder: &str, group| a.dir.0.join(folder).join(format!("{group}.json"));
    let paths = [
        file("control.sock.groups", damaged),
        file("control.sock.group-messages", lost),
    ];
    a.stop().await;
    let saved = paths.each_ref().map(|path| fs::read(path).unwrap());
    for (path, saved) in paths.iter().zip(&saved) {
        fs::write(path, &saved[..saved.len() / 2]).unwrap();
    }
    start(&mut a, &[&b], true, false).await;
    let gone = || Request::GroupForgetApp {
        channel: APP.parse().unwrap(),
    };
    // Not an error: the host would repeat it at every start, and one day erase the text of a
    // later installation.
    assert_eq!(
        request(&a, gone()).await,
        json!({"channel": APP, "groups": 2, "erased": 1, "unreadable": 2})
    );
    assert_eq!(bodies(&a, good), 0);
    assert_scrubbed(&a, lost, &waiting);
    a.stop().await;
    for (path, saved) in paths.iter().zip(&saved) {
        fs::write(path, saved).unwrap();
    }
    start(&mut a, &[&b], true, false).await;
    assert_eq!(
        request(&a, gone()).await,
        json!({"channel": APP, "groups": 3, "erased": 2, "unreadable": 0})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uninstall_cleanup_tries_every_group_and_reports_a_failed_save() {
    let mut a = Peer::new("a");
    start(&mut a, &[], false, false).await;
    let mut groups = Vec::new();
    for name in ["First", "Second"] {
        let group = create(&a, name, APP).await;
        send(&a, group, "erase me").await;
        groups.push(group);
    }
    let history = |group: NodeId| {
        a.dir
            .0
            .join("control.sock.group-messages")
            .join(format!("{group}.json"))
    };
    for &group in &groups {
        crate::storage::fail_after_rename::arm(&history(group));
    }
    let gone = || Request::GroupForgetApp {
        channel: APP.parse().unwrap(),
    };
    let failed = a.node().request(gone()).await;
    assert!(!failed.ok, "the host has to ask again");
    for &group in &groups {
        crate::storage::fail_after_rename::disarm(&history(group));
        // The new file was in place before the injected error, so both groups were tried.
        assert_eq!(bodies(&a, group), 0);
    }
    assert_eq!(request(&a, gone()).await["unreadable"], 0);
}
