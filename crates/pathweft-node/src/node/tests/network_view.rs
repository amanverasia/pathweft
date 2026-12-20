//! D-56: what a screen about the network shows, and whom the node looks for meanwhile.
use super::*;

async fn view(peer: &Peer, watching: bool) -> Value {
    let request = Request::Network {
        after: None,
        contact: None,
        watching,
        start: 0,
    };
    let reply = peer.node().request(request).await;
    reply.result.unwrap()
}

fn row(view: &Value, person: &Peer) -> Value {
    let people = view["people"].as_array().unwrap();
    let row = people.iter().find(|row| row["id"] == json!(person.id));
    row.unwrap().clone()
}

async fn until(peer: &Peer, watching: bool, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..300 {
        let view = view(peer, watching).await;
        if ready(&view) {
            return view;
        }
        sleep(Duration::from_millis(100)).await;
    }
    panic!("{what}: {}", view(peer, watching).await);
}

/// Watch the screen of `peer`, as the app does, until `ready` says that it is right.
async fn watch(peer: &Peer, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
    until(peer, true, what, ready).await
}

pub(super) async fn link(a: &Peer, b: &Peer) {
    for (node, peer) in [(a, b), (b, a)] {
        let up = Request::LinkUp {
            address: peer.addr,
            kind: DiscoveryLinkKind::Ble,
            expected_peer: None,
        };
        assert!(node.node().request(up).await.ok);
    }
}

/// The row of one person, as their chat or their page asks for it.
async fn person(peer: &Peer, contact: &Peer, watching: bool) -> Value {
    let request = Request::Network {
        after: None,
        contact: Some(contact.id),
        watching,
        start: 0,
    };
    peer.node().request(request).await.result.unwrap()
}

/// Keep the chat of `contact` open on `peer` until `ready` says that it is right.
async fn chat_open(
    peer: &Peer,
    contact: &Peer,
    what: &str,
    ready: impl Fn(&Value) -> bool,
) -> Value {
    for _ in 0..300 {
        let seen = person(peer, contact, true).await;
        if ready(&seen) {
            return seen;
        }
        sleep(Duration::from_millis(100)).await;
    }
    panic!("{what}: {}", person(peer, contact, true).await);
}

/// How many searches for `contact` failed.
fn searches_for(peer: &Peer, contact: &Peer) -> usize {
    let failed = peer.events_named("route_failed");
    let named = |e: &&Value| e["details"]["destination"] == json!(contact.id);
    failed.iter().filter(named).count()
}

async fn group_reach(peer: &Peer, group: NodeId) -> Value {
    let reply = peer.node().request(Request::GroupReach { group }).await;
    assert!(reply.ok, "{:?}", reply.error);
    reply.result.unwrap()
}

fn member(reach: &Value, person: &Peer) -> Value {
    let members = reach["members"].as_array().unwrap();
    let row = members.iter().find(|row| row["id"] == json!(person.id));
    row.unwrap_or_else(|| panic!("{} is missing: {reach}", person.name))
        .clone()
}

/// A group of `owner` with `others` added, as `owner` sees it. Nothing has to reach them.
async fn new_group(owner: &Peer, others: &[&Peer]) -> NodeId {
    let create = Request::GroupCreate {
        name: "Friends".into(),
        channel: "test.groups".parse().unwrap(),
    };
    let created = owner.node().request(create).await.result.unwrap();
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    for other in others {
        let add = Request::GroupAdd {
            group,
            contact: other.id,
            label: String::new(),
        };
        assert!(owner.node().request(add).await.ok);
    }
    group
}

/// The clock on the wall says that the last sign of life of `contact` was so long ago, and so was
/// the last search.
fn no_sign_of_life(peer: &Peer, contact: &Peer, minutes: u64) {
    let then = outbox::now_ms().unwrap() - minutes * 60_000;
    let view = &peer.node().state.view;
    view.reached(contact.id, then);
    view.new_neighbour();
}

