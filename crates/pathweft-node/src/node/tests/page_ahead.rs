//! E-148 V5 tests: loading contacts' published pages ahead (D-152,
//! docs/names-and-visits-design.md Part V, "Loading ahead").
use super::items_store_common::{
    FakeStore, Lab, lab as start_lab, start_internet_quiet, wait_until,
};
use super::page_visits::{
    deliver, files_under, incoming_visit_rows, item_list, ok_req, outgoing_visit_rows, page_label,
    page_visit, peer_silent_flag, publish_req, publish_shared, sealed_message, shelf,
    wait_read_absent, wait_shelf, wait_until_async,
};
use super::*;
use crate::internet::{
    core_adapter::PeerRoute,
    journal::Store,
    publisher::Target,
    service::{
        InternetService, RouteSource, StaticRoutes,
        chat_relay::{Mock, settings},
    },
};
use crate::node::direct_check::{DirectNetKind, DirectNetworkFacts};
use crate::node::internet::InternetDirectAnswer;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use pathweft_core::internet::keys::{Purpose, TransportMasterSecret};
use std::collections::HashMap;

fn wifi_facts(metered: bool) -> DirectNetworkFacts {
    DirectNetworkFacts {
        kind: DirectNetKind::Wifi,
        metered,
        roaming: false,
        vpn: false,
        captive: false,
        validated: true,
        internet_chat: true,
        operator: None,
        v4: true,
        v6: false,
        network: 1,
    }
}

fn set_unmetered(peer: &Peer) {
    peer.node()
        .direct_set_network_facts(Some(wifi_facts(false)));
}

fn set_metered(peer: &Peer) {
    peer.node().direct_set_network_facts(Some(wifi_facts(true)));
}

fn clear_facts(peer: &Peer) {
    peer.node().direct_set_network_facts(None);
}

async fn start_ahead_pair(a: &str, b: &str) -> (Peer, Peer) {
    let (mut a, mut b) = (Peer::new(a), Peer::new(b));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    (a, b)
}

async fn wait_have(peer: &Peer, contact: NodeId, label: &str, version: u64) -> Value {
    wait_shelf(peer, contact, &format!("{label} v{version}"), |s| {
        s["pages"].as_array().is_some_and(|pages| {
            pages.iter().any(|page| {
                page["label"] == label && page["have"].as_u64().is_some_and(|have| have >= version)
            })
        })
    })
    .await
}

