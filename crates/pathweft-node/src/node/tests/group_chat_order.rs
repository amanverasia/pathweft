//! E-72 (D-66): a group chat shows its messages in the order of writing, as far as the signed
//! items tell it. A message fetched by catch-up after being away stands above the message that
//! had seen it, not at the bottom, and the person's own chat learns how many arrived above
//! older rows (`earlier`), so that it can say so.
use super::group_messages::{group_of, messages, send, wait_message};
use super::*;

const CHANNEL: &str = "test.groups";

/// Catch-up runs over Protected Links whose authenticated peer key is the source (D-52).
async fn start(peer: &mut Peer, contacts: &[&Peer]) {
    peer.start_direct_protected(contacts, false).await;
}

fn speed_up(peers: &[&Peer]) {
    for peer in peers {
        peer.node().state.speed_up_catchup();
    }
    for from in peers {
        for to in peers {
            if from.id != to.id && from.node().state.contact(&to.id).is_some() {
                from.node().state.groupmsg.set_support_version(to.id, 2);
            }
        }
    }
}

/// One page of the chat, as the person's own chat (`own_chat`) or another app with the groups
/// permission reads it.
async fn page_at(
    peer: &Peer,
    group: NodeId,
    start: usize,
    since: Option<&str>,
    own_chat: bool,
) -> Response {
    let channel: AppChannel = CHANNEL.parse().unwrap();
    let read = AppOperation::GroupMessages {
        group,
        start,
        since: since.map(str::to_owned),
    };
    let node = peer.node();
    if own_chat {
        node.request_for_own_chat(channel, &[], true, read).await
    } else {
        node.request_for_app_grant(channel, &[], true, read).await
    }
}

async fn page(peer: &Peer, group: NodeId, since: Option<&str>, own_chat: bool) -> Response {
    page_at(peer, group, 0, since, own_chat).await
}

/// What the list of chats reads about the group (E-77).
async fn activity(peer: &Peer, group: NodeId, own_chat: bool) -> Value {
    let channel: AppChannel = CHANNEL.parse().unwrap();
    let read = AppOperation::GroupActivity { group };
    let node = peer.node();
    let reply = if own_chat {
        node.request_for_own_chat(channel, &[], true, read).await
    } else {
        node.request_for_app_grant(channel, &[], true, read).await
    };
    assert!(reply.ok, "{}: {:?}", peer.name, reply.error);
    reply.result.unwrap()
}

async fn chat(peer: &Peer, group: NodeId, since: Option<&str>) -> Value {
    let reply = page(peer, group, since, true).await;
    assert!(reply.ok, "{}: {:?}", peer.name, reply.error);
    reply.result.unwrap()
}

fn texts(page: &Value) -> Vec<String> {
    page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap_or("").to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_fetched_by_catch_up_stands_above_the_reply_that_had_seen_it() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    let group = group_of(&a, &[&b, &c]).await;
    speed_up(&[&a, &b, &c]);
    // B is away while A asks; only C has the question when A goes away too.
    b.stop().await;
    let question = send(&a, group, "where shall we meet?").await;
    wait_message(&c, group, "where shall we meet?").await;
    a.stop().await;
    // C answers while B is back, and holds its catch-up answers until the answer is there.
    c.node().state.catchup_hold_replies_test(true);
    start(&mut b, &[&a, &c]).await;
    speed_up(&[&b, &c]);
    let answer = send(&c, group, "at the station").await;
    wait_message(&b, group, "at the station").await;
    let shown = chat(&b, group, None).await;
    assert_eq!(texts(&shown), vec!["at the station"]);
    assert_eq!(shown["last_arrived"], json!(answer));
    assert_eq!(shown["incoming"], json!([answer]), "{shown}");
    assert!(shown.get("earlier").is_none() && shown.get("earlier_ids").is_none());
    let mark = shown["last_arrived"].as_str().unwrap().to_owned();
    let answered_ms = shown["messages"][0]["received_at_ms"].as_u64().unwrap();
    assert_eq!(
        activity(&b, group, true).await["newest_ms"],
        json!(answered_ms)
    );

    c.node().state.catchup_hold_replies_test(false);
    wait_message(&b, group, "where shall we meet?").await;
    let shown = chat(&b, group, Some(&mark)).await;
    assert_eq!(
        texts(&shown),
        vec!["where shall we meet?", "at the station"],
        "the question stands above the answer that had seen it: {shown}"
    );
    assert_eq!(shown["earlier"], json!(1), "{shown}");
    assert_eq!(shown["earlier_ids"], json!([question]), "{shown}");
    assert_eq!(
        shown["incoming"]
            .as_array()
            .unwrap()
            .iter()
            .collect::<HashSet<_>>(),
        HashSet::from([&json!(question), &json!(answer)]),
        "{shown}"
    );
    // An older page (`start > 0`) omits `incoming` even for the built-in chat.
    let older = page_at(&b, group, 1, None, true).await;
    assert!(older.ok, "{:?}", older.error);
    let older = older.result.unwrap();
    assert!(older.get("incoming").is_none(), "{older}");
    let rows = shown["messages"].as_array().unwrap();
    assert_eq!(rows[0]["message_id"], json!(question));
    assert_eq!(rows[0]["earlier"], json!(true));
    assert!(rows[1].get("earlier").is_none(), "{shown}");
    assert_eq!(shown["last_arrived"], json!(question));
    assert!(shown["next_start"].is_null());
    // Chats moves the group up for the question, though the answer stays its bottom row (E-77).
    let asked_ms = rows[0]["received_at_ms"].as_u64().unwrap();
    assert!(asked_ms > answered_ms);
    let own = activity(&b, group, true).await;
    assert_eq!(own["last"]["text"], "at the station", "{own}");
    assert_eq!(own["newest_ms"], json!(asked_ms), "{own}");
    // From the new mark there is nothing earlier.
    let again = chat(&b, group, Some(&question)).await;
    assert_eq!(again["earlier"], json!(0));
    assert_eq!(again["earlier_ids"], json!([]));
    // On A's and C's phones it arrived in that order anyway; the owner's listing of the store
    // stays in arrival order.
    let listing: Vec<_> = messages(&b, group)
        .await
        .iter()
        .map(|row| row["text"].clone())
        .collect();
    assert_eq!(
        listing,
        vec![json!("at the station"), json!("where shall we meet?")]
    );
    assert_eq!(
        texts(&chat(&c, group, None).await),
        vec!["where shall we meet?", "at the station"]
    );

    // Another app reads the same order, without what only the person's own chat gets, and
    // cannot pass `since`.
    let other = page(&b, group, None, false).await;
    assert!(other.ok, "{:?}", other.error);
    let other = other.result.unwrap();
    assert_eq!(
        texts(&other),
        vec!["where shall we meet?", "at the station"]
    );
    for field in ["last_arrived", "earlier", "earlier_ids", "incoming"] {
        assert!(other.get(field).is_none(), "{other}");
    }
    let other_activity = activity(&b, group, false).await;
    assert_eq!(other_activity["last"]["text"], "at the station");
    assert!(
        other_activity.get("newest_ms").is_none(),
        "{other_activity}"
    );
    let refused = page(&b, group, Some(&mark), false).await;
    assert!(!refused.ok);
    // A `since` that names nothing shown gives no count, and one that is not an ID is refused.
    let unknown = chat(&b, group, Some(&"ab".repeat(32))).await;
    assert!(
        unknown.get("earlier").is_none() && unknown.get("earlier_ids").is_none(),
        "{unknown}"
    );
    assert!(!page(&b, group, Some("not hex"), true).await.ok);
}
