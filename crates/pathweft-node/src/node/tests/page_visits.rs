//! E-148 V2 tests: visiting a contact's published pages over nearby and the fake store
//! (docs/names-and-visits-design.md Part V, "Engine, visit" and "Engine, silence and floods").
use super::items_store_common::{incoming_rows, lab, wait_until};
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use pathweft_core::{ITEM_PIECE_BYTES, ItemKind, PageHeader, PageKey, PageLabel, PageMeta};
use std::path::Path;
use std::time::Instant;

pub(super) fn no_ahead(peer: &Peer) {
    peer.node().state.set_page_ahead_for_test(false);
}

pub(super) async fn start_pair(a: &str, b: &str) -> (Peer, Peer) {
    let (mut a, mut b) = (Peer::new(a), Peer::new(b));
    a.start_direct(&[&b], true).await;
    no_ahead(&a);
    b.start_direct(&[&a], true).await;
    no_ahead(&b);
    (a, b)
}

pub(super) async fn ok_req(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

pub(super) async fn err_req(peer: &Peer, request: Request) -> String {
    let response = peer.node().request(request).await;
    assert!(!response.ok, "request unexpectedly succeeded");
    response.error.unwrap_or_default()
}

pub(super) fn publish_req(
    html: &[u8],
    title: &str,
    name: &str,
    label: &str,
    share: Option<bool>,
) -> Request {
    Request::PagePublish {
        label: label.to_owned(),
        title: title.to_owned(),
        name: name.to_owned(),
        end_ms: 0,
        html: B64.encode(html),
        contact: None,
        group: None,
        share,
    }
}

pub(super) async fn publish_shared(peer: &Peer, label: &str, html: &[u8]) -> Value {
    ok_req(peer, publish_req(html, "Title", "Aman", label, Some(true))).await
}

pub(super) async fn page_visit(peer: &Peer, contact: NodeId, label: Option<&str>) -> Value {
    ok_req(
        peer,
        Request::PageVisit {
            contact,
            label: label.map(str::to_owned),
        },
    )
    .await
}

pub(super) async fn shelf(peer: &Peer, contact: NodeId) -> Value {
    ok_req(peer, Request::PageShelf { contact }).await
}

pub(super) async fn wait_shelf(
    peer: &Peer,
    contact: NodeId,
    what: &str,
    pred: impl Fn(&Value) -> bool,
) -> Value {
    timeout(Duration::from_secs(20), async {
        loop {
            let response = peer.node().request(Request::PageShelf { contact }).await;
            if response.ok
                && let Some(result) = response.result.as_ref()
                && pred(result)
            {
                return result.clone();
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for shelf: {what}"))
}

pub(super) async fn wait_page_with(peer: &Peer, key: &str, label: &str, within: Duration) -> Value {
    timeout(within, async {
        loop {
            let response = peer
                .node()
                .request(Request::PageRead {
                    page_key: key.to_owned(),
                    label: label.to_owned(),
                })
                .await;
            if response.ok {
                let result = response.result.unwrap();
                if result["present"] == true {
                    return result;
                }
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("page {label} never arrived"))
}

pub(super) async fn wait_page(peer: &Peer, key: &str, label: &str) -> Value {
    wait_page_with(peer, key, label, Duration::from_secs(20)).await
}

pub(super) async fn wait_read_absent(peer: &Peer, key: &str, label: &str) {
    timeout(Duration::from_secs(10), async {
        loop {
            let response = peer
                .node()
                .request(Request::PageRead {
                    page_key: key.to_owned(),
                    label: label.to_owned(),
                })
                .await;
            if response.ok
                && response
                    .result
                    .as_ref()
                    .is_some_and(|r| r["present"] == false)
            {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("page {label} still present"));
}

pub(super) async fn sealed_message(a: &Peer, b: &Peer, inner: Inner) -> pathweft_core::Envelope {
    let sessions = a.node().state.sessions.as_ref().unwrap();
    let sealed = {
        let guard = sessions.lock(b.id).await.unwrap();
        a.node()
            .state
            .ensure_session_locked(sessions, &guard, b.id, b.key, outbox::now_ms().unwrap())
            .unwrap();
        sessions
            .encrypt_locked(&guard, &inner.to_bytes().unwrap())
            .unwrap()
    };
    a.node()
        .state
        .identity
        .seal(b.key, Payload::secure(&sealed.header, &sealed.ciphertext))
        .unwrap()
}

pub(super) async fn deliver(from: &Peer, to: &Peer, inner: Inner) {
    let packet = sealed_message(from, to, inner).await;
    let _ = to.node().state.received(packet).await;
}

pub(super) fn page_label(text: &str) -> PageLabel {
    PageLabel::parse(text).unwrap()
}

pub(super) async fn outgoing_visit_rows(peer: &Peer) -> Vec<crate::items::OutgoingRow> {
    peer.node()
        .state
        .items_snapshot()
        .await
        .unwrap()
        .rows
        .into_iter()
        .filter_map(|row| match row {
            crate::items::Row::Outgoing(row) if row.meta.is_visit() => Some(row),
            _ => None,
        })
        .collect()
}

pub(super) async fn incoming_visit_rows(peer: &Peer) -> Vec<crate::items::IncomingRow> {
    incoming_rows(peer)
        .await
        .into_iter()
        .filter(|row| row.meta.is_visit())
        .collect()
}

pub(super) async fn item_list(peer: &Peer, contact: NodeId) -> Value {
    ok_req(
        peer,
        Request::ItemList {
            contact: Some(contact),
            group: None,
            start: 0,
            limit: None,
        },
    )
    .await
}

pub(super) fn visit_offer(
    page_key: PageKey,
    label: &str,
    version: u64,
    total_len: u32,
) -> (Uuid, Inner) {
    let header_len = 100u32;
    let piece_count = u16::try_from(total_len.div_ceil(ITEM_PIECE_BYTES as u32)).unwrap();
    let now = crate::node::items::item_now_ms();
    let wire = Uuid::new_v4();
    (
        wire,
        Inner::ItemOffer {
            item_id: wire,
            item_kind: ItemKind::Page,
            group_id: None,
            total_len,
            piece_size: ITEM_PIECE_BYTES as u32,
            piece_count,
            hash: [0x5a; 32],
            expiry_ms: now + 60 * 60 * 1000,
            sent_at_ms: now,
            key: [0x4c; 32],
            photo: None,
            voice: None,
            page: Some(PageMeta {
                header_len,
                page_key,
                label: page_label(label),
                version,
                gone: false,
                visit: true,
            }),
            duration_ms: None,
            codec: None,
            store: None,
        },
    )
}

pub(super) fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
                stack.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                out.push((path, bytes));
            }
        }
    }
    out
}

pub(super) fn files_mentioning(dir: &Path, node: NodeId) -> Vec<PathBuf> {
    let text = node.to_string();
    files_under(dir)
        .into_iter()
        .filter(|(_, bytes)| {
            bytes.windows(text.len()).any(|w| w == text.as_bytes())
                || bytes.windows(32).any(|w| w == node.as_bytes())
        })
        .map(|(path, _)| path)
        .collect()
}

pub(super) async fn peer_silent_flag(peer: &Peer, contact: NodeId) -> bool {
    let sessions = ok_req(peer, Request::Sessions).await;
    sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(contact))
        .map(|row| row["peer_silent"] == true)
        .unwrap_or(false)
}

// ----- Engine, visit -----

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn visit_nearby_list_and_page_match_bytes_hidden_from_chat() {
    let (mut a, mut b) = start_pair("VNA", "VNB").await;
    let html = b"<h1>Menu</h1><p>Tea and cake</p>";
    let published = publish_shared(&a, "menu", html).await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let author_header = published["header"].as_str().unwrap().to_owned();

    // The visitor opens Pages: asks for the list.
    let list_ask = page_visit(&b, a.id, None).await;
    assert_eq!(list_ask["sent"], "nearby");
    let listed = wait_shelf(&b, a.id, "list from author", |shelf| {
        shelf["pages"].as_array().is_some_and(|pages| {
            pages.len() == 1 && pages[0]["label"] == "menu" && pages[0]["version"] == version
        })
    })
    .await;
    assert!(listed.get("ask").is_none(), "list ask ends on the answer");
    assert_eq!(listed["page_key"], key);
    assert!(listed["heard_ms"].as_u64().is_some());
    assert_eq!(listed["pages"][0]["have"], 0);
    assert!(!b.events_named("pages_changed").is_empty());

    // Taps the page: the page follows as a visit item and is stored like any page.
    let page_ask = page_visit(&b, a.id, Some("menu")).await;
    assert_eq!(page_ask["sent"], "nearby");
    let read = wait_page(&b, &key, "menu").await;
    assert_eq!(read["version"], version);
    assert_eq!(read["own"], false);
    assert_eq!(read["html"], B64.encode(html));
    assert_eq!(read["header"], author_header);
    let header_bytes = B64.decode(read["header"].as_str().unwrap()).unwrap();
    assert_eq!(
        PageHeader::decode_verified(&header_bytes).unwrap().bytes(),
        header_bytes
    );
    let author = ok_req(
        &a,
        Request::PageRead {
            page_key: key.clone(),
            label: "menu".into(),
        },
    )
    .await;
    assert_eq!(author["header"], read["header"]);
    assert_eq!(author["html"], read["html"]);
    let done = wait_shelf(&b, a.id, "ask ended and page held", |shelf| {
        shelf.get("ask").is_none() && shelf["pages"][0]["have"] == version
    })
    .await;
    assert!(done.get("ask").is_none());
    assert!(
        b.node()
            .state
            .pages
            .is_visit(&key.parse().unwrap(), &page_label("menu"))
    );
    assert_eq!(
        incoming_visit_rows(&b).await.len(),
        0,
        "visit row removed after storage"
    );
    assert_eq!(item_list(&b, a.id).await["items"], json!([]));
    assert_eq!(item_list(&a, b.id).await["items"], json!([]));
    assert!(
        b.events_named("item_received")
            .iter()
            .all(|event| event["details"]["kind"] != "page"),
        "visit must not emit item_received"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn visit_over_fake_store_matches_bytes_and_starts_without_20s_wait() {
    let lab = lab(("VSA", "VSB")).await;
    let html = b"<h1>Store page</h1><p>Over the internet</p>";
    let published = publish_shared(&lab.a, "menu", html).await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let author_header = published["header"].as_str().unwrap().to_owned();
    // Over the internet the new claim does not go out by itself.
    let list_ask = page_visit(&lab.b, lab.a.id, None).await;
    assert_eq!(list_ask["sent"], "internet");
    wait_shelf(&lab.b, lab.a.id, "list over internet", |shelf| {
        shelf["pages"]
            .as_array()
            .is_some_and(|pages| pages.len() == 1)
    })
    .await;
    // Hold the store GET so the open ask is visible with no piece yet: percent stays absent.
    let hold = lab.store.hold_next_get();
    let started = Instant::now();
    let tap = page_visit(&lab.b, lab.a.id, Some("menu")).await;
    assert_eq!(tap["sent"], "internet");
    timeout(Duration::from_secs(10), async {
        loop {
            if incoming_visit_rows(&lab.b)
                .await
                .iter()
                .any(|row| row.state.is_incomplete())
            {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("visit row starts over the store");
    let mid = shelf(&lab.b, lab.a.id).await;
    assert_eq!(mid["ask"]["label"], "menu");
    assert_eq!(mid["ask"]["sent"], "internet");
    assert!(
        mid["ask"].get("percent").is_none(),
        "percent is absent while unknown, not a false 0: {}",
        mid["ask"]
    );
    hold.add_permits(1);
    // Default no-nearby wait is 20 s; a visit copy must start at once.
    let read = wait_page_with(&lab.b, &key, "menu", Duration::from_secs(15)).await;
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "visit waited for the 20 s nearby store delay: {:?}",
        started.elapsed()
    );
    assert_eq!(read["version"], version);
    assert_eq!(read["html"], B64.encode(html));
    assert_eq!(read["header"], author_header);
    assert_eq!(
        PageHeader::decode_verified(&B64.decode(read["header"].as_str().unwrap()).unwrap())
            .unwrap()
            .bytes(),
        B64.decode(author_header.as_str()).unwrap()
    );
    let done = wait_shelf(&lab.b, lab.a.id, "ask ended", |shelf| {
        shelf.get("ask").is_none() && shelf["pages"][0]["have"] == version
    })
    .await;
    assert!(done.get("ask").is_none());
    assert_eq!(incoming_visit_rows(&lab.b).await.len(), 0);
    assert_eq!(item_list(&lab.b, lab.a.id).await["items"], json!([]));
    assert_eq!(item_list(&lab.a, lab.b.id).await["items"], json!([]));
    assert!(
        lab.b
            .events_named("item_received")
            .iter()
            .all(|event| event["details"]["kind"] != "page"),
        "visit over the store must not emit item_received"
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn equal_version_ask_gives_only_the_list() {
    let (mut a, mut b) = start_pair("EQA", "EQB").await;
    let _ = publish_shared(&a, "menu", b"<p>v1</p>").await;
    let key = shelf(&b, a.id).await;
    let _ = key;
    let listed = wait_shelf(&b, a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    let key = listed["page_key"].as_str().unwrap().to_owned();
    let version = listed["pages"][0]["version"].as_u64().unwrap();
    let _ = page_visit(&b, a.id, Some("menu")).await;
    wait_page(&b, &key, "menu").await;
    wait_shelf(&b, a.id, "first ask done", |s| s.get("ask").is_none()).await;
    timeout(Duration::from_secs(10), async {
        while !outgoing_visit_rows(&a).await.is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("ended visit row leaves the author");
    let rows_before = outgoing_visit_rows(&a).await.len();
    let events_before = b.events_named("item_received").len();
    let heard_before = shelf(&b, a.id).await["heard_ms"].as_u64().unwrap();
    sleep(Duration::from_millis(5)).await;
    let again = page_visit(&b, a.id, Some("menu")).await;
    assert_eq!(again["sent"], "nearby");
    let after = wait_shelf(&b, a.id, "equal ask answered", |s| {
        s.get("ask").is_none() && s["heard_ms"].as_u64().is_some_and(|h| h > heard_before)
    })
    .await;
    assert_eq!(after["pages"][0]["have"], version);
    let read = wait_page(&b, &key, "menu").await;
    assert_eq!(read["version"], version);
    assert_eq!(outgoing_visit_rows(&a).await.len(), rows_before);
    assert_eq!(b.events_named("item_received").len(), events_before);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn two_quick_taps_on_different_pages_second_arrives_nothing_left_behind() {
    let (mut a, mut b) = start_pair("TQA", "TQB").await;
    let big: Vec<u8> = (0..60_000).map(|i| b'a' + (i % 26) as u8).collect();
    let one = publish_shared(&a, "one", &big).await;
    let two = publish_shared(&a, "two", b"<p>second page</p>").await;
    let _ = one;
    let two_key = two["page_key"].as_str().unwrap().to_owned();
    let two_version = two["version"].as_u64().unwrap();
    wait_shelf(&b, a.id, "both pages listed", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 2)
    })
    .await;
    let first = page_visit(&b, a.id, Some("one")).await;
    assert_eq!(first["sent"], "nearby");
    let second = page_visit(&b, a.id, Some("two")).await;
    assert_eq!(second["sent"], "nearby");
    let read = wait_page(&b, &two_key, "two").await;
    assert_eq!(read["version"], two_version);
    assert_eq!(read["html"], B64.encode(b"<p>second page</p>"));
    wait_shelf(&b, a.id, "second ask done", |s| {
        s.get("ask").is_none() && s["pages"][0]["have"] == two_version
    })
    .await;
    // Nothing of the first transfer stays behind on either side.
    wait_until_async(
        || async {
            incoming_visit_rows(&b).await.is_empty()
                && outgoing_visit_rows(&a).await.iter().all(|row| {
                    row.recipient != b.id
                        || !matches!(
                            row.state,
                            crate::items::OutgoingState::Waiting
                                | crate::items::OutgoingState::Sending
                        )
                })
        },
        "old visit transfer canceled on both sides",
    )
    .await;
    assert_eq!(item_list(&b, a.id).await["items"], json!([]));
    assert_eq!(item_list(&a, b.id).await["items"], json!([]));
    a.stop().await;
    b.stop().await;
}

pub(super) async fn wait_until_async<F, Fut>(mut check: F, what: &str)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    timeout(Duration::from_secs(20), async {
        while !check().await {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn same_ask_twice_does_not_restart_a_transfer() {
    // The visitor's own second tap is Fresh and sends nothing.
    let (mut a, mut b) = start_pair("SAA", "SAB").await;
    let _ = publish_shared(&a, "menu", b"<p>menu</p>").await;
    wait_shelf(&b, a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    ok_req(&a, Request::ContactBlock { contact: b.id }).await;
    let first = page_visit(&b, a.id, Some("menu")).await;
    assert_eq!(first["sent"], "nearby");
    let asked_ms = shelf(&b, a.id).await["ask"]["asked_ms"].as_u64().unwrap();
    let second = page_visit(&b, a.id, Some("menu")).await;
    assert_eq!(second["sent"], "fresh");
    let kept = shelf(&b, a.id).await;
    assert_eq!(kept["ask"]["asked_ms"], asked_ms);
    assert_eq!(kept["ask"]["label"], "menu");

    // The author's side: two asks for the same page and version make one transfer that goes on.
    let (mut c, mut d) = start_pair("SAC", "SAD").await;
    let published = publish_shared(&c, "menu", b"<p>menu</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    wait_shelf(&d, c.id, "list from C", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    let page_key: PageKey = key.parse().unwrap();
    deliver(
        &d,
        &c,
        Inner::PageAsk {
            label: Some(page_label("menu")),
            have: Some(0),
            ahead: false,
        },
    )
    .await;
    wait_until_async(
        || async { outgoing_visit_rows(&c).await.len() == 1 },
        "first visit item created",
    )
    .await;
    let first_row = outgoing_visit_rows(&c).await.remove(0);
    let heard = shelf(&d, c.id).await["heard_ms"].as_u64().unwrap();
    sleep(Duration::from_millis(5)).await;
    deliver(
        &d,
        &c,
        Inner::PageAsk {
            label: Some(page_label("menu")),
            have: Some(0),
            ahead: false,
        },
    )
    .await;
    wait_shelf(&d, c.id, "second ask answered", |s| {
        s["heard_ms"].as_u64().is_some_and(|h| h > heard)
    })
    .await;
    let rows = outgoing_visit_rows(&c).await;
    assert!(
        rows.is_empty()
            || (rows.len() == 1
                && rows[0].logical_id == first_row.logical_id
                && !rows[0].dropped
                && rows[0].meta.page().unwrap().page_key == page_key),
        "the same ask restarted a transfer: {rows:?}"
    );
    a.stop().await;
    b.stop().await;
    c.stop().await;
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn phone_without_page_key_answers_empty_list_and_is_silent_otherwise() {
    let (mut a, mut b, mut d) = (Peer::new("NPKA"), Peer::new("NPKB"), Peer::new("NPKD"));
    a.start_direct(&[&b], true).await;
    no_ahead(&a);
    d.start_direct(&[&b], true).await;
    no_ahead(&d);
    b.start_direct(&[&a, &d], true).await;
    no_ahead(&b);
    assert!(b.node().state.pages.page_key().is_none());
    // A contact's message alone makes no key and sends no claim.
    deliver(&a, &b, Inner::SessionAck {}).await;
    sleep(Duration::from_millis(200)).await;
    assert!(b.node().state.pages.page_key().is_none());
    let ask = page_visit(&a, b.id, None).await;
    assert_eq!(ask["sent"], "nearby");
    let listed = wait_shelf(&a, b.id, "empty list answer", |s| {
        s.get("ask").is_none() && s.get("heard_ms").is_some()
    })
    .await;
    let b_key = b
        .node()
        .state
        .pages
        .page_key()
        .expect("phone made a page key to answer");
    assert_eq!(listed["page_key"], b_key.to_string());
    assert_eq!(listed["pages"], json!([]));
    assert!(listed["heard_ms"].as_u64().is_some());
    // Making the key to answer does not make own claims go out to other contacts, nor
    // after a restart, until a page is made.
    deliver(&d, &b, Inner::SessionAck {}).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        d.node().state.pages.claim_state(&b_key),
        crate::pages::ClaimState::None
    );
    b.stop().await;
    b.start_direct(&[&a, &d], true).await;
    no_ahead(&b);
    deliver(&d, &b, Inner::SessionAck {}).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        d.node().state.pages.claim_state(&b_key),
        crate::pages::ClaimState::None
    );
    // Once a page is made, the claim goes out.
    let _ = publish_shared(&b, "menu", b"<p>now I have one</p>").await;
    wait_until_async(
        || async {
            d.node().state.pages.claim_state(&b_key) == crate::pages::ClaimState::Contact(b.id)
        },
        "claim after a page was made",
    )
    .await;
    a.stop().await;
    b.stop().await;
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn update_and_take_down_after_a_visit_go_to_chats_only() {
    let (mut a, mut b) = start_pair("UDA", "UDB").await;
    let first = publish_shared(&a, "menu", b"<p>v1</p>").await;
    let key = first["page_key"].as_str().unwrap().to_owned();
    let version1 = first["version"].as_u64().unwrap();
    wait_shelf(&b, a.id, "v1 listed", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    let _ = page_visit(&b, a.id, Some("menu")).await;
    wait_page(&b, &key, "menu").await;
    wait_shelf(&b, a.id, "ask done", |s| s.get("ask").is_none()).await;
    let events_before = b.events_named("item_received").len();

    // A new version goes to chats only: no chat row exists to this visitor.
    let second = ok_req(&a, publish_req(b"<p>v2</p>", "Title", "Aman", "menu", None)).await;
    let version2 = second["version"].as_u64().unwrap();
    assert!(version2 > version1);
    assert_eq!(second["sent"], json!([]));
    wait_shelf(&b, a.id, "v2 on list", |s| {
        s["pages"][0]["version"] == version2
    })
    .await;
    let read = wait_page(&b, &key, "menu").await;
    assert_eq!(
        read["version"], version1,
        "update is not loaded before a tap"
    );
    assert_eq!(shelf(&b, a.id).await["pages"][0]["have"], version1);
    assert_eq!(b.events_named("item_received").len(), events_before);
    assert_eq!(item_list(&a, b.id).await["items"], json!([]));

    // Take-down goes to chats only too; the list notice works on the visit copy.
    let gone = ok_req(
        &a,
        Request::PageTakeDown {
            label: "menu".into(),
        },
    )
    .await;
    let gone_version = gone["version"].as_u64().unwrap();
    assert_eq!(gone["sent"], json!([]));
    wait_shelf(&b, a.id, "gone notice on list", |s| {
        s["pages"][0]["gone"] == true && s["pages"][0]["version"] == gone_version
    })
    .await;
    wait_until_async(
        || async {
            let response = b
                .node()
                .request(Request::PageRead {
                    page_key: key.clone(),
                    label: "menu".into(),
                })
                .await;
            response.ok
                && response.result.as_ref().is_some_and(|r| {
                    r["present"] == true && r["gone"] == true && r["version"] == gone_version
                })
        },
        "take-down applied to the visit copy",
    )
    .await;
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: key.clone(),
            label: "menu".into(),
        },
    )
    .await;
    assert!(read.get("html").is_none());
    assert_eq!(b.events_named("item_received").len(), events_before);
    assert_eq!(item_list(&b, a.id).await["items"], json!([]));
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn restart_on_both_sides_with_an_open_ask() {
    let (mut a, mut b) = start_pair("RSA", "RSB").await;
    let published = publish_shared(&a, "menu", b"<p>restart</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    wait_shelf(&b, a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    // The author is off: the ask stays open, waiting.
    a.stop().await;
    let tap = page_visit(&b, a.id, Some("menu")).await;
    assert_eq!(tap["sent"], "waiting");
    let open = shelf(&b, a.id).await;
    assert_eq!(open["ask"]["label"], "menu");
    assert_eq!(open["ask"]["sent"], "waiting");
    b.stop().await;
    a.start_direct(&[&b], true).await;
    no_ahead(&a);
    b.start_direct(&[&a], true).await;
    no_ahead(&b);
    let restored = shelf(&b, a.id).await;
    assert_eq!(restored["ask"]["label"], "menu");
    assert_eq!(restored["ask"]["asked_ms"], open["ask"]["asked_ms"]);
    // No retry without a sealed message from the contact.
    sleep(Duration::from_millis(300)).await;
    assert!(outgoing_visit_rows(&a).await.is_empty());
    assert_eq!(
        ok_req(
            &b,
            Request::PageRead {
                page_key: key.clone(),
                label: "menu".into(),
            }
        )
        .await["present"],
        false
    );
    // The contact's next sealed message repeats the ask; the page arrives.
    deliver(&a, &b, Inner::SessionAck {}).await;
    let read = wait_page(&b, &key, "menu").await;
    assert_eq!(read["version"], version);
    let done = wait_shelf(&b, a.id, "ask done after retry", |s| {
        s.get("ask").is_none() && s["pages"][0]["have"] == version
    })
    .await;
    assert!(done.get("ask").is_none());
    a.stop().await;
    b.stop().await;
}

// ----- Engine, silence and floods -----

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn blocked_both_ways_removed_and_not_a_contact_get_silence() {
    // Blocked by the author: silence; blocked by the visitor: list, ask and visit copies go.
    let (mut a, mut b) = start_pair("BLA", "BLB").await;
    let published = publish_shared(&a, "menu", b"<p>blocked</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    wait_shelf(&b, a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    let _ = page_visit(&b, a.id, Some("menu")).await;
    wait_page(&b, &key, "menu").await;
    wait_shelf(&b, a.id, "ask done", |s| s.get("ask").is_none()).await;
    ok_req(&a, Request::ContactBlock { contact: b.id }).await;
    let heard = shelf(&b, a.id).await["heard_ms"].as_u64().unwrap();
    let later = page_visit(&b, a.id, Some("menu2")).await;
    assert_eq!(later["sent"], "nearby");
    sleep(Duration::from_millis(400)).await;
    let kept = shelf(&b, a.id).await;
    assert_eq!(kept["ask"]["label"], "menu2");
    assert_eq!(kept["ask"]["sent"], "nearby");
    assert!(kept["ask"].get("problem").is_none());
    assert_eq!(
        kept["heard_ms"].as_u64(),
        Some(heard),
        "blocked author answered"
    );
    // Blocking the author deletes the visit copy, list and ask at once.
    ok_req(&b, Request::ContactBlock { contact: a.id }).await;
    assert!(
        err_req(&b, Request::PageShelf { contact: a.id })
            .await
            .starts_with("page_bad_chat")
    );
    assert!(
        err_req(
            &b,
            Request::PageVisit {
                contact: a.id,
                label: Some("menu".into()),
            }
        )
        .await
        .starts_with("page_bad_chat")
    );
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: key.clone(),
            label: "menu".into(),
        },
    )
    .await;
    assert_eq!(read["present"], false, "visit copy removed on block");

    // Not a contact: page commands refuse with page_bad_chat.
    let (mut c, _d) = start_pair("BLC", "BLD").await;
    let stranger: NodeId = "ab".repeat(32).parse().unwrap();
    assert!(
        err_req(
            &c,
            Request::PageVisit {
                contact: stranger,
                label: None,
            }
        )
        .await
        .starts_with("page_bad_chat")
    );
    assert!(
        err_req(&c, Request::PageShelf { contact: stranger })
            .await
            .starts_with("page_bad_chat")
    );

    // Removed by the author: after the visitor leaves the contact list, asks get silence.
    let (mut e, mut f) = start_pair("BLE", "BLF").await;
    let published = publish_shared(&e, "menu", b"<p>removed</p>").await;
    let _ = published;
    wait_shelf(&f, e.id, "list from E", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    e.stop().await;
    // Restart the author without the visitor pinned.
    e.start_custom(vec![], vec![], true).await;
    no_ahead(&e);
    let heard = shelf(&f, e.id).await["heard_ms"].as_u64().unwrap();
    let ask = page_visit(&f, e.id, None).await;
    assert_eq!(ask["sent"], "nearby");
    sleep(Duration::from_millis(400)).await;
    let after = shelf(&f, e.id).await;
    assert_eq!(
        after["heard_ms"].as_u64(),
        Some(heard),
        "removed author answered"
    );
    assert!(after["ask"].is_object());

    // Removed by the visitor: forget clears the list, ask and visit copies; after the
    // contact is gone, page commands refuse with page_bad_chat.
    let (mut g, mut h) = start_pair("BLG", "BLH").await;
    let published = publish_shared(&g, "menu", b"<p>removed by visitor</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    wait_shelf(&h, g.id, "list from G", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    let _ = page_visit(&h, g.id, Some("menu")).await;
    wait_page(&h, &key, "menu").await;
    wait_shelf(&h, g.id, "ask done", |s| s.get("ask").is_none()).await;
    ok_req(&h, Request::ContactForget { contact: g.id }).await;
    let read = ok_req(
        &h,
        Request::PageRead {
            page_key: key.clone(),
            label: "menu".into(),
        },
    )
    .await;
    assert_eq!(read["present"], false, "visit copy removed on forget");
    assert!(h.node().state.pages.shelf(g.id, 0).page_key.is_none());
    assert!(h.node().state.pages.shelf(g.id, 0).ask.is_none());
    h.stop().await;
    h.start_custom(vec![], vec![], true).await;
    no_ahead(&h);
    assert!(
        err_req(&h, Request::PageShelf { contact: g.id })
            .await
            .starts_with("page_bad_chat")
    );
    assert!(
        err_req(
            &h,
            Request::PageVisit {
                contact: g.id,
                label: Some("menu".into()),
            }
        )
        .await
        .starts_with("page_bad_chat")
    );
    // Removed author also refuses its own page commands for that contact after restart.
    assert!(
        err_req(
            &e,
            Request::PageVisit {
                contact: f.id,
                label: None,
            }
        )
        .await
        .starts_with("page_bad_chat")
    );
    a.stop().await;
    b.stop().await;
    c.stop().await;
    e.stop().await;
    f.stop().await;
    g.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn unasked_wrong_label_and_wrong_key_visit_offers_leave_nothing() {
    let (mut a, mut b) = start_pair("WKA", "WKB").await;
    let published = publish_shared(&a, "menu", b"<p>real page</p>").await;
    let key: PageKey = published["page_key"].as_str().unwrap().parse().unwrap();
    wait_shelf(&b, a.id, "claim and list", |s| {
        s["page_key"] == published["page_key"]
            && s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    let author_events = b.events_named("item_received").len();
    // Unasked visit offer: no open ask, so it is dropped before row, key or fetch.
    let (wire, offer) = visit_offer(key, "menu", published["version"].as_u64().unwrap(), 1000);
    deliver(&a, &b, offer).await;
    sleep(Duration::from_millis(150)).await;
    assert!(b.node().state.item_keys.get(&wire).is_none());
    assert!(
        incoming_rows(&b)
            .await
            .iter()
            .all(|row| row.item_id != wire)
    );
    assert!(
        b.node()
            .state
            .pages
            .read(&key, &page_label("menu"))
            .unwrap()
            .page
            .is_none()
    );
    // Keep an ask open without the author answering, then send a wrong label and a wrong key.
    ok_req(&a, Request::ContactBlock { contact: b.id }).await;
    let _ = page_visit(&b, a.id, Some("menu")).await;
    wait_shelf(&b, a.id, "open ask for menu", |s| {
        s["ask"]["label"] == "menu"
    })
    .await;
    let (wire_label, wrong_label) =
        visit_offer(key, "guide", published["version"].as_u64().unwrap(), 1000);
    deliver(&a, &b, wrong_label).await;
    let other_key =
        PageKey::from_signing_key(&pathweft_core::SigningKey::from_seed([0x63; 32]).unwrap());
    let (wire_key, wrong_key) = visit_offer(
        other_key,
        "menu",
        published["version"].as_u64().unwrap(),
        1000,
    );
    deliver(&a, &b, wrong_key).await;
    sleep(Duration::from_millis(200)).await;
    assert!(b.node().state.item_keys.get(&wire_label).is_none());
    assert!(b.node().state.item_keys.get(&wire_key).is_none());
    let rows = incoming_rows(&b).await;
    assert!(
        rows.iter()
            .all(|row| row.item_id != wire_label && row.item_id != wire_key)
    );
    assert_eq!(incoming_visit_rows(&b).await.len(), 0);
    let ask = shelf(&b, a.id).await;
    assert_eq!(ask["ask"]["label"], "menu");
    assert!(
        ask["ask"].get("problem").is_none(),
        "a dropped offer must not set a problem"
    );
    assert_eq!(b.events_named("item_received").len(), author_events);
    assert!(
        b.node()
            .state
            .pages
            .read(&key, &page_label("guide"))
            .unwrap()
            .page
            .is_none()
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn author_limits_silence_the_31st_ask_and_the_13th_page() {
    // 31st ask in an hour: silence, also no list.
    let (mut a, mut b) = start_pair("L31A", "L31B").await;
    let _ = publish_shared(&a, "menu", b"<p>limits</p>").await;
    wait_shelf(&b, a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    for _ in 0..30 {
        let before = shelf(&b, a.id).await["heard_ms"].as_u64().unwrap();
        sleep(Duration::from_millis(5)).await;
        deliver(
            &b,
            &a,
            Inner::PageAsk {
                label: None,
                have: None,
                ahead: false,
            },
        )
        .await;
        wait_shelf(&b, a.id, "ask answer", |s| {
            s["heard_ms"].as_u64().is_some_and(|h| h > before)
        })
        .await;
    }
    let before = shelf(&b, a.id).await["heard_ms"].as_u64().unwrap();
    sleep(Duration::from_millis(5)).await;
    deliver(
        &b,
        &a,
        Inner::PageAsk {
            label: None,
            have: None,
            ahead: false,
        },
    )
    .await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        shelf(&b, a.id).await["heard_ms"].as_u64(),
        Some(before),
        "the 31st ask in an hour was answered"
    );

    // 13th page in an hour: silence, also no list; the first 12 are answered.
    let (mut c, mut d) = start_pair("L13C", "L13D").await;
    let published = publish_shared(&c, "menu", b"<p>pages</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    wait_shelf(&d, c.id, "list", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    for _ in 0..12 {
        let before = shelf(&d, c.id).await["heard_ms"].as_u64().unwrap();
        sleep(Duration::from_millis(5)).await;
        deliver(
            &d,
            &c,
            Inner::PageAsk {
                label: Some(page_label("menu")),
                have: Some(0),
                ahead: false,
            },
        )
        .await;
        wait_shelf(&d, c.id, "page ask answer", |s| {
            s["heard_ms"].as_u64().is_some_and(|h| h > before)
        })
        .await;
    }
    let before = shelf(&d, c.id).await["heard_ms"].as_u64().unwrap();
    sleep(Duration::from_millis(5)).await;
    deliver(
        &d,
        &c,
        Inner::PageAsk {
            label: Some(page_label("menu")),
            have: Some(0),
            ahead: false,
        },
    )
    .await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        shelf(&d, c.id).await["heard_ms"].as_u64(),
        Some(before),
        "the 13th page in an hour was answered"
    );
    // Any remaining items are only for this page; none of the 13th was made.
    for row in outgoing_visit_rows(&c).await {
        assert_eq!(row.meta.page().unwrap().page_key.to_string(), key);
    }
    a.stop().await;
    b.stop().await;
    c.stop().await;
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn eight_parallel_visit_items_drop_the_oldest_without_progress() {
    let mut author = Peer::new("EIGHTA");
    let mut visitors: Vec<Peer> = (0..9).map(|i| Peer::new(&format!("EIGHTV{i}"))).collect();
    let refs: Vec<&Peer> = visitors.iter().collect();
    author.start_direct(&refs, true).await;
    no_ahead(&author);
    for visitor in visitors.iter_mut() {
        visitor.start_direct(&[&author], true).await;
        no_ahead(visitor);
    }
    let published = publish_shared(&author, "menu", b"<p>eight</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    // Eight stalled visits: raw asks with no open ask on the visitor side, so the offer is
    // dropped there and each row stays running without progress.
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
    for row in outgoing_visit_rows(&author).await {
        assert_eq!(row.expiry_ms - row.created_ms, 24 * 60 * 60 * 1000);
    }
    // The ninth is a real visitor: list first, then tap the page.
    let ninth = &visitors[8];
    let _ = page_visit(ninth, author.id, None).await;
    wait_shelf(ninth, author.id, "ninth list", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    let tap = page_visit(ninth, author.id, Some("menu")).await;
    assert_eq!(tap["sent"], "nearby");
    let read = wait_page(ninth, &key, "menu").await;
    assert_eq!(read["version"], version);
    let first_visitor = visitors[0].id;
    wait_until_async(
        || async {
            outgoing_visit_rows(&author)
                .await
                .iter()
                .all(|row| row.recipient != first_visitor)
        },
        "the oldest without progress went",
    )
    .await;
    let rows = outgoing_visit_rows(&author).await;
    let running: Vec<_> = rows
        .iter()
        .filter(|row| {
            !row.dropped
                && matches!(
                    row.state,
                    crate::items::OutgoingState::Waiting | crate::items::OutgoingState::Sending
                )
        })
        .collect();
    assert!(running.len() <= 8, "at most eight visit items run at once");
    assert!(rows.len() <= 8, "the ninth replaced one: {rows:?}");
    author.stop().await;
    for visitor in visitors.iter_mut() {
        visitor.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn fifth_unanswered_internet_ask_waits_over_the_fake_store() {
    let mut lab = lab(("FIFTHA", "FIFTHB")).await;
    // The author is off: asks are written to the relay but never answered.
    lab.sa.stop().await;
    let mut sent = Vec::new();
    for i in 0..5 {
        let label = format!("p{i}");
        let result = page_visit(&lab.b, lab.a.id, Some(&label)).await;
        sent.push(result["sent"].as_str().unwrap().to_owned());
        let now_s = outbox::now_ms().unwrap() / 1000;
        wait_until(
            || lab.b.node().state.internet_sends(now_s).is_empty(),
            "internet send written",
        )
        .await;
        sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        &sent[..4],
        &["internet", "internet", "internet", "internet"]
    );
    assert_eq!(
        sent[4], "waiting",
        "the 5th unanswered internet ask goes out: {sent:?}"
    );
    let after = shelf(&lab.b, lab.a.id).await;
    assert_eq!(after["ask"]["label"], "p4");
    assert_eq!(after["ask"]["sent"], "waiting");
    // The earlier asks still wait at the relay: only four were queued.
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn taps_never_cause_the_peer_silent_warning() {
    let (mut a, mut b) = start_pair("SILA", "SILB").await;
    let _ = publish_shared(&a, "menu", b"<p>silence</p>").await;
    wait_shelf(&b, a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    // The author never answers.
    ok_req(&a, Request::ContactBlock { contact: b.id }).await;
    let mut sent = Vec::new();
    for i in 0..25 {
        let label = format!("p{i}");
        let result = page_visit(&b, a.id, Some(&label)).await;
        sent.push(result["sent"].as_str().unwrap().to_owned());
    }
    assert_eq!(sent.iter().filter(|s| *s == "nearby").count(), 4);
    assert_eq!(sent.iter().filter(|s| *s == "waiting").count(), 21);
    assert!(!peer_silent_flag(&b, a.id).await);
    assert!(b.events_named("peer_silent").is_empty());
    // Note: the 25 taps did not send 25 packets; only four unanswered asks left.
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn copies_off_list_deleted_chat_copies_stay_and_pass_on_removes_mark() {
    // A pins B; B pins C; C pins B.
    let (mut a, mut b, mut c) = (Peer::new("CPA"), Peer::new("CPB"), Peer::new("CPC"));
    a.start_direct(&[&b], true).await;
    no_ahead(&a);
    b.start_direct(&[&a, &c], true).await;
    no_ahead(&b);
    c.start_direct(&[&b], true).await;
    no_ahead(&c);
    let visitonly = publish_shared(&a, "visitonly", b"<p>visit only</p>").await;
    let chatpage = publish_shared(&a, "chatpage", b"<p>chat page</p>").await;
    let passed = publish_shared(&a, "passed", b"<p>passed on</p>").await;
    wait_shelf(&b, a.id, "three pages listed", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 3)
    })
    .await;
    let keys = [
        visitonly["page_key"].as_str().unwrap().to_owned(),
        chatpage["page_key"].as_str().unwrap().to_owned(),
        passed["page_key"].as_str().unwrap().to_owned(),
    ];
    for label in ["visitonly", "chatpage", "passed"] {
        let _ = page_visit(&b, a.id, Some(label)).await;
        wait_page(
            &b,
            &keys[["visitonly", "chatpage", "passed"]
                .iter()
                .position(|l| *l == label)
                .unwrap()],
            label,
        )
        .await;
        wait_shelf(&b, a.id, "ask done", |s| s.get("ask").is_none()).await;
    }
    assert!(
        b.node()
            .state
            .pages
            .is_visit(&keys[0].parse().unwrap(), &page_label("visitonly"))
    );
    // Getting chatpage in a chat removes its visit mark; passing passed on removes B's mark.
    ok_req(
        &a,
        Request::PageSend {
            page_key: keys[1].clone(),
            label: "chatpage".into(),
            contact: Some(b.id),
            group: None,
        },
    )
    .await;
    wait_until_async(
        || async {
            !b.node()
                .state
                .pages
                .is_visit(&keys[1].parse().unwrap(), &page_label("chatpage"))
        },
        "chat copy clears visit mark",
    )
    .await;
    ok_req(
        &b,
        Request::PageSend {
            page_key: keys[2].clone(),
            label: "passed".into(),
            contact: Some(c.id),
            group: None,
        },
    )
    .await;
    wait_page(&c, &keys[2], "passed").await;
    assert!(
        !b.node()
            .state
            .pages
            .is_visit(&keys[2].parse().unwrap(), &page_label("passed"))
    );
    // Stopping all three: the visit-only copy goes, chat copies stay.
    for label in ["visitonly", "chatpage", "passed"] {
        ok_req(
            &a,
            Request::PageShare {
                label: label.into(),
                on: false,
            },
        )
        .await;
    }
    wait_shelf(&b, a.id, "empty list", |s| {
        s["pages"].as_array().is_some_and(|p| p.is_empty())
    })
    .await;
    wait_read_absent(&b, &keys[0], "visitonly").await;
    assert_eq!(
        ok_req(
            &b,
            Request::PageRead {
                page_key: keys[1].clone(),
                label: "chatpage".into(),
            }
        )
        .await["present"],
        true,
        "chat copy stays"
    );
    assert_eq!(
        ok_req(
            &b,
            Request::PageRead {
                page_key: keys[2].clone(),
                label: "passed".into(),
            }
        )
        .await["present"],
        true,
        "passed-on copy stays on B"
    );
    assert_eq!(
        ok_req(
            &c,
            Request::PageRead {
                page_key: keys[2].clone(),
                label: "passed".into(),
            }
        )
        .await["present"],
        true,
        "passed-on copy stays on C"
    );
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
pub(super) async fn author_folder_and_events_never_record_who_asked() {
    let (mut a, mut b) = start_pair("PVA", "PVB").await;
    let published = publish_shared(&a, "menu", b"<p>private ask</p>").await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    wait_shelf(&b, a.id, "list", |s| {
        s["pages"].as_array().is_some_and(|p| p.len() == 1)
    })
    .await;
    // Files that already mention the visitor because we are contacts stay; no new one may.
    let allowed = files_mentioning(&a.dir.0, b.id);
    let events_before = a.events_named("pages_changed").len();
    let _ = page_visit(&b, a.id, None).await;
    wait_shelf(&b, a.id, "list answer", |s| {
        s["heard_ms"].as_u64().is_some()
    })
    .await;
    let _ = page_visit(&b, a.id, Some("menu")).await;
    wait_page(&b, &key, "menu").await;
    wait_shelf(&b, a.id, "ask done", |s| s.get("ask").is_none()).await;
    sleep(Duration::from_millis(200)).await;
    let now = files_mentioning(&a.dir.0, b.id);
    let new_files: Vec<_> = now.iter().filter(|path| !allowed.contains(path)).collect();
    assert!(
        new_files.is_empty(),
        "author files name the visitor after a visit: {new_files:?}"
    );
    // The author's own screen data and events never name who asked.
    let list = ok_req(
        &a,
        Request::PageList {
            start: 0,
            limit: None,
        },
    )
    .await;
    assert!(!list.to_string().contains(&b.id.to_string()));
    let new_events: Vec<Value> = a
        .events_named("pages_changed")
        .into_iter()
        .skip(events_before)
        .collect();
    for event in new_events {
        assert!(!event.to_string().contains(&b.id.to_string()), "{event}");
    }
    a.stop().await;
    b.stop().await;
}