async fn wait_page_version(peer: &Peer, key: &str, label: &str, version: u64) -> Value {
    timeout(Duration::from_secs(30), async {
        loop {
            let response = peer
                .node()
                .request(Request::PageRead {
                    page_key: key.to_owned(),
                    label: label.to_owned(),
                })
                .await;
            if response.ok
                && let Some(result) = response.result.as_ref()
                && result["present"] == true
                && result["version"] == json!(version)
            {
                return result.clone();
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("page {label} version {version} never arrived"))
}

async fn assert_no_page(peer: &Peer, key: &str, label: &str) {
    let read = ok_req(
        peer,
        Request::PageRead {
            page_key: key.to_owned(),
            label: label.to_owned(),
        },
    )
    .await;
    assert_eq!(
        read["present"], false,
        "page {label} is unexpectedly here: {read}"
    );
}

async fn restart_lab_both(lab: &mut Lab) {
    lab.sa.stop().await;
    lab.sb.stop().await;
    lab.a.stop().await;
    lab.b.stop().await;
    lab.a.start_custom(vec![lab.b.key], vec![], true).await;
    lab.a.node().state.item_store_use_lab(lab.store.port);
    lab.b.start_custom(vec![lab.a.key], vec![], true).await;
    lab.b.node().state.item_store_use_lab(lab.store.port);
    let (sa, sb) = start_internet_quiet(&lab.a, &lab.b, &lab.relays, 2).await;
    lab.sa = sa;
    lab.sb = sb;
}

struct AheadGroup {
    peers: Vec<Peer>,
    store: FakeStore,
    relays: Vec<Mock>,
    services: Vec<InternetService>,
}

struct AheadPairSecret {
    secret: zeroize::Zeroizing<[u8; 32]>,
    transport: [u8; 32],
}

impl AheadGroup {
    async fn stop(mut self) {
        for service in &mut self.services {
            service.stop().await;
        }
        for peer in &mut self.peers {
            peer.stop().await;
        }
        drop(self.store);
        drop(self.relays);
    }
}

/// Visitor at index 0 and one author for each further name, over one fake store and one relay.
/// `routed_authors` says which authors have an internet route on the visitor's endpoint.
async fn start_ahead_group(
    names: &[&str],
    unmetered_authors: bool,
    routed_authors: &[bool],
) -> AheadGroup {
    let store = FakeStore::start().await;
    let mut peers: Vec<Peer> = names.iter().map(|name| Peer::new(name)).collect();
    let count = peers.len();
    assert_eq!(routed_authors.len(), count - 1);
    let mut routed = vec![true; count];
    for (offset, &on) in routed_authors.iter().enumerate() {
        routed[offset + 1] = on;
    }
    let keys: Vec<PublicKey> = peers.iter().map(|peer| peer.key).collect();
    for (i, peer) in peers.iter_mut().enumerate() {
        let contacts = if i == 0 {
            keys[1..].to_vec()
        } else {
            vec![keys[0]]
        };
        peer.start_custom(contacts, vec![], true).await;
        peer.node().state.item_store_use_lab(store.port);
        if unmetered_authors && i > 0 {
            set_unmetered(peer);
        }
    }
    let relays = vec![Mock::new().await];
    let derive = |a: &Peer, b: &Peer| {
        let (secret, transport) = TransportMasterSecret::generate()
            .derive(a.id, Purpose::Pairwise(b.id), 1)
            .unwrap();
        AheadPairSecret { secret, transport }
    };
    let mut secrets: HashMap<(usize, usize), AheadPairSecret> = HashMap::new();
    for i in 0..count {
        for j in 0..count {
            if i != j && (i == 0 || j == 0) {
                secrets.insert((i, j), derive(&peers[i], &peers[j]));
            }
        }
    }
    let mut services = Vec::new();
    for (i, peer) in peers.iter().enumerate() {
        let contacts: Vec<usize> = if i == 0 {
            (1..count).filter(|&j| routed[j]).collect()
        } else if routed[i] {
            vec![0]
        } else {
            Vec::new()
        };
        let pairs = contacts
            .iter()
            .map(|&j| {
                let own = &secrets[&(i, j)];
                let remote = &secrets[&(j, i)];
                (
                    PeerRoute {
                        receiving_secret: own.secret.clone(),
                        sender_transport_key: remote.transport,
                        sender_public_key: peers[j].key,
                    },
                    Target {
                        relays: relays.iter().map(Mock::url).collect(),
                        recipient: remote.transport,
                        signer: own.secret.clone(),
                    },
                )
            })
            .collect();
        let routes: Arc<dyn RouteSource> = Arc::new(StaticRoutes {
            version: 2,
            group_copies: false,
            delay: 0,
            pairs,
        });
        services.push(InternetService::new(
            peer.node(),
            Store::new(&peer.dir.0, *peer.id.as_bytes()),
            routes,
            crate::node::tests::internet_chat::now,
        ));
    }
    let mut config = settings(&relays, Default::default());
    config.generation = 2;
    for service in &mut services {
        service.enable(config.clone()).await.unwrap();
    }
    let routed_count = (1..count).filter(|&i| routed[i]).count() as u64;
    wait_until(
        || {
            peers[0].node().status()["hello_received"]
                .as_u64()
                .unwrap_or(0)
                >= routed_count
        },
        "visitor hellos over the internet",
    )
    .await;
    for (i, peer) in peers.iter().enumerate().skip(1) {
        if !routed[i] {
            continue;
        }
        wait_until(
            || peer.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1,
            "author hello over the internet",
        )
        .await;
    }
    for (i, peer) in peers.iter().enumerate().skip(1) {
        if !routed[i] {
            continue;
        }
        let id = queue_text(peers[0].node(), peer.id).await;
        wait_until(
            || owner_state(peers[0].node(), id) == "delivered",
            "text to an author delivered",
        )
        .await;
        let id = queue_text(peer.node(), peers[0].id).await;
        wait_until(
            || owner_state(peer.node(), id) == "delivered",
            "text from an author delivered",
        )
        .await;
    }
    AheadGroup {
        peers,
        store,
        relays,
        services,
    }
}

async fn have_count(visitor: &Peer, pages: &[(NodeId, String, u64)]) -> usize {
    let mut loaded = 0;
    for (author, label, version) in pages {
        let listed = shelf(visitor, *author).await;
        if listed["pages"].as_array().is_some_and(|list| {
            list.iter().any(|page| {
                page["label"] == label.as_str()
                    && page["have"].as_u64().is_some_and(|have| have >= *version)
            })
        }) {
            loaded += 1;
        }
    }
    loaded
}

async fn wait_loaded(visitor: &Peer, pages: &[(NodeId, String, u64)], want: usize, what: &str) {
    wait_until_async(|| async { have_count(visitor, pages).await == want }, what).await;
}

async fn advance_gap_and_wait(
    visitor: &Peer,
    pages: &[(NodeId, String, u64)],
    want: usize,
    what: &str,
) {
    wait_until(
        || {
            let (running, pending, _) = visitor.node().state.page_ahead_timer_state_for_test();
            running && pending
        },
        "gap retry timer pending",
    )
    .await;
    let (_, _, due) = visitor.node().state.page_ahead_timer_state_for_test();
    let now = visitor.node().state.page_now_ms();
    let almost = due.saturating_sub(now).saturating_sub(2_000);
    if almost > 0 {
        visitor.node().state.advance_page_clock_for_test(almost);
        tokio::task::yield_now().await;
        assert_eq!(
            have_count(visitor, pages).await,
            want - 1,
            "the next page loaded before the 30 s gap ended"
        );
    }
    visitor.node().state.advance_page_clock_for_test(5_000);
    wait_loaded(visitor, pages, want, what).await;
}

async fn wait_all_pages_have(visitor: &Peer, author: NodeId, key: &str, pages: &[(String, u64)]) {
    timeout(Duration::from_secs(60), async {
        loop {
            let response = visitor
                .node()
                .request(Request::PageShelf { contact: author })
                .await;
            if response.ok
                && let Some(result) = response.result.as_ref()
                && let Some(shelf_pages) = result["pages"].as_array()
                && pages.iter().all(|(label, version)| {
                    shelf_pages.iter().any(|page| {
                        page["label"] == label.as_str()
                            && page["have"].as_u64().is_some_and(|have| have >= *version)
                    })
                })
            {
                return;
            }
            // Keep the key parameter used so callers read the result on the visitor.
            let _ = key;
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("all pages loaded ahead");
}

// ----- publish, no tap, author stops -----

#[tokio::test(flavor = "multi_thread")]
async fn ahead_nearby_loads_without_tap_and_opens_from_own_store_author_off() {
    let (mut a, mut b) = start_ahead_pair("AHA1", "AHA2").await;
    let html = b"<p>ahead nearby page</p>";
    let published = publish_shared(&a, "menu", html).await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let header = published["header"].as_str().unwrap().to_owned();
    // No tap: the list arrives from publish and the page is loaded ahead by itself.
    let listed = wait_have(&b, a.id, "menu", version).await;
    assert!(listed.get("ask").is_none(), "ahead ask is hidden: {listed}");
    assert!(listed["pages"][0].get("ahead").is_none());
    assert!(
        b.node()
            .state
            .pages
            .is_ahead_copy(&key.parse().unwrap(), &page_label("menu"))
    );
    wait_until_async(
        || async { incoming_visit_rows(&b).await.is_empty() },
        "ahead visit row removed after storage",
    )
    .await;
    assert_eq!(item_list(&b, a.id).await["items"], json!([]));
    assert_eq!(item_list(&a, b.id).await["items"], json!([]));
    assert!(
        b.events_named("item_received")
            .iter()
            .all(|event| event["details"]["kind"] != "page"),
        "a visit must not emit item_received"
    );
    // The author goes off; the visitor opens the page from its own store.
    a.stop().await;
    let opened = ok_req(
        &b,
        Request::PageRead {
            page_key: key.clone(),
            label: "menu".into(),
        },
    )
    .await;
    assert_eq!(opened["present"], true);
    assert_eq!(opened["version"], version);
    assert_eq!(opened["html"], B64.encode(html));
    assert_eq!(opened["header"], header);
    assert!(
        !b.node()
            .state
            .pages
            .is_ahead_copy(&key.parse().unwrap(), &page_label("menu")),
        "one user open turns it into an ordinary visit copy"
    );
    assert!(
        b.node()
            .state
            .pages
            .is_visit(&key.parse().unwrap(), &page_label("menu"))
    );
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ahead_over_fake_store_both_unmetered_loads_after_visitor_writes() {
    let lab = start_lab(("AHB1", "AHB2")).await;
    set_unmetered(&lab.a);
    set_unmetered(&lab.b);
    let html = b"<p>ahead store page</p>";
    let published = publish_shared(&lab.a, "menu", html).await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let header = published["header"].as_str().unwrap().to_owned();
    // No tap on the page: the visitor writes to the author and receives the list.
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message to the author delivered",
    )
    .await;
    wait_shelf(&lab.b, lab.a.id, "list after writing", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    // The ahead ask follows over the internet and the page arrives from the store.
    let listed = wait_have(&lab.b, lab.a.id, "menu", version).await;
    assert_eq!(listed["ask"], Value::Null);
    assert!(
        lab.b
            .node()
            .state
            .pages
            .is_ahead_copy(&key.parse().unwrap(), &page_label("menu"))
    );
    let read = ok_req(
        &lab.b,
        Request::PageRead {
            page_key: key.clone(),
            label: "menu".into(),
        },
    )
    .await;
    assert_eq!(read["version"], version);
    assert_eq!(read["html"], B64.encode(html));
    assert_eq!(read["header"], header);
    wait_until_async(
        || async {
            incoming_visit_rows(&lab.b).await.is_empty()
                && outgoing_visit_rows(&lab.a).await.iter().all(|row| {
                    row.recipient != lab.b.id
                        || !matches!(
                            row.state,
                            crate::items::OutgoingState::Waiting
                                | crate::items::OutgoingState::Sending
                        )
                })
        },
        "ahead transfer finished on both sides",
    )
    .await;
    assert_eq!(item_list(&lab.b, lab.a.id).await["items"], json!([]));
    assert_eq!(item_list(&lab.a, lab.b.id).await["items"], json!([]));
    assert!(
        lab.b
            .events_named("item_received")
            .iter()
            .all(|event| event["details"]["kind"] != "page")
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ahead_upload_checks_author_wifi_right_before_put_and_drops_the_item() {
    let lab = start_lab(("AHQ1", "AHQ2")).await;
    set_unmetered(&lab.a);
    set_unmetered(&lab.b);
    let (arrived, release) = lab.a.node().state.item_store_pause_before_put();
    let published = publish_shared(&lab.a, "menu", b"<p>author mobile upload</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    // No tap: the visitor writes to the author and receives the list, then asks ahead.
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message to the author delivered",
    )
    .await;
    wait_shelf(&lab.b, lab.a.id, "list after writing", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    timeout(Duration::from_secs(20), arrived.notified())
        .await
        .expect("author ahead upload reached the PUT pause");
    let row = timeout(Duration::from_secs(20), async {
        loop {
            if let Some(row) = outgoing_visit_rows(&lab.a)
                .await
                .into_iter()
                .find(|row| row.recipient == lab.b.id)
            {
                return row;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("author ahead visit row");
    assert!(
        row.ahead,
        "visit item created for an ahead ask is marked ahead"
    );
    let store_ref = row.store.expect("saved stored-copy place before PUT");
    let logical = row.logical_id;
    // The author moves to mobile data before the upload starts: the item goes.
    set_metered(&lab.a);
    release.notify_one();
    wait_until_async(
        || async {
            outgoing_visit_rows(&lab.a)
                .await
                .iter()
                .all(|row| row.recipient != lab.b.id)
        },
        "ahead item dropped instead of uploaded on mobile data",
    )
    .await;
    assert_eq!(
        lab.store.puts(),
        0,
        "ahead item was uploaded on metered Wi-Fi"
    );
    let items_dir = lab.a.dir.0.join("control.sock.items");
    assert!(!items_dir.join(format!("{logical}.final")).exists());
    wait_until(
        || lab.store.deletes().contains(&store_ref.object_id),
        "dropped ahead item queues its stored copy for deletion",
    )
    .await;
    assert_no_page(&lab.b, &key, "menu").await;
    assert!(version > 0);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ahead_offer_stored_copy_waits_for_visitor_wifi_and_a_tap_makes_it_ordinary() {
    let lab = start_lab(("AHQ3", "AHQ4")).await;
    set_unmetered(&lab.a);
    set_unmetered(&lab.b);
    let hold = lab.store.hold_next_put();
    let html = b"<p>visitor mobile fetch</p>";
    let published = publish_shared(&lab.a, "menu", html).await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message to the author delivered",
    )
    .await;
    wait_shelf(&lab.b, lab.a.id, "list after writing", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    wait_until(|| lab.store.puts() >= 1, "author ahead upload held").await;
    wait_until_async(
        || async {
            outgoing_visit_rows(&lab.a)
                .await
                .iter()
                .any(|row| row.recipient == lab.b.id && row.ahead)
        },
        "author ahead visit row",
    )
    .await;
    // The visitor moves to mobile data while the author uploads.
    set_metered(&lab.b);
    hold.add_permits(1);
    wait_until_async(
        || async {
            incoming_visit_rows(&lab.b)
                .await
                .iter()
                .any(|row| row.sender == lab.a.id && row.store.is_some())
        },
        "ahead offer with a stored place",
    )
    .await;
    // The stored copy is not fetched on mobile data.
    let fetched = timeout(Duration::from_millis(800), async {
        loop {
            if lab.store.gets() > 0 {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        fetched.is_err(),
        "visitor fetched the ahead stored copy on metered data"
    );
    assert_no_page(&lab.b, &key, "menu").await;
    // A tap on the same page makes the ask ordinary: the author clears ahead on its running
    // row and the visitor fetches the stored copy even while metered.
    let tap = page_visit(&lab.b, lab.a.id, Some("menu")).await;
    assert_eq!(tap["sent"], "internet");
    wait_until_async(
        || async {
            outgoing_visit_rows(&lab.a)
                .await
                .iter()
                .all(|row| row.recipient != lab.b.id || !row.ahead)
        },
        "author clears ahead on an ordinary ask for the same page",
    )
    .await;
    let read = wait_page_version(&lab.b, &key, "menu", version).await;
    assert_eq!(read["html"], B64.encode(html));
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ahead_only_the_list_if_either_phone_is_metered_or_unknown() {
    // Author metered: the visitor's ahead ask is answered with claim and list only.
    let lab = start_lab(("AHC1", "AHC2")).await;
    set_unmetered(&lab.b);
    set_metered(&lab.a);
    let published = publish_shared(&lab.a, "menu", b"<p>author metered</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let list_ask = page_visit(&lab.b, lab.a.id, None).await;
    assert_eq!(list_ask["sent"], "internet");
    let listed = wait_shelf(&lab.b, lab.a.id, "first list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    let heard0 = listed["heard_ms"].as_u64().unwrap();
    // The ahead ask gets a list answer (heard_ms rises) but no page follows.
    let answered = wait_shelf(&lab.b, lab.a.id, "ahead list answer", |s| {
        s["heard_ms"].as_u64().is_some_and(|heard| heard > heard0)
    })
    .await;
    assert_eq!(answered["pages"][0]["have"], 0);
    assert!(answered.get("ask").is_none());
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_no_page(&lab.b, &key, "menu").await;
    assert!(outgoing_visit_rows(&lab.a).await.is_empty());
    assert!(
        !lab.b
            .node()
            .state
            .pages
            .is_ahead_copy(&key.parse().unwrap(), &page_label("menu"))
    );
    lab.stop().await;

    // Visitor metered or unknown: no ahead ask goes out; only the list is there.
    let lab = start_lab(("AHC3", "AHC4")).await;
    set_unmetered(&lab.a);
    set_metered(&lab.b);
    let published = publish_shared(&lab.a, "menu", b"<p>visitor metered</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let list_ask = page_visit(&lab.b, lab.a.id, None).await;
    assert_eq!(list_ask["sent"], "internet");
    let listed = wait_shelf(&lab.b, lab.a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    let heard0 = listed["heard_ms"].as_u64().unwrap();
    // Trigger one more pass with an author message and let it finish.
    deliver(&lab.a, &lab.b, Inner::SessionAck {}).await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_eq!(
        shelf(&lab.b, lab.a.id).await["heard_ms"].as_u64(),
        Some(heard0)
    );
    assert_no_page(&lab.b, &key, "menu").await;
    assert!(outgoing_visit_rows(&lab.a).await.is_empty());
    // Unknown facts count as not unmetered too.
    clear_facts(&lab.b);
    deliver(&lab.a, &lab.b, Inner::SessionAck {}).await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_eq!(
        shelf(&lab.b, lab.a.id).await["heard_ms"].as_u64(),
        Some(heard0)
    );
    assert_no_page(&lab.b, &key, "menu").await;
    assert!(outgoing_visit_rows(&lab.a).await.is_empty());
    // Positive control: once the visitor is on unmetered Wi-Fi the page loads.
    set_unmetered(&lab.b);
    let listed = wait_have(&lab.b, lab.a.id, "menu", version).await;
    assert_eq!(listed["pages"][0]["have"], version);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn coming_onto_unmetered_wifi_starts_loading_without_another_message() {
    let lab = start_lab(("AHD1", "AHD2")).await;
    set_unmetered(&lab.a);
    // The visitor's facts are unknown at first.
    let published = publish_shared(&lab.a, "menu", b"<p>wifi arrives</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message delivered",
    )
    .await;
    let listed = wait_shelf(&lab.b, lab.a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    let heard0 = listed["heard_ms"].as_u64().unwrap();
    deliver(&lab.a, &lab.b, Inner::SessionAck {}).await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_eq!(
        shelf(&lab.b, lab.a.id).await["heard_ms"].as_u64(),
        Some(heard0)
    );
    assert_no_page(&lab.b, &key, "menu").await;
    // No new message or tap: the phone comes onto unmetered Wi-Fi and loading starts.
    set_unmetered(&lab.b);
    let listed = wait_have(&lab.b, lab.a.id, "menu", version).await;
    assert_eq!(listed["pages"][0]["have"], version);
    assert!(listed.get("ask").is_none());
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn page_network_owner_command_reports_unmetered_wifi_without_direct_facts() {
    // Older phones send no direct-check facts; the small owner command carries `unmetered`
    // instead, and the phone coming onto such Wi-Fi starts loading ahead.
    let lab = start_lab(("AHP1", "AHP2")).await;
    let published = publish_shared(&lab.a, "menu", b"<p>old phone wifi</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message delivered",
    )
    .await;
    let listed = wait_shelf(&lab.b, lab.a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    let heard0 = listed["heard_ms"].as_u64().unwrap();
    deliver(&lab.a, &lab.b, Inner::SessionAck {}).await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_no_page(&lab.b, &key, "menu").await;
    let asked = ok_req(&lab.a, Request::PageNetwork { unmetered: true }).await;
    assert_eq!(asked["unmetered"], true);
    assert_eq!(
        shelf(&lab.b, lab.a.id).await["heard_ms"].as_u64(),
        Some(heard0),
        "the author's report alone starts no ask"
    );
    let reported = ok_req(&lab.b, Request::PageNetwork { unmetered: true }).await;
    assert_eq!(reported["unmetered"], true);
    let listed = wait_have(&lab.b, lab.a.id, "menu", version).await;
    assert_eq!(listed["pages"][0]["have"], version);
    // Reporting metered Wi-Fi again clears it.
    let off = ok_req(&lab.b, Request::PageNetwork { unmetered: false }).await;
    assert_eq!(off["unmetered"], false);
    lab.stop().await;
}

// ----- loop, tries, taps -----

#[tokio::test(flavor = "multi_thread")]
async fn ahead_loop_list_ask_list_ends_and_survives_restart_on_both_sides() {
    let mut lab = start_lab(("AHE1", "AHE2")).await;
    set_unmetered(&lab.b);
    set_metered(&lab.a);
    let published = publish_shared(&lab.a, "menu", b"<p>no loop</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let ask = page_visit(&lab.b, lab.a.id, None).await;
    assert_eq!(ask["sent"], "internet");
    let listed = wait_shelf(&lab.b, lab.a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    let heard0 = listed["heard_ms"].as_u64().unwrap();
    let answered = wait_shelf(&lab.b, lab.a.id, "ahead ask gets the list", |s| {
        s["heard_ms"].as_u64().is_some_and(|heard| heard > heard0)
    })
    .await;
    let heard1 = answered["heard_ms"].as_u64().unwrap();
    // The loop list -> ask -> list ends: no immediate second ask for the same version.
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_eq!(
        shelf(&lab.b, lab.a.id).await["heard_ms"].as_u64(),
        Some(heard1)
    );
    assert_eq!(
        lab.b
            .node()
            .state
            .pages
            .ahead_try_count(lab.a.id, &page_label("menu")),
        1
    );
    assert_no_page(&lab.b, &key, "menu").await;
    assert!(outgoing_visit_rows(&lab.a).await.is_empty());
    // Restart both sides: the persisted answered ask and try keep the loop ended.
    restart_lab_both(&mut lab).await;
    set_unmetered(&lab.b);
    set_metered(&lab.a);
    lab.b.node().state.page_ahead_idle_for_test().await;
    let before = shelf(&lab.b, lab.a.id).await["heard_ms"].as_u64().unwrap();
    deliver(&lab.a, &lab.b, Inner::SessionAck {}).await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_eq!(
        shelf(&lab.b, lab.a.id).await["heard_ms"].as_u64(),
        Some(before)
    );
    assert_eq!(
        lab.b
            .node()
            .state
            .pages
            .ahead_try_count(lab.a.id, &page_label("menu")),
        1
    );
    assert_no_page(&lab.b, &key, "menu").await;
    assert!(outgoing_visit_rows(&lab.a).await.is_empty());
    lab.stop().await;
}

fn hostile_list(
    signer: &pathweft_core::SigningKey,
    contact: NodeId,
    page_version: u64,
    shelf_version: u64,
    now: u64,
) -> (pathweft_core::PageClaim, pathweft_core::PageShelf) {
    let html = b"<p>x</p>";
    let header = pathweft_core::PageHeader::sign(
        signer,
        &page_label("menu"),
        page_version,
        now,
        0,
        false,
        "T",
        "",
        html.len() as u32,
        pathweft_core::page::page_content_hash(html),
    )
    .unwrap();
    let shelf =
        pathweft_core::PageShelf::from_headers(shelf_version, std::slice::from_ref(&header));
    let claim = pathweft_core::PageClaim::sign(signer, contact);
    (claim, shelf)
}

async fn deliver_claim_list(
    from: &Peer,
    to: &Peer,
    claim: &pathweft_core::PageClaim,
    shelf: pathweft_core::PageShelf,
) {
    let packet = sealed_message(
        from,
        to,
        Inner::PageClaim {
            page_key: claim.page_key,
            identity: claim.identity,
            signature: claim.signature,
            shelf,
        },
    )
    .await;
    let _ = to.node().state.received(packet).await;
}

fn secure_sent(peer: &Peer) -> u64 {
    peer.node()
        .state
        .counters
        .secure_sent
        .load(std::sync::atomic::Ordering::Relaxed)
}

async fn wait_secure_sent_above(peer: &Peer, before: u64, what: &str) {
    timeout(Duration::from_secs(10), async {
        loop {
            if secure_sent(peer) > before {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("ahead ask not sent: {what}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_raising_list_version_is_capped_at_twelve_nearby_and_other_contacts_load() {
    let (mut hostile, mut visitor, mut other, mut extra) = (
        Peer::new("HSTA"),
        Peer::new("HSTB"),
        Peer::new("HSTC"),
        Peer::new("HSTD"),
    );
    hostile.start_direct(&[&visitor], true).await;
    visitor
        .start_direct(&[&hostile, &other, &extra], true)
        .await;
    other.start_direct(&[&visitor], true).await;
    extra.start_direct(&[&visitor], true).await;
    ok_req(
        &hostile,
        Request::ContactBlock {
            contact: visitor.id,
        },
    )
    .await;
    let signer = pathweft_core::SigningKey::from_seed([0x81; 32]).unwrap();
    let now = outbox::now_ms().unwrap();
    for step in 1..=13u64 {
        let (claim, shelf) = hostile_list(&signer, hostile.id, step, 1000 + step, now + step);
        let before = secure_sent(&visitor);
        deliver_claim_list(&hostile, &visitor, &claim, shelf).await;
        if step <= 12 {
            wait_secure_sent_above(&visitor, before, "nearby").await;
            visitor.node().state.page_ahead_idle_for_test().await;
        } else {
            visitor.node().state.page_ahead_idle_for_test().await;
            sleep(Duration::from_millis(150)).await;
            assert_eq!(
                secure_sent(&visitor),
                before,
                "the 13th ahead ask in an hour was sent"
            );
        }
    }
    // A restart must not hand out a new dozen at once.
    visitor.stop().await;
    visitor
        .start_direct(&[&hostile, &other, &extra], true)
        .await;
    let (claim, shelf) = hostile_list(&signer, hostile.id, 14, 1014, now + 14);
    let before = secure_sent(&visitor);
    deliver_claim_list(&hostile, &visitor, &claim, shelf).await;
    visitor.node().state.page_ahead_idle_for_test().await;
    sleep(Duration::from_millis(150)).await;
    assert_eq!(
        secure_sent(&visitor),
        before,
        "a restart handed out more ahead asks in the same hour"
    );
    // Another contact still gets its turn.
    let published = publish_shared(&other, "menu", b"<p>other turn</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let read = wait_page_version(&visitor, &key, "menu", version).await;
    assert_eq!(read["html"], B64.encode(b"<p>other turn</p>"));
    hostile.stop().await;
    visitor.stop().await;
    other.stop().await;
    extra.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_raising_list_version_is_capped_at_twelve_over_the_fake_store() {
    let mut lab = start_lab(("HSS1", "HSS2")).await;
    set_unmetered(&lab.b);
    // The hostile contact's own chat is silent: its internet worker is off, so it never
    // answers the visitor's asks, while the test still speaks for it with signed claims.
    lab.sa.stop().await;
    let signer = pathweft_core::SigningKey::from_seed([0x82; 32]).unwrap();
    let now = outbox::now_ms().unwrap();
    for step in 1..=13u64 {
        if step > 1 {
            lab.b.node().state.advance_page_clock_for_test(30_000);
        }
        let (claim, shelf) = hostile_list(&signer, lab.a.id, step, 2000 + step, now + step);
        let before = secure_sent(&lab.b);
        deliver_claim_list(&lab.a, &lab.b, &claim, shelf).await;
        if step == 1 {
            wait_shelf(&lab.b, lab.a.id, "hostile list recorded", |s| {
                s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
            })
            .await;
            assert!(lab.b.node().state.page_on_unmetered_wifi());
            assert!(lab.b.node().state.internet_direct_room(lab.a.id));
        }
        if step <= 12 {
            wait_secure_sent_above(&lab.b, before, &format!("step {step}")).await;
            lab.b.node().state.page_ahead_idle_for_test().await;
            let now_s = outbox::now_ms().unwrap() / 1000;
            wait_until(
                || lab.b.node().state.internet_sends(now_s).is_empty(),
                "internet ask written",
            )
            .await;
        } else {
            lab.b.node().state.page_ahead_idle_for_test().await;
            sleep(Duration::from_millis(150)).await;
            assert_eq!(
                secure_sent(&lab.b),
                before,
                "the 13th ahead ask over the internet in an hour was sent"
            );
        }
    }
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ahead_three_tries_at_least_six_hours_apart() {
    let lab = start_lab(("AHF1", "AHF2")).await;
    set_unmetered(&lab.b);
    set_metered(&lab.a);
    let published = publish_shared(&lab.a, "menu", b"<p>three tries</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let ask = page_visit(&lab.b, lab.a.id, None).await;
    assert_eq!(ask["sent"], "internet");
    let listed = wait_shelf(&lab.b, lab.a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    let heard0 = listed["heard_ms"].as_u64().unwrap();
    let first = wait_shelf(&lab.b, lab.a.id, "first ahead try", |s| {
        s["heard_ms"].as_u64().is_some_and(|heard| heard > heard0)
    })
    .await;
    let mut last_heard = first["heard_ms"].as_u64().unwrap();
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_eq!(
        lab.b
            .node()
            .state
            .pages
            .ahead_try_count(lab.a.id, &page_label("menu")),
        1
    );
    let gap = 6 * 60 * 60 * 1000u64;
    // One minute before six hours: no retry.
    lab.b.node().state.advance_page_clock_for_test(gap - 60_000);
    deliver(&lab.a, &lab.b, Inner::SessionAck {}).await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_eq!(
        shelf(&lab.b, lab.a.id).await["heard_ms"].as_u64(),
        Some(last_heard)
    );
    // At six hours: the second try.
    lab.b.node().state.advance_page_clock_for_test(60_000);
    deliver(&lab.a, &lab.b, Inner::SessionAck {}).await;
    let second = wait_shelf(&lab.b, lab.a.id, "second ahead try", |s| {
        s["heard_ms"]
            .as_u64()
            .is_some_and(|heard| heard > last_heard)
    })
    .await;
    last_heard = second["heard_ms"].as_u64().unwrap();
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_eq!(
        lab.b
            .node()
            .state
            .pages
            .ahead_try_count(lab.a.id, &page_label("menu")),
        2
    );
    // Six hours later: the third try.
    lab.b.node().state.advance_page_clock_for_test(gap);
    deliver(&lab.a, &lab.b, Inner::SessionAck {}).await;
    let third = wait_shelf(&lab.b, lab.a.id, "third ahead try", |s| {
        s["heard_ms"]
            .as_u64()
            .is_some_and(|heard| heard > last_heard)
    })
    .await;
    last_heard = third["heard_ms"].as_u64().unwrap();
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_eq!(
        lab.b
            .node()
            .state
            .pages
            .ahead_try_count(lab.a.id, &page_label("menu")),
        3
    );
    // Six hours later again: at most three tries for this version.
    lab.b.node().state.advance_page_clock_for_test(gap);
    deliver(&lab.a, &lab.b, Inner::SessionAck {}).await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_eq!(
        shelf(&lab.b, lab.a.id).await["heard_ms"].as_u64(),
        Some(last_heard)
    );
    assert_eq!(
        lab.b
            .node()
            .state
            .pages
            .ahead_try_count(lab.a.id, &page_label("menu")),
        3
    );
    assert_no_page(&lab.b, &key, "menu").await;
    assert!(outgoing_visit_rows(&lab.a).await.is_empty());
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn withdrawn_open_ask_before_store_leaves_no_visit_row_key_or_file() {
    let lab = start_lab(("WDA1", "WDA2")).await;
    let published = publish_shared(&lab.a, "menu", b"<p>late page</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let ask = page_visit(&lab.b, lab.a.id, None).await;
    assert_eq!(ask["sent"], "internet");
    wait_shelf(&lab.b, lab.a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    let hold = lab.store.hold_next_get();
    let tap = page_visit(&lab.b, lab.a.id, Some("menu")).await;
    assert_eq!(tap["sent"], "internet");
    let wire = timeout(Duration::from_secs(10), async {
        loop {
            if let Some(row) = incoming_visit_rows(&lab.b)
                .await
                .into_iter()
                .find(|row| row.state.is_incomplete())
            {
                return row.item_id;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("visit row starts over the store");
    // The ask runs out while the bytes are still on their way.
    lab.b
        .node()
        .state
        .advance_page_clock_for_test(7 * 24 * 60 * 60 * 1000 + 1000);
    hold.add_permits(1);
    wait_until_async(
        || async { incoming_visit_rows(&lab.b).await.is_empty() },
        "visit row removed after the ask ended",
    )
    .await;
    let read = ok_req(
        &lab.b,
        Request::PageRead {
            page_key: key.clone(),
            label: "menu".into(),
        },
    )
    .await;
    assert_eq!(read["present"], false, "page stored after its ask ended");
    assert!(
        lab.b.node().state.item_keys.get(&wire).is_none(),
        "visit offer key stayed"
    );
    let items_dir = lab.b.dir.0.join("control.sock.items");
    assert!(!items_dir.join(format!("{wire}.part")).exists());
    assert!(!items_dir.join(format!("{wire}.final")).exists());
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tap_on_the_same_page_turns_the_ahead_ask_into_ordinary_and_page_arrives() {
    let lab = start_lab(("AHG1", "AHG2")).await;
    set_unmetered(&lab.b);
    set_metered(&lab.a);
    let html = b"<p>tapped same page</p>";
    let published = publish_shared(&lab.a, "menu", html).await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let ask = page_visit(&lab.b, lab.a.id, None).await;
    assert_eq!(ask["sent"], "internet");
    let listed = wait_shelf(&lab.b, lab.a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    let heard0 = listed["heard_ms"].as_u64().unwrap();
    wait_shelf(&lab.b, lab.a.id, "ahead ask list only", |s| {
        s["heard_ms"].as_u64().is_some_and(|heard| heard > heard0)
    })
    .await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_no_page(&lab.b, &key, "menu").await;
    // Tap on the same page: the ahead ask becomes an ordinary one; the page follows
    // even though the author is metered (the ahead-only rule no longer applies).
    let tap = page_visit(&lab.b, lab.a.id, Some("menu")).await;
    assert_eq!(tap["sent"], "internet");
    let read = wait_page_version(&lab.b, &key, "menu", version).await;
    assert_eq!(read["html"], B64.encode(html));
    wait_shelf(&lab.b, lab.a.id, "tap done", |s| {
        s.get("ask").is_none()
            && s["pages"].as_array().is_some_and(|pages| {
                pages
                    .iter()
                    .any(|page| page["label"] == "menu" && page["have"] == version)
            })
    })
    .await;
    assert!(
        !lab.b
            .node()
            .state
            .pages
            .is_ahead_copy(&key.parse().unwrap(), &page_label("menu")),
        "the tapped copy is an ordinary visit copy"
    );
    assert!(
        lab.b
            .node()
            .state
            .pages
            .is_visit(&key.parse().unwrap(), &page_label("menu"))
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tap_on_another_page_replaces_the_ahead_ask_and_only_that_page_arrives() {
    let lab = start_lab(("AHH1", "AHH2")).await;
    set_unmetered(&lab.b);
    set_metered(&lab.a);
    let one = publish_shared(&lab.a, "one", b"<p>first page</p>").await;
    let two = publish_shared(&lab.a, "two", b"<p>second page</p>").await;
    let key = one["page_key"].as_str().unwrap().to_owned();
    let v_one = one["version"].as_u64().unwrap();
    let v_two = two["version"].as_u64().unwrap();
    let ask = page_visit(&lab.b, lab.a.id, None).await;
    assert_eq!(ask["sent"], "internet");
    let listed = wait_shelf(&lab.b, lab.a.id, "both listed", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 2)
    })
    .await;
    let heard0 = listed["heard_ms"].as_u64().unwrap();
    // Newest ("two") is sought ahead, answered with the list only.
    wait_shelf(&lab.b, lab.a.id, "ahead ask list only", |s| {
        s["heard_ms"].as_u64().is_some_and(|heard| heard > heard0)
    })
    .await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_no_page(&lab.b, &key, "two").await;
    // Tap another page ("one"): it replaces the ahead ask and arrives.
    let tap = page_visit(&lab.b, lab.a.id, Some("one")).await;
    assert_eq!(tap["sent"], "internet");
    let read = wait_page_version(&lab.b, &key, "one", v_one).await;
    assert_eq!(read["html"], B64.encode(b"<p>first page</p>"));
    wait_shelf(&lab.b, lab.a.id, "one here two not", |s| {
        s["pages"].as_array().is_some_and(|pages| {
            pages
                .iter()
                .any(|page| page["label"] == "one" && page["have"] == v_one)
                && pages
                    .iter()
                    .any(|page| page["label"] == "two" && page["have"] == 0)
        })
    })
    .await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_no_page(&lab.b, &key, "two").await;
    let rows = outgoing_visit_rows(&lab.a).await;
    assert!(
        rows.iter().all(|row| row
            .meta
            .page()
            .is_none_or(|meta| meta.label != page_label("two"))),
        "ahead page for the other page never started: {rows:?}"
    );
    let _ = (v_two,);
    lab.stop().await;
}

// ----- several pages, limits -----

#[tokio::test(flavor = "multi_thread")]
async fn ahead_eight_pages_arrive_one_after_another() {
    let mut author = Peer::new("AHI1");
    let mut visitor = Peer::new("AHI2");
    author.start_direct(&[], true).await;
    let mut pages: Vec<(String, String, u64, String, String)> = Vec::new();
    for i in 0..8u64 {
        let label = format!("p{i}");
        let html = format!("<p>ahead page number {i}</p>");
        let published = publish_shared(&author, &label, html.as_bytes()).await;
        pages.push((
            label,
            published["page_key"].as_str().unwrap().to_owned(),
            published["version"].as_u64().unwrap(),
            html,
            published["header"].as_str().unwrap().to_owned(),
        ));
    }
    let key = pages[0].1.clone();
    author.stop().await;
    author.start_direct(&[&visitor], true).await;
    visitor.start_direct(&[&author], true).await;
    let ask = page_visit(&visitor, author.id, None).await;
    assert_eq!(ask["sent"], "nearby");
    wait_shelf(&visitor, author.id, "eight listed", |s| {
        s["pages"].as_array().is_some_and(|list| list.len() == 8)
    })
    .await;
    let check: Vec<(String, u64)> = pages
        .iter()
        .map(|(label, _, version, _, _)| (label.clone(), *version))
        .collect();
    wait_all_pages_have(&visitor, author.id, &key, &check).await;
    for (label, page_key, version, html, header) in &pages {
        let read = ok_req(
            &visitor,
            Request::PageRead {
                page_key: page_key.clone(),
                label: label.clone(),
            },
        )
        .await;
        assert_eq!(read["present"], true, "{label}");
        assert_eq!(read["version"], *version, "{label}");
        assert_eq!(read["html"], B64.encode(html.as_bytes()), "{label}");
        assert_eq!(read["header"], *header, "{label}");
    }
    wait_shelf(&visitor, author.id, "all asks done", |s| {
        s.get("ask").is_none()
    })
    .await;
    assert_eq!(item_list(&visitor, author.id).await["items"], json!([]));
    assert!(
        visitor
            .events_named("item_received")
            .iter()
            .all(|event| event["details"]["kind"] != "page")
    );
    author.stop().await;
    visitor.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn author_with_eight_running_items_answers_ahead_ask_with_only_the_list() {
    let mut author = Peer::new("AHJ1");
    author.start_direct(&[], true).await;
    let published = publish_shared(&author, "menu", b"<p>eight running</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let _version = published["version"].as_u64().unwrap();
    author.stop().await;
    let mut visitors: Vec<Peer> = (0..9)
        .map(|i| Peer::new(&format!("AHJ{}", i + 2)))
        .collect();
    let refs: Vec<&Peer> = visitors.iter().collect();
    author.start_direct(&refs, true).await;
    for visitor in visitors.iter_mut() {
        visitor.start_direct(&[&author], true).await;
    }
    // The first eight visitors blocked the page key, so their offers are dropped and the
    // eight visit rows stay running without progress.
    for visitor in visitors.iter().take(8) {
        ok_req(
            visitor,
            Request::PageBlock {
                page_key: key.clone(),
            },
        )
        .await;
    }
    for (i, visitor) in visitors.iter().take(8).enumerate() {
        deliver(
            visitor,
            &author,
            Inner::PageAsk {
                label: Some(page_label("menu")),
                have: Some(0),
                ahead: false,
            },
        )
        .await;
        wait_until_async(
            || async { outgoing_visit_rows(&author).await.len() == i + 1 },
            "visit item row created",
        )
        .await;
    }
    // The ninth visitor asks for the list, then loads the page ahead. Pause the automatic
    // pass to read the list first, then trigger it with a real sealed message from the
    // author (no race between the two list answers).
    let ninth = &visitors[8];
    ninth.node().state.set_page_ahead_for_test(false);
    let list_ask = page_visit(ninth, author.id, None).await;
    assert_eq!(list_ask["sent"], "nearby");
    let listed = wait_shelf(ninth, author.id, "ninth list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    let heard0 = listed["heard_ms"].as_u64().unwrap();
    ninth.node().state.set_page_ahead_for_test(true);
    deliver(&author, ninth, Inner::SessionAck {}).await;
    let answered = wait_shelf(ninth, author.id, "ahead ask answered with list only", |s| {
        s["heard_ms"].as_u64().is_some_and(|heard| heard > heard0)
    })
    .await;
    assert_eq!(answered["pages"][0]["have"], 0);
    assert!(answered.get("ask").is_none());
    ninth.node().state.page_ahead_idle_for_test().await;
    let rows = outgoing_visit_rows(&author).await;
    assert_eq!(rows.len(), 8, "no ninth row: {rows:?}");
    assert!(
        rows.iter()
            .all(|row| !row.dropped && row.recipient != ninth.id),
        "an ahead item never pushes out another visit item: {rows:?}"
    );
    assert_no_page(ninth, &key, "menu").await;
    author.stop().await;
    for visitor in visitors.iter_mut() {
        visitor.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ninth_ahead_page_in_an_hour_gets_the_list_and_loading_continues_after() {
    let mut author = Peer::new("AHK1");
    let mut visitor = Peer::new("AHK2");
    author.start_direct(&[], true).await;
    let mut pages: Vec<(String, u64)> = Vec::new();
    let mut key = String::new();
    for i in 0..8u64 {
        let label = format!("p{i}");
        let published = publish_shared(&author, &label, format!("<p>v1 {i}</p>").as_bytes()).await;
        if i == 0 {
            key = published["page_key"].as_str().unwrap().to_owned();
        }
        pages.push((label, published["version"].as_u64().unwrap()));
    }
    let v0 = pages[0].1;
    author.stop().await;
    author.start_direct(&[&visitor], true).await;
    visitor.start_direct(&[&author], true).await;
    let ask = page_visit(&visitor, author.id, None).await;
    assert_eq!(ask["sent"], "nearby");
    wait_all_pages_have(&visitor, author.id, &key, &pages).await;
    wait_shelf(&visitor, author.id, "eight loaded", |s| {
        s.get("ask").is_none()
    })
    .await;
    // Pause the automatic pass only to read the list answer first; the 9th ahead ask
    // itself is still triggered by a real sealed message from the author.
    visitor.node().state.set_page_ahead_for_test(false);
    let second = ok_req(
        &author,
        publish_req(b"<p>v2 0</p>", "Title", "Aman", "p0", None),
    )
    .await;
    let v2 = second["version"].as_u64().unwrap();
    assert!(v2 > v0);
    let listed2 = wait_shelf(&visitor, author.id, "v2 on list", |s| {
        s["pages"].as_array().is_some_and(|list| {
            list.iter()
                .any(|page| page["label"] == "p0" && page["version"] == v2)
        })
    })
    .await;
    assert_eq!(listed2["pages"][0]["have"], v0);
    let heard_list = listed2["heard_ms"].as_u64().unwrap();
    visitor.node().state.set_page_ahead_for_test(true);
    deliver(&author, &visitor, Inner::SessionAck {}).await;
    // The 9th ahead page in the hour is answered with claim and list (heard rises), not
    // with silence, and no page item follows.
    let answered = wait_shelf(&visitor, author.id, "9th ahead answer is the list", |s| {
        s["heard_ms"]
            .as_u64()
            .is_some_and(|heard| heard > heard_list)
    })
    .await;
    assert!(
        answered["pages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|page| page["label"] == "p0" && page["version"] == v2 && page["have"] == v0)
    );
    visitor.node().state.page_ahead_idle_for_test().await;
    let read = ok_req(
        &visitor,
        Request::PageRead {
            page_key: key.clone(),
            label: "p0".into(),
        },
    )
    .await;
    assert_eq!(read["version"], v0, "the 9th ahead page did not arrive");
    // The visitor was not left owing an answer: after the author restarts (fresh hour
    // limits) the next version still loads ahead by itself.
    author.stop().await;
    author.start_direct(&[&visitor], true).await;
    let third = ok_req(
        &author,
        publish_req(b"<p>v3 0</p>", "Title", "Aman", "p0", None),
    )
    .await;
    let v3 = third["version"].as_u64().unwrap();
    let read = wait_page_version(&visitor, &key, "p0", v3).await;
    assert_eq!(read["html"], B64.encode(b"<p>v3 0</p>"));
    author.stop().await;
    visitor.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn twenty_sends_warning_never_comes_with_ahead_loading() {
    let mut author = Peer::new("AHL1");
    let mut visitor = Peer::new("AHL2");
    author.start_direct(&[], true).await;
    let mut pages: Vec<(String, u64)> = Vec::new();
    let mut key = String::new();
    for i in 0..8u64 {
        let label = format!("p{i}");
        let published =
            publish_shared(&author, &label, format!("<p>warn {i}</p>").as_bytes()).await;
        if i == 0 {
            key = published["page_key"].as_str().unwrap().to_owned();
        }
        pages.push((label, published["version"].as_u64().unwrap()));
    }
    author.stop().await;
    author.start_direct(&[&visitor], true).await;
    visitor.start_direct(&[&author], true).await;
    let ask = page_visit(&visitor, author.id, None).await;
    assert_eq!(ask["sent"], "nearby");
    wait_all_pages_have(&visitor, author.id, &key, &pages).await;
    assert!(visitor.events_named("peer_silent").is_empty());
    assert!(!peer_silent_flag(&visitor, author.id).await);
    // The author stops answering; many taps leave at most four unanswered asks.
    ok_req(
        &author,
        Request::ContactBlock {
            contact: visitor.id,
        },
    )
    .await;
    let mut sent = Vec::new();
    for i in 0..25 {
        let label = format!("t{i}");
        let result = page_visit(&visitor, author.id, Some(&label)).await;
        sent.push(result["sent"].as_str().unwrap().to_owned());
    }
    assert_eq!(sent.iter().filter(|sent| *sent == "nearby").count(), 4);
    assert_eq!(sent.iter().filter(|sent| *sent == "waiting").count(), 21);
    assert!(!peer_silent_flag(&visitor, author.id).await);
    assert!(visitor.events_named("peer_silent").is_empty());
    author.stop().await;
    visitor.stop().await;
}

// ----- off, take-down, block, removal; restart; privacy -----

#[tokio::test(flavor = "multi_thread")]
async fn off_list_take_down_block_and_removal_clear_ahead_copies() {
    // Off the list: the ahead copy goes; a chat copy stays.
    let (mut a, mut b) = start_ahead_pair("AHM1", "AHM2").await;
    let ahead = publish_shared(&a, "aheadonly", b"<p>ahead only</p>").await;
    let ahead_key = ahead["page_key"].as_str().unwrap().to_owned();
    let ahead_version = ahead["version"].as_u64().unwrap();
    wait_have(&b, a.id, "aheadonly", ahead_version).await;
    assert!(
        b.node()
            .state
            .pages
            .is_ahead_copy(&ahead_key.parse().unwrap(), &page_label("aheadonly"))
    );
    let chat = ok_req(
        &a,
        publish_req(b"<p>chat only</p>", "Title", "Aman", "chatpage", None),
    )
    .await;
    let chat_key = chat["page_key"].as_str().unwrap().to_owned();
    ok_req(
        &a,
        Request::PageSend {
            page_key: chat_key.clone(),
            label: "chatpage".into(),
            contact: Some(b.id),
            group: None,
        },
    )
    .await;
    wait_page_version(&b, &chat_key, "chatpage", chat["version"].as_u64().unwrap()).await;
    ok_req(
        &a,
        Request::PageShare {
            label: "aheadonly".into(),
            on: false,
        },
    )
    .await;
    wait_shelf(&b, a.id, "empty list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.is_empty())
    })
    .await;
    wait_read_absent(&b, &ahead_key, "aheadonly").await;
    assert_eq!(
        b.node()
            .state
            .pages
            .ahead_try_count(a.id, &page_label("aheadonly")),
        0
    );
    let chat_read = ok_req(
        &b,
        Request::PageRead {
            page_key: chat_key.clone(),
            label: "chatpage".into(),
        },
    )
    .await;
    assert_eq!(chat_read["present"], true, "chat copy stays");
    a.stop().await;
    b.stop().await;

    // Take-down: the ahead copy shows the gone notice and its tries are cleared.
    let (mut c, mut d) = start_ahead_pair("AHM3", "AHM4").await;
    let published = publish_shared(&c, "menu", b"<p>taken down</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    wait_have(&d, c.id, "menu", version).await;
    assert!(
        d.node()
            .state
            .pages
            .is_ahead_copy(&key.parse().unwrap(), &page_label("menu"))
    );
    let gone = ok_req(
        &c,
        Request::PageTakeDown {
            label: "menu".into(),
        },
    )
    .await;
    let gone_version = gone["version"].as_u64().unwrap();
    wait_shelf(&d, c.id, "gone on list", |s| {
        s["pages"][0]["gone"] == true && s["pages"][0]["version"] == gone_version
    })
    .await;
    let read = timeout(Duration::from_secs(20), async {
        loop {
            let response = d
                .node()
                .request(Request::PageRead {
                    page_key: key.clone(),
                    label: "menu".into(),
                })
                .await;
            if response.ok
                && let Some(result) = response.result.as_ref()
                && result["present"] == true
                && result["gone"] == true
                && result["version"] == gone_version
            {
                return result.clone();
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("take-down applied to the ahead copy");
    assert!(read.get("html").is_none());
    assert_eq!(
        d.node()
            .state
            .pages
            .ahead_try_count(c.id, &page_label("menu")),
        0
    );
    c.stop().await;
    d.stop().await;

    // Blocking the page key: the ahead copy and list go at once.
    let (mut e, mut f) = start_ahead_pair("AHM5", "AHM6").await;
    let published = publish_shared(&e, "menu", b"<p>page blocked</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    wait_have(&f, e.id, "menu", version).await;
    assert!(
        f.node()
            .state
            .pages
            .is_ahead_copy(&key.parse().unwrap(), &page_label("menu"))
    );
    ok_req(
        &f,
        Request::PageBlock {
            page_key: key.clone(),
        },
    )
    .await;
    assert_no_page(&f, &key, "menu").await;
    assert_eq!(
        f.node()
            .state
            .pages
            .ahead_try_count(e.id, &page_label("menu")),
        0
    );
    e.stop().await;
    f.stop().await;

    // Blocking the contact: the ahead copy and list go at once.
    let (mut g, mut h) = start_ahead_pair("AHM7", "AHM8").await;
    let published = publish_shared(&g, "menu", b"<p>contact blocked</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    wait_have(&h, g.id, "menu", version).await;
    ok_req(&h, Request::ContactBlock { contact: g.id }).await;
    assert_no_page(&h, &key, "menu").await;
    assert_eq!(
        h.node()
            .state
            .pages
            .ahead_try_count(g.id, &page_label("menu")),
        0
    );
    g.stop().await;
    h.stop().await;

    // Removing the contact: the ahead copy and list go at once.
    let (mut i, mut j) = start_ahead_pair("AHM9", "AHM10").await;
    let published = publish_shared(&i, "menu", b"<p>contact removed</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    wait_have(&j, i.id, "menu", version).await;
    ok_req(&j, Request::ContactForget { contact: i.id }).await;
    assert_no_page(&j, &key, "menu").await;
    assert_eq!(
        j.node()
            .state
            .pages
            .ahead_try_count(i.id, &page_label("menu")),
        0
    );
    i.stop().await;
    j.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_on_both_sides_keeps_ahead_copy_and_loads_a_new_version() {
    let (mut a, mut b) = start_ahead_pair("AHN1", "AHN2").await;
    let first = publish_shared(&a, "menu", b"<p>restart v1</p>").await;
    let key = first["page_key"].as_str().unwrap().to_owned();
    let v1 = first["version"].as_u64().unwrap();
    wait_have(&b, a.id, "menu", v1).await;
    assert!(
        b.node()
            .state
            .pages
            .is_ahead_copy(&key.parse().unwrap(), &page_label("menu"))
    );
    a.stop().await;
    b.stop().await;
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    // The unopened ahead copy survives the restart on the visitor.
    assert!(
        b.node()
            .state
            .pages
            .is_ahead_copy(&key.parse().unwrap(), &page_label("menu"))
    );
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: key.clone(),
            label: "menu".into(),
        },
    )
    .await;
    assert_eq!(read["version"], v1);
    assert_eq!(read["html"], B64.encode(b"<p>restart v1</p>"));
    // A new version after both restarted loads ahead by itself.
    let second = ok_req(
        &a,
        publish_req(b"<p>restart v2</p>", "Title", "Aman", "menu", None),
    )
    .await;
    let v2 = second["version"].as_u64().unwrap();
    let read = wait_page_version(&b, &key, "menu", v2).await;
    assert_eq!(read["html"], B64.encode(b"<p>restart v2</p>"));
    wait_shelf(&b, a.id, "v2 have", |s| {
        s.get("ask").is_none()
            && s["pages"].as_array().is_some_and(|pages| {
                pages
                    .iter()
                    .any(|page| page["label"] == "menu" && page["have"] == v2)
            })
    })
    .await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn page_shelf_events_logs_and_testing_data_never_mention_ahead() {
    let lab = start_lab(("AHO1", "AHO2")).await;
    set_unmetered(&lab.b);
    set_metered(&lab.a);
    let html = b"<p>private ahead page</p>";
    let _published = publish_shared(&lab.a, "menu", html).await;
    let _ = page_visit(&lab.b, lab.a.id, None).await;
    let listed = wait_shelf(&lab.b, lab.a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    let heard0 = listed["heard_ms"].as_u64().unwrap();
    wait_shelf(&lab.b, lab.a.id, "ahead list answer", |s| {
        s["heard_ms"].as_u64().is_some_and(|heard| heard > heard0)
    })
    .await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    // page_shelf hides the ahead ask and has no ahead field.
    let shelf_b = shelf(&lab.b, lab.a.id).await;
    assert!(shelf_b.get("ask").is_none(), "{shelf_b}");
    assert!(!shelf_b.to_string().to_lowercase().contains("ahead"));
    let list_a = ok_req(
        &lab.a,
        Request::PageList {
            start: 0,
            limit: None,
        },
    )
    .await;
    let list_b = ok_req(
        &lab.b,
        Request::PageList {
            start: 0,
            limit: None,
        },
    )
    .await;
    for value in [&shelf_b, &list_a, &list_b] {
        assert!(
            !value.to_string().to_lowercase().contains("ahead"),
            "response mentions ahead: {value}"
        );
    }
    // No event on either phone mentions it.
    for peer in [&lab.a, &lab.b] {
        let events = peer.events.lock().unwrap().clone();
        for event in events {
            assert!(
                !event.to_string().to_lowercase().contains("ahead"),
                "event mentions ahead: {event}"
            );
            assert!(!event.to_string().contains("private ahead page"));
        }
    }
    // Testing data (check status) mentions neither ahead nor the page.
    for peer in [&lab.a, &lab.b] {
        let status = peer.node().check_status().to_string();
        assert!(!status.to_lowercase().contains("ahead"), "{status}");
        assert!(!status.contains("private ahead page"));
        assert!(!status.contains("\"menu\""));
    }
    // No file on either phone has plaintext ahead or the page HTML.
    for peer in [&lab.a, &lab.b] {
        for (path, bytes) in files_under(&peer.dir.0) {
            assert!(
                !bytes
                    .windows(b"ahead".len())
                    .any(|window| window.eq_ignore_ascii_case(b"ahead")),
                "file {path:?} mentions ahead"
            );
            assert!(
                !bytes.windows(html.len()).any(|window| window == html),
                "file {path:?} has plaintext page HTML"
            );
        }
    }
    lab.stop().await;
}

fn cleanup_page_item(
    signer: &pathweft_core::SigningKey,
    label: &str,
    version: u64,
    publish_ms: u64,
) -> (pathweft_core::page::PageHeader, Vec<u8>, Vec<u8>, [u8; 32]) {
    let html = b"<p>startup cleanup</p>".to_vec();
    let header = pathweft_core::page::PageHeader::sign(
        signer,
        &pathweft_core::page::PageLabel::parse(label).unwrap(),
        version,
        publish_ms,
        0,
        false,
        "Title",
        "",
        html.len() as u32,
        pathweft_core::page::page_content_hash(&html),
    )
    .unwrap();
    let mut item = header.bytes().to_vec();
    item.extend_from_slice(&html);
    let hash = pathweft_core::item_hash(&item);
    (header, html, item, hash)
}

fn cleanup_outgoing_page(
    store: &crate::items::ItemStore,
    recipient: NodeId,
    header: &pathweft_core::page::PageHeader,
    item: &[u8],
    visit: bool,
    created_ms: u64,
) -> Uuid {
    let logical = Uuid::new_v4();
    let wire = Uuid::new_v4();
    store
        .add_outgoing(crate::items::AddOutgoing {
            logical_id: logical,
            kind: pathweft_core::ItemKind::Page,
            meta: crate::items::StoredMeta::Page {
                header_len: header.bytes().len() as u32,
                page_key: header.page_key,
                label: header.label.clone(),
                version: header.page_version,
                gone: false,
                visit,
            },
            group_id: None,
            recipients: vec![crate::items::OutgoingRecipient {
                recipient,
                wire_item_id: wire,
                key: [0x44; 32],
            }],
            item: item.to_vec(),
            created_ms,
            expiry_ms: created_ms + 24 * 60 * 60 * 1000,
            ahead: false,
        })
        .unwrap();
    logical
}

fn cleanup_incoming_page(
    store: &crate::items::ItemStore,
    sender: NodeId,
    header: &pathweft_core::page::PageHeader,
    item: &[u8],
    hash: [u8; 32],
    visit: bool,
    created_ms: u64,
) -> Uuid {
    let id = Uuid::new_v4();
    let piece_size = pathweft_core::ITEM_PIECE_BYTES as u32;
    let total_len = item.len() as u32;
    let piece_count = total_len.div_ceil(piece_size) as u16;
    store
        .accept_incoming(crate::items::AcceptIncoming {
            item_id: id,
            sender,
            group_id: None,
            kind: pathweft_core::ItemKind::Page,
            meta: crate::items::StoredMeta::Page {
                header_len: header.bytes().len() as u32,
                page_key: header.page_key,
                label: header.label.clone(),
                version: header.page_version,
                gone: false,
                visit,
            },
            total_len,
            piece_size,
            piece_count,
            hash,
            expiry_ms: created_ms + 24 * 60 * 60 * 1000,
            key: [0x55; 32],
            created_ms,
            sent_at_ms: created_ms,
            store: None,
        })
        .unwrap();
    id
}

/// E-148 fault 6: a stop between a saved block/take-down/stop-publishing/removal and its
/// cleanup leaves rows, pages and stored copies behind; the next start finishes the work
/// and never touches chat copies or a fine contact's pages.
#[tokio::test(flavor = "multi_thread")]
async fn startup_finishes_visit_and_page_cleanup_without_touching_fine_copies() {
    let mut node = Peer::new("SQA1");
    let fine = Peer::new("SQA2");
    let contact2 = Peer::new("SQA3");
    let removed = Peer::new("SQA4");
    let blocked = Peer::new("SQA5");
    let contact3 = Peer::new("SQA6");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let control = node.dir.0.join("control.sock");
    let identity = Arc::new(storage::load_identity(&node.dir.0.join("identity.json")).unwrap());
    let owner = identity.id();
    {
        let mut blocks = crate::blocks::BlockList::open(&control, owner).unwrap();
        blocks.block(blocked.id).unwrap();
    }
    let items_path = storage::state_path(&control, ".items").unwrap();
    let (fine_id, contact2_id, removed_id, blocked_id, contact3_id) =
        (fine.id, contact2.id, removed.id, blocked.id, contact3.id);
    let setup_identity = identity.clone();
    let setup_items = items_path.clone();

    let own = tokio::task::spawn_blocking(move || {
        let pages = crate::pages::PageStore::open(&control, setup_identity.clone(), owner).unwrap();
        // Own pages: menu (live shared), updated (v2 stored), gone (taken down), hidden (unshared).
        let menu = pages
            .publish_with_share("menu", "Title", "Aman", 0, b"<p>menu</p>", now, Some(true))
            .unwrap();
        let menu_key = menu.header.page_key;
        let menu_label = menu.header.label.clone();
        let menu_version = menu.header.page_version;
        let mut menu_item = menu.header.bytes().to_vec();
        menu_item.extend_from_slice(b"<p>menu</p>");

        let updated_v1 = pages
            .publish_with_share(
                "updated",
                "Title",
                "Aman",
                0,
                b"<p>updated v1</p>",
                now,
                Some(true),
            )
            .unwrap();
        let updated_v2 = pages
            .publish_with_share(
                "updated",
                "Title",
                "Aman",
                0,
                b"<p>updated v2</p>",
                now + 1,
                Some(true),
            )
            .unwrap();
        let updated_key = updated_v2.header.page_key;
        let mut updated_v1_item = updated_v1.header.bytes().to_vec();
        updated_v1_item.extend_from_slice(b"<p>updated v1</p>");
        let updated_v1_hash = pathweft_core::item_hash(&updated_v1_item);

        let gone_live = pages
            .publish_with_share("gone", "Title", "Aman", 0, b"<p>gone</p>", now, Some(true))
            .unwrap()
            .header;
        pages.take_down("gone", now + 1).unwrap();
        let mut gone_item = gone_live.bytes().to_vec();
        gone_item.extend_from_slice(b"<p>gone</p>");

        let hidden_live = pages
            .publish_with_share(
                "hidden",
                "Title",
                "Aman",
                0,
                b"<p>hidden</p>",
                now,
                Some(true),
            )
            .unwrap()
            .header;
        pages.set_shared("hidden", false, now + 1).unwrap();
        let mut hidden_item = hidden_live.bytes().to_vec();
        hidden_item.extend_from_slice(b"<p>hidden</p>");

        // Page copies of a fine contact (chat and visit) and of removed/blocked contacts.
        let fine_copy_signer = pathweft_core::SigningKey::from_seed([0x22; 32]).unwrap();
        let (fc, fc_html, _, fc_hash) = cleanup_page_item(&fine_copy_signer, "fchat", 1, now);
        let fchat_key = fc.page_key;
        pages
            .store_received_from(&fc, &fc_html, &fc_hash, now, fine_id)
            .unwrap();
        let (fv, fv_html, _, fv_hash) = cleanup_page_item(&fine_copy_signer, "fvisit", 1, now);
        pages
            .store_received_visit(&fv, &fv_html, &fv_hash, now, fine_id)
            .unwrap();
        let removed_signer = pathweft_core::SigningKey::from_seed([0x23; 32]).unwrap();
        let (rc, rc_html, _, rc_hash) = cleanup_page_item(&removed_signer, "rchat", 1, now);
        let removed_key = rc.page_key;
        pages
            .store_received_from(&rc, &rc_html, &rc_hash, now, removed_id)
            .unwrap();
        let (rv, rv_html, _, rv_hash) = cleanup_page_item(&removed_signer, "rvisit", 1, now);
        pages
            .store_received_visit(&rv, &rv_html, &rv_hash, now, removed_id)
            .unwrap();
        let blocked_signer = pathweft_core::SigningKey::from_seed([0x24; 32]).unwrap();
        let (bc, bc_html, _, bc_hash) = cleanup_page_item(&blocked_signer, "bchat", 1, now);
        let blocked_key = bc.page_key;
        pages
            .store_received_from(&bc, &bc_html, &bc_hash, now, blocked_id)
            .unwrap();
        let (bv, bv_html, _, bv_hash) = cleanup_page_item(&blocked_signer, "bvisit", 1, now);
        pages
            .store_received_visit(&bv, &bv_html, &bv_hash, now, blocked_id)
            .unwrap();
        let (removed_item_page, _rem_ip_html, rem_ip_item, rem_ip_hash) =
            cleanup_page_item(&removed_signer, "removeditem", 1, now);

        // A fine contact's open ask: a matching incoming visit row stays.
        let fine_ask_signer = pathweft_core::SigningKey::from_seed([0x25; 32]).unwrap();
        let (fa, _fa_html, fa_item, fa_hash) = cleanup_page_item(&fine_ask_signer, "menu", 1, now);
        let fa_claim = pathweft_core::page::PageClaim::sign(&fine_ask_signer, fine_id);
        let fa_shelf = pathweft_core::page::PageShelf::from_headers(100, std::slice::from_ref(&fa));
        pages
            .record_claim_with_shelf(&fa_claim, &fa_shelf, fine_id, now)
            .unwrap();
        pages
            .start_page_ask(fine_id, Some(fa.label.clone()), now)
            .unwrap();

        // A blocked page key with its page, item and a shelf left before the cleanup.
        let blocked_page_signer = pathweft_core::SigningKey::from_seed([0x26; 32]).unwrap();
        let (bp, bp_html, bp_item, bp_hash) =
            cleanup_page_item(&blocked_page_signer, "bpage", 1, now);
        let blocked_page_key = bp.page_key;
        pages
            .store_received_from(&bp, &bp_html, &bp_hash, now, fine_id)
            .unwrap();
        let bp_claim = pathweft_core::page::PageClaim::sign(&blocked_page_signer, contact2_id);
        let bp_shelf = pathweft_core::page::PageShelf::from_headers(100, std::slice::from_ref(&bp));
        pages
            .record_claim_with_shelf(&bp_claim, &bp_shelf, contact2_id, now)
            .unwrap();

        // Item rows written without the cleanup.
        let store =
            crate::items::ItemStore::open(setup_items.clone(), setup_identity.clone(), owner)
                .unwrap();
        let valid_visit =
            cleanup_outgoing_page(&store, fine_id, &menu.header, &menu_item, true, now);
        let bad_visit = cleanup_outgoing_page(&store, fine_id, &gone_live, &gone_item, true, now);
        let store_ref = crate::items::StoreRef {
            object_id: [0xAB; 16],
            delete_token: [0xCD; 16],
            uploaded: true,
            next_ms: 0,
            attempts: 0,
            copies: 0,
            stopped: false,
        };
        store
            .set_outgoing_store(bad_visit, fine_id, Some(store_ref))
            .unwrap();
        let removed_visit =
            cleanup_outgoing_page(&store, removed_id, &hidden_live, &hidden_item, true, now);
        let blocked_visit =
            cleanup_outgoing_page(&store, blocked_id, &hidden_live, &hidden_item, true, now);
        let stale_row = cleanup_incoming_page(
            &store,
            contact2_id,
            &updated_v1.header,
            &updated_v1_item,
            updated_v1_hash,
            false,
            now,
        );
        let (noask, _, noask_item, noask_hash) = cleanup_page_item(
            &pathweft_core::SigningKey::from_seed([0x27; 32]).unwrap(),
            "noask",
            1,
            now,
        );
        let invalid_visit = cleanup_incoming_page(
            &store,
            contact3_id,
            &noask,
            &noask_item,
            noask_hash,
            true,
            now,
        );
        let valid_incoming =
            cleanup_incoming_page(&store, fine_id, &fa, &fa_item, fa_hash, true, now);
        let blocked_page_item =
            cleanup_incoming_page(&store, fine_id, &bp, &bp_item, bp_hash, false, now);
        let removed_chat_item = cleanup_incoming_page(
            &store,
            removed_id,
            &removed_item_page,
            &rem_ip_item,
            rem_ip_hash,
            false,
            now,
        );
        store.close();
        drop(pages);
        (
            menu_key,
            menu_label,
            menu_version,
            updated_key,
            fchat_key,
            removed_key,
            blocked_key,
            blocked_page_key,
            valid_visit,
            bad_visit,
            removed_visit,
            blocked_visit,
            stale_row,
            invalid_visit,
            valid_incoming,
            blocked_page_item,
            removed_chat_item,
            fa.page_key,
        )
    })
    .await
    .unwrap();
    let (
        menu_key,
        menu_label,
        menu_version,
        updated_key,
        fchat_key,
        removed_key,
        blocked_key,
        blocked_page_key,
        valid_visit,
        _bad_visit,
        _removed_visit,
        _blocked_visit,
        stale_row,
        invalid_visit,
        valid_incoming,
        _blocked_page_item,
        removed_chat_item,
        _fa_key,
    ) = own;
    // Save a block for the page key by blocking it in a throwaway state with the same owner.
    {
        let helper = Peer::new("SQA0");
        let helper_pages = crate::pages::PageStore::open(
            &helper.dir.0.join("control.sock"),
            identity.clone(),
            owner,
        )
        .unwrap();
        helper_pages.block(blocked_page_key).unwrap();
        drop(helper_pages);
        std::fs::copy(
            helper.dir.0.join("page_blocks.json"),
            node.dir.0.join("page_blocks.json"),
        )
        .unwrap();
    }
    node.start_custom(vec![fine.key, contact2.key, contact3.key], vec![], false)
        .await;
    let snapshot = node.node().state.items_snapshot().await.unwrap();
    let has_outgoing = |logical: Uuid| {
        snapshot.rows.iter().any(|row| {
            matches!(
                row,
                crate::items::Row::Outgoing(row) if row.logical_id == logical
            )
        })
    };
    let has_incoming = |id: Uuid| {
        snapshot.rows.iter().any(|row| {
            matches!(
                row,
                crate::items::Row::Incoming(row) if row.item_id == id
            )
        })
    };
    assert!(
        has_outgoing(valid_visit),
        "a visit row matching an own live published page and version stays"
    );
    assert!(
        items_path.join(format!("{valid_visit}.final")).exists(),
        "the valid visit item file stays"
    );
    for gone in [_bad_visit, _removed_visit, _blocked_visit] {
        assert!(!has_outgoing(gone), "invalid visit row was left behind");
        assert!(
            !items_path.join(format!("{gone}.final")).exists(),
            "invalid visit item file was left behind"
        );
    }
    assert!(
        snapshot
            .store_deletes
            .iter()
            .any(|delete| delete.object_id == [0xAB; 16]),
        "row deletion queues the stored copy delete"
    );
    assert!(
        snapshot.rows.iter().any(|row| matches!(
            row,
            crate::items::Row::Incoming(row)
                if row.item_id == stale_row
                    && row.dropped
                    && row.meta.page().is_some_and(|page| page.page_key == updated_key)
        )),
        "a chat page row older than the stored version stays without its bytes"
    );
    assert!(
        !items_path.join(format!("{stale_row}.final")).exists(),
        "old page item bytes stay"
    );
    assert!(
        !has_incoming(invalid_visit),
        "incoming visit row without a fitting ask stays"
    );
    assert!(
        has_incoming(valid_incoming),
        "matching incoming visit row stays"
    );
    // Group members need not be contacts, and a phone can start with an empty contact list:
    // somebody missing from it loses visit copies only, never photos or chat items.
    assert!(
        has_incoming(removed_chat_item),
        "an ordinary item of somebody who is no contact was deleted at start"
    );
    assert!(
        snapshot.rows.iter().any(|row| matches!(
            row,
            crate::items::Row::Incoming(row) if row.item_id == removed_chat_item && !row.dropped
        )),
        "an ordinary item of somebody who is no contact lost its bytes at start"
    );

    let read = |key: &pathweft_core::page::PageKey, label: &str| {
        let key = key.to_string();
        let label = label.to_owned();
        let node = &node;
        async move {
            ok_req(
                node,
                Request::PageRead {
                    page_key: key,
                    label,
                },
            )
            .await
        }
    };
    let fine_chat = read(&fchat_key, "fchat").await;
    assert_eq!(
        fine_chat["present"], true,
        "fine contact's chat copy was deleted"
    );
    let removed_chat = read(&removed_key, "rchat").await;
    assert_eq!(
        removed_chat["present"], true,
        "chat copy of removed contact was deleted"
    );
    let removed_visit = read(&removed_key, "rvisit").await;
    assert_eq!(
        removed_visit["present"], false,
        "visit copy of removed contact stayed"
    );
    let blocked_chat = read(&blocked_key, "bchat").await;
    assert_eq!(
        blocked_chat["present"], true,
        "chat copy of blocked contact was deleted"
    );
    let blocked_visit = read(&blocked_key, "bvisit").await;
    assert_eq!(
        blocked_visit["present"], false,
        "visit copy of blocked contact stayed"
    );
    let blocked_page = read(&blocked_page_key, "bpage").await;
    assert_eq!(
        blocked_page["present"], false,
        "blocked page key's page stayed"
    );
    let shelf = ok_req(
        &node,
        Request::PageShelf {
            contact: contact2.id,
        },
    )
    .await;
    assert!(
        shelf["pages"].as_array().is_none_or(Vec::is_empty),
        "shelf of a blocked page key stayed: {shelf}"
    );
    let own_menu = read(&menu_key, menu_label.as_str()).await;
    assert_eq!(own_menu["present"], true);
    assert_eq!(own_menu["version"], menu_version);
    node.stop().await;
}

// ----- retry timer: Wi-Fi before the internet session, 30 s gap, round robin, stop -----

#[tokio::test(flavor = "multi_thread")]
async fn internet_off_with_unloaded_listed_page_keeps_no_timer() {
    let mut lab = start_lab(("AHR0", "AHR1")).await;
    set_unmetered(&lab.a);
    let published = publish_shared(&lab.a, "menu", b"<p>internet off page</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message delivered",
    )
    .await;
    wait_shelf(&lab.b, lab.a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    lab.sa.stop().await;
    lab.sb.stop().await;
    assert_eq!(
        lab.b.node().state.internet_direct_answer(lab.a.id),
        InternetDirectAnswer::Absent
    );
    set_unmetered(&lab.b);
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_no_page(&lab.b, &key, "menu").await;
    let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
    assert!(!running && !pending, "no timer while internet is off");
    let live = lab.b.node().state.page_ahead_timer_live_for_test();
    assert_eq!(live.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(lab.b.node().state.page_ahead_timer_max_live_for_test(), 0);
    lab.b.stop().await;
    lab.a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn contact_without_internet_route_keeps_no_timer() {
    let group = start_ahead_group(&["AHRB0", "AHRB1"], false, &[false]).await;
    let visitor = &group.peers[0];
    let author = &group.peers[1];
    let signer = pathweft_core::SigningKey::from_seed([0x91; 32]).unwrap();
    let now = outbox::now_ms().unwrap();
    let (claim, listed) = hostile_list(&signer, author.id, 1, 1001, now);
    deliver_claim_list(author, visitor, &claim, listed).await;
    wait_shelf(visitor, author.id, "listed without a route", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    assert_eq!(
        visitor.node().state.internet_direct_answer(author.id),
        InternetDirectAnswer::NoRoute
    );
    visitor.node().state.page_ahead_idle_for_test().await;
    set_unmetered(visitor);
    visitor.node().state.page_ahead_idle_for_test().await;
    let (running, pending, _) = visitor.node().state.page_ahead_timer_state_for_test();
    assert!(!running && !pending, "no timer without a route");
    let live = visitor.node().state.page_ahead_timer_live_for_test();
    assert_eq!(live.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(visitor.node().state.page_ahead_timer_max_live_for_test(), 0);
    let listed = shelf(visitor, author.id).await;
    assert_eq!(listed["pages"][0]["have"], 0);
    group.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_route_contact_does_not_keep_the_timer_when_another_waits_for_the_gap() {
    let group = start_ahead_group(&["AHRC0", "AHRC1", "AHRC2"], true, &[true, false]).await;
    let visitor = &group.peers[0];
    let routed = &group.peers[1];
    let no_route = &group.peers[2];
    let mut pages = Vec::new();
    for i in 0..2u64 {
        let label = format!("p{i}");
        let published =
            publish_shared(routed, &label, format!("<p>routed page {i}</p>").as_bytes()).await;
        pages.push((routed.id, label, published["version"].as_u64().unwrap()));
    }
    let id = queue_text(visitor.node(), routed.id).await;
    wait_until(
        || owner_state(visitor.node(), id) == "delivered",
        "message delivered",
    )
    .await;
    wait_shelf(visitor, routed.id, "routed pages listed", |s| {
        s["pages"].as_array().is_some_and(|list| list.len() == 2)
    })
    .await;
    let signer = pathweft_core::SigningKey::from_seed([0x92; 32]).unwrap();
    let now = outbox::now_ms().unwrap();
    let (claim, listed) = hostile_list(&signer, no_route.id, 1, 1002, now);
    deliver_claim_list(no_route, visitor, &claim, listed).await;
    wait_shelf(visitor, no_route.id, "no-route page listed", |s| {
        s["pages"].as_array().is_some_and(|list| list.len() == 1)
    })
    .await;
    assert_eq!(
        visitor.node().state.internet_direct_answer(no_route.id),
        InternetDirectAnswer::NoRoute
    );
    assert_eq!(
        visitor.node().state.internet_direct_answer(routed.id),
        InternetDirectAnswer::Allowed
    );
    visitor.node().state.page_ahead_idle_for_test().await;
    let started = visitor.node().state.page_now_ms();
    set_unmetered(visitor);
    wait_loaded(visitor, &pages, 1, "first routed page loaded").await;
    wait_until(
        || {
            let (running, pending, _) = visitor.node().state.page_ahead_timer_state_for_test();
            running && pending
        },
        "gap retry timer pending after the first routed page",
    )
    .await;
    let (_, _, due) = visitor.node().state.page_ahead_timer_state_for_test();
    assert!(
        due >= started + 30_000,
        "only the 30 s gap keeps the timer, not the no-route contact: due {due}, started {started}"
    );
    let no_route_listed = shelf(visitor, no_route.id).await;
    assert_eq!(no_route_listed["pages"][0]["have"], 0);
    group.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn wifi_before_internet_session_ready_tries_again_and_page_arrives() {
    let mut lab = start_lab(("AHRA1", "AHRA2")).await;
    set_unmetered(&lab.a);
    let published = publish_shared(&lab.a, "menu", b"<p>wifi before session</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message delivered",
    )
    .await;
    wait_shelf(&lab.b, lab.a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|pages| pages.len() == 1)
    })
    .await;
    // The internet session is gone when the phone comes onto unmetered Wi-Fi.
    lab.sa.stop().await;
    lab.sb.stop().await;
    assert_eq!(
        lab.b.node().state.internet_direct_answer(lab.a.id),
        InternetDirectAnswer::Absent
    );
    set_unmetered(&lab.b);
    lab.b.node().state.page_ahead_idle_for_test().await;
    assert_no_page(&lab.b, &key, "menu").await;
    let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
    assert!(
        !running && !pending,
        "no timer while the internet session is absent"
    );
    // The internet session becomes ready again: its signal starts the pass, no timer or tap.
    let (sa, sb) = start_internet_quiet(&lab.a, &lab.b, &lab.relays, 2).await;
    lab.sa = sa;
    lab.sb = sb;
    let listed = wait_have(&lab.b, lab.a.id, "menu", version).await;
    assert_eq!(listed["pages"][0]["have"], version);
    let read = wait_page_version(&lab.b, &key, "menu", version).await;
    assert_eq!(read["html"], B64.encode(b"<p>wifi before session</p>"));
    wait_until(
        || {
            let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
            !running && !pending
        },
        "retry timer stops after the last page",
    )
    .await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn three_contacts_with_one_page_each_all_load_at_least_30s_apart() {
    let group =
        start_ahead_group(&["AHB0", "AHB1", "AHB2", "AHB3"], true, &[true, true, true]).await;
    let visitor = &group.peers[0];
    let mut pages = Vec::new();
    let mut details = Vec::new();
    for (i, author) in group.peers.iter().enumerate().skip(1) {
        let label = format!("page{i}");
        let html = format!("<p>author {i} page</p>");
        let published = publish_shared(author, &label, html.as_bytes()).await;
        let key = published["page_key"].as_str().unwrap().to_owned();
        let version = published["version"].as_u64().unwrap();
        pages.push((author.id, label.clone(), version));
        details.push((author.id, label, key, version, html));
    }
    for (author, (_, label, version)) in group.peers.iter().skip(1).zip(pages.iter()) {
        let id = queue_text(visitor.node(), author.id).await;
        wait_until(
            || owner_state(visitor.node(), id) == "delivered",
            "message delivered",
        )
        .await;
        wait_shelf(visitor, author.id, "list", |s| {
            s["pages"].as_array().is_some_and(|list| {
                list.iter().any(|page| {
                    page["label"] == label.as_str()
                        && page["version"] == *version
                        && page["have"] == 0
                })
            })
        })
        .await;
    }
    visitor.node().state.page_ahead_idle_for_test().await;
    let (running, pending, _) = visitor.node().state.page_ahead_timer_state_for_test();
    assert!(!running && !pending, "no timer with nothing to load");
    let started = visitor.node().state.page_now_ms();
    set_unmetered(visitor);
    wait_loaded(visitor, &pages, 1, "first contact's page loaded").await;
    wait_until(
        || {
            let (running, pending, _) = visitor.node().state.page_ahead_timer_state_for_test();
            running && pending
        },
        "gap retry timer pending after the first ask",
    )
    .await;
    let (_, _, due) = visitor.node().state.page_ahead_timer_state_for_test();
    assert!(
        due >= started + 30_000,
        "next internet ask is at least 30 s after the first: due {due}, started {started}"
    );
    assert_eq!(
        visitor.node().state.page_ahead_timer_max_live_for_test(),
        1,
        "never two retry timers at once"
    );
    advance_gap_and_wait(visitor, &pages, 2, "second contact's page loaded").await;
    advance_gap_and_wait(visitor, &pages, 3, "third contact's page loaded").await;
    wait_until(
        || {
            let (running, pending, _) = visitor.node().state.page_ahead_timer_state_for_test();
            !running && !pending
        },
        "retry timer stops when all three pages are here",
    )
    .await;
    for (author, label, key, version, html) in &details {
        let read = ok_req(
            visitor,
            Request::PageRead {
                page_key: key.clone(),
                label: label.clone(),
            },
        )
        .await;
        assert_eq!(read["present"], true, "author {author} page {label}");
        assert_eq!(read["version"], *version);
        assert_eq!(read["html"], B64.encode(html.as_bytes()));
    }
    let live = visitor.node().state.page_ahead_timer_live_for_test();
    wait_until(
        || live.load(std::sync::atomic::Ordering::SeqCst) == 0,
        "retry timer task ended",
    )
    .await;
    group.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_contact_with_three_pages_all_load_at_least_30s_apart() {
    let lab = start_lab(("AHC1", "AHC2")).await;
    set_unmetered(&lab.a);
    let mut pages = Vec::new();
    let mut details = Vec::new();
    for i in 0..3u64 {
        let label = format!("p{i}");
        let html = format!("<p>one contact page {i}</p>");
        let published = publish_shared(&lab.a, &label, html.as_bytes()).await;
        let key = published["page_key"].as_str().unwrap().to_owned();
        let version = published["version"].as_u64().unwrap();
        pages.push((lab.a.id, label.clone(), version));
        details.push((label, key, version, html));
    }
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message delivered",
    )
    .await;
    wait_shelf(&lab.b, lab.a.id, "three pages listed", |s| {
        s["pages"].as_array().is_some_and(|list| list.len() == 3)
    })
    .await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    let started = lab.b.node().state.page_now_ms();
    set_unmetered(&lab.b);
    wait_loaded(&lab.b, &pages, 1, "first page loaded").await;
    wait_until(
        || {
            let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
            running && pending
        },
        "gap retry timer pending after the first page",
    )
    .await;
    let (_, _, due) = lab.b.node().state.page_ahead_timer_state_for_test();
    assert!(
        due >= started + 30_000,
        "next internet ask is at least 30 s after the first: due {due}, started {started}"
    );
    assert_eq!(
        lab.b.node().state.page_ahead_timer_max_live_for_test(),
        1,
        "never two retry timers at once"
    );
    advance_gap_and_wait(&lab.b, &pages, 2, "second page loaded").await;
    advance_gap_and_wait(&lab.b, &pages, 3, "third page loaded").await;
    wait_until(
        || {
            let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
            !running && !pending
        },
        "retry timer stops when all three pages are here",
    )
    .await;
    for (label, key, version, html) in &details {
        let read = ok_req(
            &lab.b,
            Request::PageRead {
                page_key: key.clone(),
                label: label.clone(),
            },
        )
        .await;
        assert_eq!(read["present"], true, "page {label}");
        assert_eq!(read["version"], *version);
        assert_eq!(read["html"], B64.encode(html.as_bytes()));
    }
    let live = lab.b.node().state.page_ahead_timer_live_for_test();
    wait_until(
        || live.load(std::sync::atomic::Ordering::SeqCst) == 0,
        "retry timer task ended",
    )
    .await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_wifi_stops_the_retry_timer_and_coming_back_continues() {
    let lab = start_lab(("AHD1", "AHD2")).await;
    set_unmetered(&lab.a);
    let mut pages = Vec::new();
    for i in 0..2u64 {
        let label = format!("p{i}");
        let published =
            publish_shared(&lab.a, &label, format!("<p>wifi off {i}</p>").as_bytes()).await;
        pages.push((lab.a.id, label, published["version"].as_u64().unwrap()));
    }
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message delivered",
    )
    .await;
    wait_shelf(&lab.b, lab.a.id, "two pages listed", |s| {
        s["pages"].as_array().is_some_and(|list| list.len() == 2)
    })
    .await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    set_unmetered(&lab.b);
    wait_loaded(&lab.b, &pages, 1, "first page loaded").await;
    wait_until(
        || {
            let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
            running && pending
        },
        "gap retry timer pending before leaving Wi-Fi",
    )
    .await;
    let live = lab.b.node().state.page_ahead_timer_live_for_test();
    wait_until(
        || live.load(std::sync::atomic::Ordering::SeqCst) == 1,
        "retry timer task running",
    )
    .await;
    // Leaving unmetered Wi-Fi stops the timer and the task at once.
    set_metered(&lab.b);
    wait_until(
        || {
            let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
            !running && !pending
        },
        "retry timer stopped on metered Wi-Fi",
    )
    .await;
    wait_until(
        || live.load(std::sync::atomic::Ordering::SeqCst) == 0,
        "retry timer task ended on metered Wi-Fi",
    )
    .await;
    lab.b.node().state.advance_page_clock_for_test(60_000);
    tokio::task::yield_now().await;
    assert_eq!(
        have_count(&lab.b, &pages).await,
        1,
        "no page loaded while on metered Wi-Fi"
    );
    let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
    assert!(!running && !pending, "no timer left while metered");
    // Coming back onto unmetered Wi-Fi continues where it stopped.
    set_unmetered(&lab.b);
    wait_loaded(&lab.b, &pages, 2, "second page loaded after Wi-Fi returns").await;
    wait_until(
        || {
            let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
            !running && !pending
        },
        "retry timer stops after the last page",
    )
    .await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_to_load_leaves_no_retry_timer_pending() {
    let lab = start_lab(("AHE1", "AHE2")).await;
    set_unmetered(&lab.a);
    set_unmetered(&lab.b);
    // A contact with an empty list has nothing to load.
    lab.b.node().state.page_ahead_idle_for_test().await;
    let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
    assert!(!running && !pending, "no timer without a candidate page");
    assert_eq!(
        lab.b
            .node()
            .state
            .page_ahead_timer_live_for_test()
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let published = publish_shared(&lab.a, "menu", b"<p>nothing left after this</p>").await;
    let version = published["version"].as_u64().unwrap();
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message delivered",
    )
    .await;
    wait_have(&lab.b, lab.a.id, "menu", version).await;
    wait_until(
        || {
            let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
            !running && !pending
        },
        "retry timer stops when the only page is here",
    )
    .await;
    let live = lab.b.node().state.page_ahead_timer_live_for_test();
    wait_until(
        || live.load(std::sync::atomic::Ordering::SeqCst) == 0,
        "no timer task for a resting phone",
    )
    .await;
    assert!(
        lab.b.node().state.page_ahead_timer_max_live_for_test() <= 1,
        "never two retry timers at once"
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn node_stop_leaves_no_retry_timer_task() {
    let mut lab = start_lab(("AHF1", "AHF2")).await;
    set_unmetered(&lab.a);
    let mut pages = Vec::new();
    for i in 0..2u64 {
        let label = format!("p{i}");
        let published =
            publish_shared(&lab.a, &label, format!("<p>stop timer {i}</p>").as_bytes()).await;
        pages.push((lab.a.id, label, published["version"].as_u64().unwrap()));
    }
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "message delivered",
    )
    .await;
    wait_shelf(&lab.b, lab.a.id, "two pages listed", |s| {
        s["pages"].as_array().is_some_and(|list| list.len() == 2)
    })
    .await;
    lab.b.node().state.page_ahead_idle_for_test().await;
    set_unmetered(&lab.b);
    wait_loaded(&lab.b, &pages, 1, "first page loaded").await;
    wait_until(
        || {
            let (running, pending, _) = lab.b.node().state.page_ahead_timer_state_for_test();
            running && pending
        },
        "gap retry timer pending before stop",
    )
    .await;
    let live = lab.b.node().state.page_ahead_timer_live_for_test();
    wait_until(
        || live.load(std::sync::atomic::Ordering::SeqCst) == 1,
        "one retry timer task running",
    )
    .await;
    assert_eq!(
        lab.b.node().state.page_ahead_timer_max_live_for_test(),
        1,
        "never two retry timers at once"
    );
    lab.b.stop().await;
    wait_until(
        || live.load(std::sync::atomic::Ordering::SeqCst) == 0,
        "retry timer task gone after node stop",
    )
    .await;
    lab.sa.stop().await;
    lab.sb.stop().await;
    lab.a.stop().await;
}