fn lately(view: &Value, what: &str) -> Vec<Value> {
    let entries = view["lately"].as_array().unwrap().iter();
    entries.filter(|e| e["what"] == what).cloned().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn people_are_looked_for_only_while_somebody_watches() {
    let (mut a, mut b, c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
    let mut relay = Peer::new("R");
    relay.start_with(&[], &[], true).await;
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b, &c], &[], true).await;
    link(&a, &relay).await;
    link(&b, &relay).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    relay.wait_bound(2).await;
    for _ in 0..8 {
        let seen = view(&a, false).await;
        assert!(row(&seen, &b).get("path").is_none());
        assert!(row(&seen, &b).get("looking").is_none());
        sleep(Duration::from_millis(250)).await;
    }
    assert!(a.events_named("route_failed").is_empty(), "nobody looked");

    let first = view(&a, true).await;
    assert_eq!(row(&first, &b)["looking"], true);
    let to_b = |v: &Value| row(v, &b)["path"].is_object() && !lately(v, "path_found").is_empty();
    let found = watch(&a, "a path to B", to_b).await;
    let path = &row(&found, &b)["path"];
    assert_eq!(
        (&path["over"], &path["hops"]),
        (&json!("bluetooth"), &json!([2, 2]))
    );
    assert!(row(&found, &b).get("looking").is_none());
    assert!(path["since_ms"].as_u64() >= found["since_ms"].as_u64());
    assert!(row(&found, &b)["reached_ms"].is_u64());
    let entry = &lately(&found, "path_found")[0];
    assert_eq!(
        (&entry["contact"], &entry["hops"]),
        (&json!(b.id), &json!(2))
    );

    // C is not there. The node says so after the first search, and does not ask all the time.
    let away = |v: &Value| row(v, &c).get("looking").is_none();
    watch(&a, "no path to C", away).await;
    let searches = async || {
        sleep(Duration::from_secs(1)).await; // The last one has ended, and its event is here.
        a.events_named("route_failed").len()
    };
    let before = searches().await;
    for _ in 0..20 {
        assert!(away(&view(&a, true).await));
        sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(searches().await, before);

    // B has a path since A searched, but only its own search tells how long that is.
    assert!(row(&view(&b, false).await, &a)["path"].is_object());
    let measured = |v: &Value| row(v, &a)["path"]["hops"] == json!([2, 2]);
    watch(&b, "the length of the path to A", measured).await;
    assert_eq!(
        row(&view(&a, false).await, &b)["path"]["hops"],
        json!([2, 2])
    );

    // Nobody has asked for more than 15 seconds. Then even a new neighbour is no reason to look.
    sleep(Duration::from_secs(16)).await;
    let before = searches().await;
    let mut stranger = Peer::new("S");
    stranger.start_with(&[], &[], true).await;
    link(&a, &stranger).await;
    a.wait_bound(2).await;
    sleep(Duration::from_secs(4)).await;
    assert_eq!(searches().await, before);
    for peer in [&mut a, &mut b, &mut relay, &mut stranger] {
        peer.stop().await;
    }
}

/// A phone slept in a pocket. Its own timers stood still, so it still has the path, but the devices
/// on the way may have dropped it, and nobody told this phone when the contact left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_path_without_a_sign_of_life_for_long_is_checked_first() {
    let (mut a, mut b, mut relay) = (Peer::new("A"), Peer::new("B"), Peer::new("R"));
    relay.start_with(&[], &[], true).await;
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b], &[], true).await;
    link(&a, &relay).await;
    link(&b, &relay).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    let found = |v: &Value| row(v, &b)["path"]["hops"] == json!([2, 2]);
    watch(&a, "a path to B", found).await;

    // Shortly before the time is over B is asked again. The row does not change meanwhile.
    no_sign_of_life(&a, &b, 9);
    let asked_at = outbox::now_ms().unwrap();
    let answered = |v: &Value| {
        assert!(found(v) && row(v, &b).get("looking").is_none());
        row(v, &b)["reached_ms"].as_u64().unwrap() >= asked_at
    };
    watch(&a, "a new sign of life", answered).await;

    no_sign_of_life(&a, &b, 11);
    assert!(
        a.node()
            .state
            .discovery
            .as_ref()
            .unwrap()
            .engine
            .lock()
            .unwrap()
            .path(b.id)
            .is_some()
    );
    assert!(row(&view(&a, false).await, &b).get("path").is_none());
    watch(&a, "B is still there", found).await;

    b.stop().await;
    sleep(Duration::from_secs(1)).await;
    no_sign_of_life(&a, &b, 11);
    let gone = |v: &Value| {
        assert!(row(v, &b).get("path").is_none());
        row(v, &b).get("looking").is_none()
    };
    sleep(Duration::from_secs(16)).await; // The screen was closed and opens again.
    assert_eq!(row(&view(&a, true).await, &b)["looking"], true);
    watch(&a, "nobody answers for B", gone).await;
    for peer in [&mut a, &mut relay] {
        peer.stop().await;
    }
}

