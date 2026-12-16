//! D-56: what a screen about the network shows, and whom the node looks for meanwhile.
use super::*;

async fn view(peer: &Peer, watching: bool) -> Value {
    let request = Request::Network { watching, start: 0 };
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

async fn link(a: &Peer, b: &Peer) {
    for (node, peer) in [(a, b), (b, a)] {
        let up = Request::LinkUp {
            address: peer.addr,
            kind: DiscoveryLinkKind::Ble,
            expected_peer: None,
        };
        assert!(node.node().request(up).await.ok);
    }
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
