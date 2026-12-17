//! D-56 step 2: when and over what the person's own messages first left this device, and when
//! they were confirmed, as the chat shows them. Kept on this device only, and never for an app.
use super::group_messages::{group_of, send, start, wait_delivered};
use super::network_view::link;
use super::*;

/// The row of one own text in the chat with `contact`.
fn own_row(peer: &Peer, contact: &Peer, id: Uuid) -> Value {
    let page = peer.node().personal_messages(Some(contact.id), 0).unwrap();
    let rows = page["messages"].as_array().unwrap();
    let row = rows.iter().find(|row| row["message_id"] == json!(id));
    row.unwrap_or_else(|| panic!("{id} is not in {page}"))
        .clone()
}

/// The one member copy of a group message as a chat on the host reads it: the person's own chat,
/// or another app with the groups permission.
async fn copy(peer: &Peer, group: NodeId, message: &str, own_chat: bool) -> Value {
    let channel: AppChannel = "test.groups".parse().unwrap();
    let read = AppOperation::GroupMessages {
        group,
        start: 0,
        since: None,
    };
    let node = peer.node();
    let reply = if own_chat {
        node.request_for_own_chat(channel, &[], true, read).await
    } else {
        node.request_for_app_grant(channel, &[], true, read).await
    };
    assert!(reply.ok, "{:?}", reply.error);
    let page = reply.result.unwrap();
    let rows = page["messages"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|row| row["message_id"] == message)
        .unwrap();
    let copies = row["deliveries"].as_array().unwrap();
    assert_eq!(copies.len(), 1, "{row}");
    copies[0].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_text_says_how_it_left_on_a_path_that_was_found_and_when_it_arrived() {
    let (mut a, mut b, mut relay) = (Peer::new("A"), Peer::new("B"), Peer::new("R"));
    relay.start_with(&[], &[], true).await;
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b], &[], true).await;
    link(&a, &relay).await;
    link(&b, &relay).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    let before = outbox::now_ms().unwrap();
    let id = queue_text(a.node(), b.id).await;
    wait_for_outbox_30(a.node(), id, "delivered").await;
    let row = own_row(&a, &b, id);
    let way = (&row["left"]["over"], &row["left"]["hops"]);
    assert_eq!(way, (&json!("bluetooth"), &json!([2, 2])), "{row}");
    let left = row["left"]["at_ms"].as_u64().unwrap();
    let confirmed = row["confirmed_ms"].as_u64().unwrap();
    assert!(before <= left && left <= confirmed, "{row}");
    // What arrived says neither, and the outbox list for the owner and apps stays as it was.
    let received = own_row(&b, &a, id);
    assert!(received.get("left").is_none() && received.get("confirmed_ms").is_none());
    let listed = a.node().request(Request::Outbox).await.result.unwrap();
    let entry = &listed["entries"][0];
    assert!(entry.get("left").is_none() && entry.get("confirmed_ms").is_none());
    // Both survive a restart.
    a.stop().await;
    a.start_with(&[&b], &[], true).await;
    assert_eq!(own_row(&a, &b, id), row);
    for peer in [&mut a, &mut b, &mut relay] {
        peer.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_persons_own_chat_learns_how_each_group_copy_left() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let before = outbox::now_ms().unwrap();
    let message = send(&a, group, "to the group").await;
    wait_delivered(&a, group, &message, 1).await;
    let id = queue_text(a.node(), b.id).await;
    wait_for_outbox_30(a.node(), id, "delivered").await;
    // Both took the route that was set by hand: no hops.
    let (group_copy, text) = (copy(&a, group, &message, true).await, own_row(&a, &b, id));
    for row in [&group_copy, &text] {
        let left = row["left"].as_object().unwrap();
        assert_eq!(left.len(), 2, "{row}");
        assert_eq!(left["over"], "fixed");
        let at = left["at_ms"].as_u64().unwrap();
        assert!(
            before <= at && at <= row["confirmed_ms"].as_u64().unwrap(),
            "{row}"
        );
    }
    assert_eq!(
        (&group_copy["member"], &group_copy["state"]),
        (&json!(b.id), &json!("delivered"))
    );
    // Another app with the groups permission sees the member and the state, nothing else.
    let app = json!({"member": b.id, "state": "delivered"});
    assert_eq!(copy(&a, group, &message, false).await, app);
    // Nothing of it is in what the member received.
    let theirs = super::group_messages::messages(&b, group).await;
    assert!(
        !serde_json::to_string(&theirs)
            .unwrap()
            .contains("confirmed_ms")
    );
    a.stop().await;
    start(&mut a, &[&b]).await;
    assert_eq!(copy(&a, group, &message, true).await, group_copy);
    assert_eq!(own_row(&a, &b, id), text);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_that_never_left_says_nothing_about_it() {
    let (mut a, b) = (Peer::new("A"), Peer::new("B"));
    a.start_with(&[&b], &[], false).await;
    let id = queue_text(a.node(), b.id).await;
    sleep(Duration::from_secs(2)).await; // The worker tried: there is no route.
    let row = own_row(&a, &b, id);
    assert_eq!(row["state"], "queued");
    assert!(row.get("left").is_none() && row.get("confirmed_ms").is_none());
    a.stop().await;
}