/// With forward secrecy the two sides first exchange keys, and those are confirmed, too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_what_the_person_wrote_is_said_to_be_confirmed() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    super::group_messages::start_secure(&mut b, &[&a]).await;
    super::group_messages::start_secure(&mut a, &[&b]).await;
    timeout(Duration::from_secs(30), async {
        while a.events_named("delivery_confirmed").is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the keys are confirmed");
    let seen = view(&a, false).await;
    assert_eq!(lately(&seen, "confirmed"), [] as [Value; 0]);
    assert!(row(&seen, &b)["reached_ms"].is_u64(), "a sign of life");
    let id = queue_text(a.node(), b.id).await;
    wait_for_outbox_30(a.node(), id, "delivered").await;
    let one = |v: &Value| lately(v, "confirmed").len() == 1;
    until(&a, false, "one text was confirmed", one).await;
    a.stop().await;
    b.stop().await;
}

/// Somebody was looked for in vain a moment ago. A device that comes near may know the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_neighbour_is_asked_for_everybody() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    let (mut stranger, mut relay) = (Peer::new("S"), Peer::new("R"));
    stranger.start_with(&[], &[], true).await;
    relay.start_with(&[], &[], true).await;
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b], &[], true).await;
    link(&a, &stranger).await;
    link(&b, &relay).await;
    a.wait_bound(1).await;
    watch(&a, "no path to B", |v| row(v, &b).get("looking").is_none()).await;
    link(&a, &relay).await;
    watch(&a, "a path to B", |v| row(v, &b)["path"].is_object()).await;
    for peer in [&mut a, &mut b, &mut stranger, &mut relay] {
        peer.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_screen_knows_what_happened_also_after_a_restart() {
    let (mut a, mut b, c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
    let mut relay = Peer::new("R");
    relay.start_with(&[], &[], true).await;
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b, &c], &[], true).await;
    link(&a, &relay).await;
    link(&b, &relay).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    for _ in 0..2 {
        let id = queue_text(a.node(), b.id).await;
        wait_for_outbox_30(a.node(), id, "delivered").await;
    }
    queue_text(a.node(), c.id).await;
    let both = |v: &Value| lately(v, "confirmed").len() == 2;
    let before = until(&a, false, "both receipts", both).await;
    assert_eq!(row(&before, &c)["waiting"], 1);
    assert!(row(&before, &b).get("waiting").is_none());
    assert!(row(&before, &c).get("reached_ms").is_none());
    let reached = row(&before, &b)["reached_ms"].as_u64().unwrap();
    assert!(reached >= before["since_ms"].as_u64().unwrap());
    let confirmed = lately(&before, "confirmed");
    assert!(confirmed.iter().all(|e| e["contact"] == json!(b.id)));
    assert!(!before.to_string().contains("durable"), "never a text");

    // The relay passed packets on. They are one line, and it does not know for whom.
    let one_line = |v: &Value| {
        let lines = lately(v, "passed_on");
        lines.len() == 1 && lines[0]["count"] == v["passed_on"]
    };
    let passed = until(&relay, false, "one line for all packets", one_line).await;
    let lines = lately(&passed, "passed_on");
    assert!(lines[0]["count"].as_u64().unwrap() >= 4);
    assert!(lines[0].get("contact").is_none());

    b.stop().await;
    let lost = |v: &Value| row(v, &b).get("path").is_none() && !lately(v, "path_lost").is_empty();
    let down = Request::LinkDown {
        address: relay.addr,
    };
    assert!(a.node().request(down).await.ok);
    let alone = watch(&a, "the path is gone", lost).await;
    assert_eq!(lately(&alone, "path_lost")[0]["contact"], json!(b.id));
    assert_eq!(lately(&alone, "link_closed")[0]["over"], "bluetooth");
    a.stop().await;
    a.start_with(&[&b, &c], &[], true).await;
    let after = view(&a, false).await;
    assert!(row(&after, &b)["reached_ms"].as_u64().unwrap() >= reached);
    assert_eq!(row(&after, &c)["waiting"], 1);
    assert_eq!(after["lately"], json!([]));
    assert!(after["since_ms"].as_u64() > before["since_ms"].as_u64());
    a.stop().await;
    // Somebody who is no contact any more is forgotten with the next save.
    a.start_with(&[&c], &[], true).await;
    no_sign_of_life(&a, &c, 1);
    a.stop().await;
    let file = std::fs::read_to_string(a.dir.0.join("control.sock.reached.json")).unwrap();
    assert!(file.contains(&c.id.to_string()) && !file.contains(&b.id.to_string()));
    relay.stop().await;
}

#[tokio::test]
async fn a_file_that_cannot_be_read_is_replaced() {
    use std::os::unix::fs::PermissionsExt;
    let (mut a, b) = (Peer::new("A"), Peer::new("B"));
    let file = a.dir.0.join("control.sock.reached.json");
    for damage in 0..3 {
        a.start_with(&[&b], &[], true).await;
        assert!(row(&view(&a, false).await, &b).get("reached_ms").is_none());
        no_sign_of_life(&a, &b, 1);
        a.stop().await;
        a.start_with(&[&b], &[], true).await;
        assert!(row(&view(&a, false).await, &b)["reached_ms"].is_u64());
        a.stop().await;
        match damage {
            0 => std::fs::write(&file, "{").unwrap(),
            1 => std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap(),
            _ => std::fs::write(&file, vec![b' '; 70_000]).unwrap(),
        }
    }
    a.start_with(&[&b], &[], true).await;
    assert!(row(&view(&a, false).await, &b).get("reached_ms").is_none());
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocked_people_and_fixed_routes_are_not_looked_for() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    let (blocked, fixed, away) = (Peer::new("C"), Peer::new("D"), Peer::new("E"));
    b.start_with(&[], &[], true).await;
    a.start_with(&[&blocked, &fixed, &away], &[], true).await;
    link(&a, &b).await;
    a.wait_bound(1).await;
    a.node().state.contact_block(blocked.id).await.unwrap();
    let route = Request::Route {
        to: fixed.id,
        via: fixed.addr,
        expected_peer: None,
    };
    assert!(a.node().request(route).await.ok);
    let seen = view(&a, true).await;
    assert_eq!(seen["people"].as_array().unwrap().len(), 2);
    assert_eq!(row(&seen, &fixed)["path"], json!({"over": "fixed"}));
    assert_eq!(row(&seen, &away)["looking"], true);
    let gone = |v: &Value| row(v, &away).get("looking").is_none();
    watch(&a, "no path to E", gone).await;
    sleep(Duration::from_secs(1)).await;
    let failed = a.events_named("route_failed");
    let only = |e: &Value| e["details"]["destination"] == json!(away.id);
    assert!(!failed.is_empty() && failed.iter().all(only), "{failed:?}");
    a.stop().await;
    b.stop().await;
}

/// A reply of the control socket holds 32 KiB, so a long list comes in pages.
#[tokio::test]
async fn many_people_come_in_pages() {
    let people: Vec<_> = (0..120).map(|_| Peer::new("x")).collect();
    let mut a = Peer::new("A");
    a.start_with(&people.iter().collect::<Vec<_>>(), &[], true)
        .await;
    let mut seen = HashSet::new();
    let mut start = 0;
    loop {
        let request = Request::Network {
            after: None,
            contact: None,
            watching: false,
            start,
        };
        let page = a.node().request(request).await.result.unwrap();
        assert!(page.to_string().len() < 30_000);
        let rows = page["people"].as_array().unwrap();
        seen.extend(rows.iter().map(|row| row["id"].to_string()));
        match page["next_start"].as_u64() {
            Some(next) => start = next as usize,
            None => break,
        }
    }
    assert_eq!((seen.len(), start), (120, 100));
    a.stop().await;
}

#[tokio::test]
async fn network_pages_resume_after_a_removed_person_even_when_the_list_moves() {
    let mut people: Vec<_> = (0..110).map(|_| Peer::new("x")).collect();
    people.sort_by_key(|p| p.id);
    let mut a = Peer::new("A");
    a.start_with(&people.iter().collect::<Vec<_>>(), &[], true)
        .await;
    let state = &a.node().state;
    for i in [0, 105] {
        state.contact_block(people[i].id).await.unwrap();
    }
    let first = view(&a, false).await;
    assert_eq!(first["next_after"], json!(people[100].id));
    // Remove the cursor itself and another earlier row. Add one on each side.
    for i in [1, 100] {
        state.contact_block(people[i].id).await.unwrap();
    }
    for i in [0, 105] {
        state.contact_unblock(people[i].id).unwrap();
    }
    let request =
        serde_json::from_value(json!({"command":"network", "after":first["next_after"]})).unwrap();
    let second = a.node().request(request).await.result.unwrap();
    let seen: Vec<_> = [&first, &second]
        .into_iter()
        .flat_map(|page| page["people"].as_array().unwrap())
        .map(|row| row["id"].clone())
        .collect();
    assert_eq!(
        seen,
        people[1..].iter().map(|p| json!(p.id)).collect::<Vec<_>>()
    );
    assert!(second.get("next_after").is_none());
    a.stop().await;
}

/// D-56 step 2: the chat or the page of one person asks for their row only, and while it is open
/// the node looks for that person and nobody else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_person_whose_chat_is_open_is_looked_for() {
    let (mut a, b, c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
    let mut stranger = Peer::new("S");
    stranger.start_with(&[], &[], true).await;
    a.start_with(&[&b, &c], &[], true).await;
    link(&a, &stranger).await;
    a.wait_bound(1).await;
    let quiet = person(&a, &b, false).await;
    assert_eq!(quiet["people"].as_array().unwrap().len(), 1);
    assert!(row(&quiet, &b).get("looking").is_none());
    assert!(a.node().state.next_to_look_for().is_none(), "nobody looks");

    // B's chat opens. The reply is today's, with only B's row.
    let first = person(&a, &b, true).await;
    assert_eq!(first["people"].as_array().unwrap().len(), 1);
    assert_eq!(row(&first, &b)["looking"], true);
    for key in [
        "since_ms",
        "now_ms",
        "finds_paths",
        "relay",
        "passed_on",
        "lately",
    ] {
        assert!(first.get(key).is_some(), "{key}: {first}");
    }
    let gone = |v: &Value| row(v, &b).get("looking").is_none();
    chat_open(&a, &b, "no path to B", gone).await;
    for _ in 0..30 {
        assert!(gone(&person(&a, &b, true).await));
        sleep(Duration::from_millis(100)).await;
    }
    let looked = searches_for(&a, &b);
    assert!(looked >= 1);
    assert_eq!(searches_for(&a, &c), 0, "only B is looked for");

    // The chat closes. Then nobody is looked for, even when everybody is due again.
    sleep(Duration::from_secs(16)).await;
    a.node().state.view.new_neighbour();
    assert!(a.node().state.next_to_look_for().is_none());
    sleep(Duration::from_secs(4)).await;
    assert_eq!((searches_for(&a, &b), searches_for(&a, &c)), (looked, 0));
    for peer in [&mut a, &mut stranger] {
        peer.stop().await;
    }
}

/// The row of a person whose chat is open is the row of the Network screen, found by the same
/// rules. Nobody is looked for for a blocked person or somebody who is no contact.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chat_shows_the_row_of_the_network_screen_and_never_a_blocked_one() {
    let (mut a, mut b, c, d) = (
        Peer::new("A"),
        Peer::new("B"),
        Peer::new("C"),
        Peer::new("D"),
    );
    let mut relay = Peer::new("R");
    relay.start_with(&[], &[], true).await;
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b, &c], &[], true).await;
    link(&a, &relay).await;
    link(&b, &relay).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    a.node().state.contact_block(c.id).await.unwrap();
    for _ in 0..10 {
        for nobody in [&c, &d, &relay] {
            assert_eq!(person(&a, nobody, true).await["people"], json!([]));
        }
        sleep(Duration::from_millis(100)).await;
    }
    assert!(a.node().state.next_to_look_for().is_none());

    let found = |v: &Value| row(v, &b)["path"]["hops"] == json!([2, 2]);
    let chat = chat_open(&a, &b, "a path to B", found).await;
    assert_eq!(chat["people"].as_array().unwrap().len(), 1);
    let screen = view(&a, false).await;
    assert_eq!(row(&chat, &b), row(&screen, &b));
    assert_eq!(row(&chat, &b)["path"]["over"], "bluetooth");
    sleep(Duration::from_secs(4)).await; // A search for C or D would have ended by now.
    assert_eq!((searches_for(&a, &c), searches_for(&a, &d)), (0, 0));
    for peer in [&mut a, &mut b, &mut relay] {
        peer.stop().await;
    }
}

/// D-56 step 2: who of a group is in reach, by the rule of the Network screen, without looking
/// for anybody.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_is_in_reach_by_the_rule_of_the_network_screen() {
    let (mut a, mut b, c, d) = (
        Peer::new("A"),
        Peer::new("B"),
        Peer::new("C"),
        Peer::new("D"),
    );
    let mut relay = Peer::new("R");
    relay.start_with(&[], &[], true).await;
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b, &c, &d], &[], true).await;
    link(&a, &relay).await;
    link(&b, &relay).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    // D is a contact, but not in the group.
    let group = new_group(&a, &[&b, &c]).await;
    for _ in 0..5 {
        let reach = group_reach(&a, group).await;
        assert_eq!(
            (&reach["total"], &reach["in_reach"]),
            (&json!(2), &json!(0))
        );
        assert_eq!(reach["members"].as_array().unwrap().len(), 2, "{reach}");
        assert!(a.node().state.next_to_look_for().is_none(), "no search");
        sleep(Duration::from_millis(100)).await;
    }
    let unreached = json!({"id": c.id, "contact": true, "in_reach": false});
    assert_eq!(member(&group_reach(&a, group).await, &c), unreached);

    // The Network screen finds B. Now B counts, over the first link of the path.
    watch(&a, "a path to B", |v| row(v, &b)["path"].is_object()).await;
    let reach = group_reach(&a, group).await;
    let reached = json!({"id": b.id, "contact": true, "in_reach": true, "over": "bluetooth"});
    assert_eq!(member(&reach, &b), reached);
    assert_eq!(
        (&reach["total"], &reach["in_reach"]),
        (&json!(2), &json!(1))
    );
    let listed = reach.to_string();
    assert!(!listed.contains(&a.id.to_string()) && !listed.contains(&d.id.to_string()));

    // Without a sign of life for more than 10 minutes the path does not count, as on the screen.
    // (First the screen closes, so that nobody looks for B again meanwhile.)
    sleep(Duration::from_secs(16)).await;
    no_sign_of_life(&a, &b, 11);
    assert_eq!(member(&group_reach(&a, group).await, &b)["in_reach"], false);
    a.node().state.view.reached(b.id, outbox::now_ms().unwrap());
    assert_eq!(member(&group_reach(&a, group).await, &b), reached);
    // A blocked member is never in reach.
    a.node().state.contact_block(b.id).await.unwrap();
    let blocked = json!({"id": b.id, "contact": true, "in_reach": false});
    assert_eq!(member(&group_reach(&a, group).await, &b), blocked);
    // A group this node does not keep is refused.
    let unknown = a.node().request(Request::GroupReach { group: d.id }).await;
    assert_eq!(unknown.error.as_deref(), Some("unknown group"));
    for peer in [&mut a, &mut b, &mut relay] {
        peer.stop().await;
    }
}

/// A member who is no contact is reached only over the route the person set for them in this
/// group, and only while a link that is open now carries their proof of the group.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_only_member_is_in_reach_over_their_route_and_a_proven_link() {
    use super::scoped_group::{ok, secured_trio, wait_for};
    let t = secured_trio().await;
    wait_for("a proven link", &t.b, || {
        t.b.node().state.scoped_proven(t.group, t.c.id)
    })
    .await;
    let reach = group_reach(&t.b, t.group).await;
    let reached = json!({"id": t.c.id, "contact": false, "in_reach": true, "over": "fixed"});
    assert_eq!(member(&reach, &t.c), reached);
    // A is a contact of B, but B has no route to A and does not look for paths.
    let unreached = json!({"id": t.a.id, "contact": true, "in_reach": false});
    assert_eq!(member(&reach, &t.a), unreached);
    assert_eq!(
        (&reach["total"], &reach["in_reach"]),
        (&json!(2), &json!(1))
    );
    let clear = Request::GroupRouteClear {
        group: t.group,
        peer: t.c.id,
    };
    ok(&t.b, clear).await;
    let reach = group_reach(&t.b, t.group).await;
    assert_eq!(member(&reach, &t.c)["in_reach"], false);
}

/// A group that the person left still lists the others, but nobody there is reachable for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_reach_refuses_a_group_that_the_person_left() {
    use super::scoped_group::secured_trio;
    let t = secured_trio().await;
    assert_eq!(group_reach(&t.b, t.group).await["total"], 2);
    let left =
        t.b.node()
            .request(Request::GroupLeave { group: t.group })
            .await;
    assert!(left.ok, "{:?}", left.error);
    let reply =
        t.b.node()
            .request(Request::GroupReach { group: t.group })
            .await;
    assert!(!reply.ok);
    assert_eq!(reply.error.as_deref(), Some("not a member of this group"));
}

/// `group_reach` is the owner's: neither an app on the desktop socket nor one of a platform host
/// can name it.
#[test]
fn apps_cannot_ask_who_of_a_group_is_in_reach() {
    let group = Identity::generate().unwrap().id();
    let asked = json!({"command": "group_reach", "group": group});
    assert!(serde_json::from_value::<Request>(asked.clone()).is_ok());
    assert!(serde_json::from_value::<AppOperation>(asked.clone()).is_err());
    let mut with_pass = asked;
    with_pass["pass"] = json!("ab".repeat(32));
    assert!(serde_json::from_value::<AppRequest>(with_pass).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn network_view_reports_direct_wifi_over() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b], &[], true).await;
    for (node, peer) in [(&a, &b), (&b, &a)] {
        let up = Request::LinkUp {
            address: peer.addr,
            kind: DiscoveryLinkKind::DirectWifi,
            expected_peer: None,
        };
        assert!(node.node().request(up).await.ok);
    }
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    let found = watch(&a, "direct_wifi path to B", |v| {
        row(v, &b)["path"].is_object()
    })
    .await;
    assert_eq!(row(&found, &b)["path"]["over"], json!("direct_wifi"));
    assert!(row(&found, &b)["path"].get("transport").is_none());
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn network_view_group_reach_and_lately_report_direct_wifi_transport() {
    use tokio::io::AsyncWriteExt;
    use tokio::net::UnixStream;

    async fn start_adapter_peer(peer: &mut Peer, contacts: &[&Peer]) {
        let keys: Vec<PublicKey> = contacts.iter().map(|c| c.key).collect();
        let config: Config = serde_json::from_value(json!({
            "name": peer.name,
            "identity": peer.dir.0.join("identity.json"),
            "control_socket": peer.dir.0.join("control.sock"),
            "listen": peer.addr,
            "adapter_socket": peer.dir.0.join("adapter.sock"),
            "contacts": keys,
            "discovery": true,
            "forward_secrecy": false,
            "protected_links": true,
        }))
        .unwrap();
        let events = peer.events.clone();
        peer.node = Some(
            Node::start(config, Arc::new(move |v| events.lock().unwrap().push(v)))
                .await
                .unwrap(),
        );
    }

    async fn pipe_slots(
        a: &Peer,
        b: &Peer,
        kind: DiscoveryLinkKind,
        transport: Option<AdapterTransport>,
        slot_a: &str,
        slot_b: &str,
    ) -> tokio::task::JoinHandle<()> {
        let connect = async |peer: &Peer, role, slot: &str| {
            let mut stream = UnixStream::connect(peer.dir.0.join("adapter.sock"))
                .await
                .unwrap();
            let body = serde_json::to_vec(&crate::AdapterAttach {
                adapter: 1,
                role,
                kind,
                slot: slot.to_owned(),
                expected_peer: None,
                transport,
            })
            .unwrap();
            stream.write_u32(body.len() as u32).await.unwrap();
            stream.write_all(&body).await.unwrap();
            stream
        };
        let mut left = connect(a, AdapterRole::Initiator, slot_a).await;
        let mut right = connect(b, AdapterRole::Responder, slot_b).await;
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut left, &mut right).await;
        })
    }

    async fn pipe(
        a: &Peer,
        b: &Peer,
        kind: DiscoveryLinkKind,
        transport: Option<AdapterTransport>,
        slot: &str,
    ) -> tokio::task::JoinHandle<()> {
        pipe_slots(a, b, kind, transport, slot, slot).await
    }

    // Same-node Aware -> Direct handoff keeps opening/closing labels, event details, and group_reach.
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    start_adapter_peer(&mut b, &[&a]).await;
    start_adapter_peer(&mut a, &[&b]).await;
    let group = new_group(&a, &[&b]).await;
    let mut prev_opened = 0usize;
    let mut prev_closed = 0usize;
    for (transport, label, slot) in [
        (Some(AdapterTransport::WifiAware), "wifi_aware", "aware:1"),
        (Some(AdapterTransport::WifiDirect), "wifi_direct", "p2p:1"),
    ] {
        let link_task = pipe(&a, &b, DiscoveryLinkKind::DirectWifi, transport, slot).await;
        a.wait_bound(1).await;
        b.wait_bound(1).await;

        let found = watch(&a, "direct_wifi transport path to B", |v| {
            row(v, &b)["path"]["transport"] == json!(label)
                && lately(v, "link_opened").len() > prev_opened
        })
        .await;
        assert_eq!(row(&found, &b)["path"]["over"], json!("direct_wifi"));
        assert_eq!(row(&found, &b)["path"]["transport"], json!(label));
        let key = row(&found, &b)["path"]["link"].as_u64().unwrap();
        let link = &found["links"][0];
        assert_eq!(link["key"], key);
        assert_eq!(link["neighbour"], true);
        assert_eq!(link["over"], "direct_wifi");
        assert_eq!(link["transport"], label);
        let rt = a.node().state.discovery.as_ref().unwrap();
        let code = rt
            .engine
            .lock()
            .unwrap()
            .link_code(LinkId(key as u32))
            .unwrap();
        let serialized = found.to_string();
        assert!(!serialized.contains(&hex::encode(code.0)));
        assert!(!serialized.contains(slot));
        assert!(!serialized.contains(&b.addr.to_string()));
        assert!(person(&a, &b, false).await.get("links").is_none());
        let adapter_up = a.events_named("adapter_link_up");
        assert_eq!(
            adapter_up.last().unwrap()["details"]["transport"],
            json!(label)
        );
        let opened = lately(&found, "link_opened");
        assert_eq!(opened[0]["over"], json!("direct_wifi"));
        assert_eq!(opened[0]["transport"], json!(label));
        prev_opened = opened.len();

        let reach = group_reach(&a, group).await;
        let b_member = member(&reach, &b);
        assert_eq!(b_member["over"], json!("direct_wifi"));
        assert_eq!(b_member["transport"], json!(label));

        link_task.abort();
        let _ = link_task.await;
        let closed_view = until(&a, false, "link_closed keeps transport", |v| {
            lately(v, "link_closed").len() > prev_closed
        })
        .await;
        let closed = lately(&closed_view, "link_closed");
        assert_eq!(closed[0]["over"], json!("direct_wifi"));
        assert_eq!(closed[0]["transport"], json!(label));
        prev_closed = closed.len();
    }
    a.stop().await;
    b.stop().await;

    // Reused address-backed discovery link (Lan -> DirectWifi adapter on the same slot) refreshes transport.
    let (mut a, mut b) = (Peer::new("A_reused"), Peer::new("B_reused"));
    start_adapter_peer(&mut b, &[&a]).await;
    start_adapter_peer(&mut a, &[&b]).await;
    for (node, peer) in [(&a, &b), (&b, &a)] {
        let up = Request::LinkUp {
            address: peer.addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        };
        assert!(node.node().request(up).await.ok);
    }
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    let lan_view = watch(&a, "initial lan path before adapter reuses link", |v| {
        row(v, &b)["path"]["over"] == json!("lan")
    })
    .await;
    let closed_before = lately(&lan_view, "link_closed").len();

    let reused_task = pipe_slots(
        &a,
        &b,
        DiscoveryLinkKind::DirectWifi,
        Some(AdapterTransport::WifiAware),
        &b.addr.to_string(),
        &a.addr.to_string(),
    )
    .await;
    let reused_view = watch(&a, "reused discovery link reports wifi_aware", |v| {
        row(v, &b)["path"]["over"] == json!("direct_wifi")
            && row(v, &b)["path"]["transport"] == json!("wifi_aware")
    })
    .await;
    assert_eq!(row(&reused_view, &b)["path"]["over"], json!("direct_wifi"));
    assert_eq!(
        row(&reused_view, &b)["path"]["transport"],
        json!("wifi_aware")
    );
    reused_task.abort();
    let _ = reused_task.await;
    let reused_closed = until(&a, false, "reused link_closed keeps wifi_aware", |v| {
        lately(v, "link_closed").len() > closed_before
    })
    .await;
    let closed = lately(&reused_closed, "link_closed");
    assert_eq!(closed[0]["over"], json!("direct_wifi"));
    assert_eq!(closed[0]["transport"], json!("wifi_aware"));
    a.stop().await;
    b.stop().await;

    // BLE adapter link omits `transport`.
    let (mut a, mut b) = (Peer::new("A_ble"), Peer::new("B_ble"));
    start_adapter_peer(&mut b, &[&a]).await;
    start_adapter_peer(&mut a, &[&b]).await;
    let ble_task = pipe(&a, &b, DiscoveryLinkKind::Ble, None, "ble:1").await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    let ble_view = watch(&a, "ble adapter omits transport", |v| {
        row(v, &b)["path"].is_object()
    })
    .await;
    assert_eq!(row(&ble_view, &b)["path"]["over"], json!("bluetooth"));
    assert!(row(&ble_view, &b)["path"].get("transport").is_none());
    assert!(
        lately(&ble_view, "link_opened")[0]
            .get("transport")
            .is_none()
    );
    let state = &a.node().state;
    let handle = state.links.lookup_adapter("ble:1", None).unwrap().unwrap();
    let peer = state.contacts.read().unwrap()[&b.id];
    handle.context().confirm_contact(peer).unwrap();
    assert_eq!(view(&a, false).await["links"][0]["contact"], json!(b.id));
    state.contacts.write().unwrap().remove(&b.id);
    assert!(view(&a, false).await["links"][0].get("contact").is_none());
    state.contacts.write().unwrap().insert(b.id, peer);
    state.contact_block(b.id).await.unwrap();
    assert!(view(&a, false).await["links"][0].get("contact").is_none());
    ble_task.abort();
    let _ = ble_task.await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn map_folds_only_older_open_links_of_the_same_kind() {
    let mut a = Peer::new("A");
    a.start_with(&[], &[], true).await;
    let rt = a.node().state.discovery.as_ref().unwrap();
    for id in 2..=4 {
        rt.links.lock().unwrap().push(DiscoveryLinkEntry {
            id: LinkId(id),
            kind: if id == 2 {
                DiscoveryLinkKind::DirectWifi
            } else {
                DiscoveryLinkKind::Ble
            },
            transport: None,
            lan_dial: None,
            target: DiscoveryTarget::Adapter {
                slot: format!("private-{id}"),
                link_id: id.into(),
            },
        });
    }
    rt.note_same_neighbour(&[LinkId(1), LinkId(2), LinkId(3), LinkId(4)]);
    let seen = view(&a, false).await;
    assert_eq!(
        seen["links"][1],
        json!({"key":3,"neighbour":false,"over":"bluetooth"})
    );
    assert_eq!(seen["links"][2]["same"], 3);
    assert!(!seen.to_string().contains("private-"));
    a.stop().await;
}
