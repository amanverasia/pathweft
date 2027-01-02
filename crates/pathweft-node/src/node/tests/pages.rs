//! E-142 PAGES tests: engine owner commands, store rules and events
//! (docs/pages-design.md parts A, B, C and F).
use super::group_messages::{group_of, request as group_request};
use super::*;
use crate::AppOperation;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use pathweft_core::{ItemRefuseReason, ItemWantStatus, PageHeader};
use sha2::Digest;

async fn start_peer(name: &str) -> Peer {
    let mut peer = Peer::new(name);
    peer.start(&[], &[]).await;
    peer
}

async fn ok_req(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

async fn err_req(peer: &Peer, request: Request) -> String {
    let response = peer.node().request(request).await;
    assert!(!response.ok, "request unexpectedly succeeded");
    response.error.unwrap_or_default()
}

fn publish_req(html: &[u8], title: &str, name: &str, label: &str) -> Request {
    Request::PagePublish {
        label: label.to_owned(),
        title: title.to_owned(),
        name: name.to_owned(),
        end_ms: 0,
        html: B64.encode(html),
        contact: None,
        group: None,
        share: None,
    }
}

#[tokio::test]
async fn publish_read_list_report_replace_and_delete() {
    let mut peer = start_peer("PG_OWN").await;
    let html = b"<p>Hello page</p>";
    let published = ok_req(&peer, publish_req(html, "Hello", "Aman", "")).await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    assert_eq!(key.len(), 64);
    assert_eq!(published["label"], "");
    assert_eq!(published["title"], Value::Null);
    assert_eq!(published["size"], html.len());
    assert_eq!(
        published["html_sha256"],
        hex::encode(sha2::Sha256::digest(html))
    );
    assert_eq!(published["sent"], json!([]));
    let version = published["version"].as_u64().unwrap();
    let publish_ms = published["publish_ms"].as_u64().unwrap();
    assert_eq!(version, publish_ms);
    assert!(version >= 1);
    let header_bytes = B64.decode(published["header"].as_str().unwrap()).unwrap();
    let header = PageHeader::decode_verified(&header_bytes).unwrap();
    assert_eq!(header.page_version, version);
    assert_eq!(header.title, "Hello");
    let page_revision = published["page_revision"].as_u64().unwrap();

    let read = ok_req(
        &peer,
        Request::PageRead {
            page_key: key.clone(),
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["present"], true);
    assert_eq!(read["blocked"], false);
    assert_eq!(read["own"], true);
    assert_eq!(read["gone"], false);
    assert_eq!(read["title"], "Hello");
    assert_eq!(read["name"], "Aman");
    assert_eq!(read["size"], html.len());
    assert_eq!(read["claim"], "none");
    assert_eq!(read.get("claim_contact"), None);
    assert_eq!(
        read.get("claim_name"),
        None,
        "no claim_name field is ever sent"
    );
    assert_eq!(read["conflict"], false);
    assert_eq!(B64.decode(read["html"].as_str().unwrap()).unwrap(), html);
    assert_eq!(read["page_revision"], page_revision);
    assert_eq!(read.get("sender"), None);

    // A second version replaces the first; the counter only goes up.
    let second = ok_req(&peer, publish_req(b"<p>Second</p>", "Second", "Aman", "")).await;
    assert!(second["version"].as_u64().unwrap() > version);
    assert!(second["page_revision"].as_u64().unwrap() > page_revision);

    // Another label lives beside the home page.
    let menu = ok_req(&peer, publish_req(b"<p>Menu</p>", "Menu", "", "menu-1")).await;
    assert_eq!(menu["label"], "menu-1");
    assert_eq!(menu["page_key"], key);

    let list = ok_req(
        &peer,
        Request::PageList {
            start: 0,
            limit: None,
        },
    )
    .await;
    assert_eq!(list["total"], 2);
    let rows = list["pages"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["label"], "menu-1");
    assert_eq!(rows[1]["title"], "Second");
    for row in rows {
        assert_eq!(row["page_key"], key);
        assert_eq!(row["blocked"], false);
        assert_eq!(row["conflict"], false);
        assert_eq!(row["own"], true);
        assert_eq!(row["claim"], "none");
        assert!(row["size"].as_u64().is_some());
    }
    let paged = ok_req(
        &peer,
        Request::PageList {
            start: 1,
            limit: Some(0),
        },
    )
    .await;
    assert_eq!(paged["pages"].as_array().unwrap().len(), 1);

    let report = ok_req(
        &peer,
        Request::PageReportText {
            page_key: key.clone(),
            label: "menu-1".into(),
        },
    )
    .await;
    assert_eq!(report["page_key"], key);
    assert_eq!(report["label"], "menu-1");
    assert_eq!(report["version"], menu["version"]);
    let text = report["text"].as_str().unwrap();
    assert!(text.contains("Menu"), "{text}");
    assert!(text.contains(&key), "{text}");
    assert!(text.contains("Claim: none"), "{text}");
    assert!(
        text.contains(&menu["html_sha256"].as_str().unwrap().to_owned()),
        "{text}"
    );

    let deleted = ok_req(
        &peer,
        Request::PageDelete {
            page_key: key.clone(),
            label: "menu-1".into(),
        },
    )
    .await;
    assert_eq!(deleted["deleted"], 1);
    assert_eq!(deleted["freed"], b"<p>Menu</p>".len());
    let read_gone = ok_req(
        &peer,
        Request::PageRead {
            page_key: key.clone(),
            label: "menu-1".into(),
        },
    )
    .await;
    assert_eq!(read_gone["present"], false);
    assert_eq!(read_gone["blocked"], false);
    assert_eq!(read_gone.get("html"), None);
    assert_eq!(
        err_req(
            &peer,
            Request::PageDelete {
                page_key: key.clone(),
                label: "menu-1".into(),
            }
        )
        .await,
        "page_not_found: no such page"
    );
    assert!(
        err_req(
            &peer,
            Request::PageReportText {
                page_key: key,
                label: "menu-1".into(),
            }
        )
        .await
        .starts_with("page_not_found")
    );
    peer.stop().await;
}

#[tokio::test]
async fn publish_and_page_errors_are_refused_with_contract_prefixes() {
    let mut peer = start_peer("PG_ERR").await;
    let html = b"<p>x</p>";
    assert!(
        err_req(&peer, publish_req(html, "Title", "", "Bad"))
            .await
            .starts_with("page_bad_label")
    );
    assert!(
        err_req(&peer, publish_req(html, "", "", ""))
            .await
            .starts_with("page_bad_title")
    );
    assert!(
        err_req(&peer, publish_req(html, "Title", "✓ Aman", ""))
            .await
            .starts_with("page_bad_name")
    );
    let too_large = vec![b'a'; pathweft_core::page::MAX_PAGE_HTML_BYTES + 1];
    assert!(
        err_req(&peer, publish_req(&too_large, "Title", "", ""))
            .await
            .starts_with("page_too_large")
    );
    let mut empty = publish_req(html, "Title", "", "");
    if let Request::PagePublish { html, .. } = &mut empty {
        *html = String::new();
    }
    assert!(err_req(&peer, empty).await.starts_with("page_bad_request"));
    let mut bad_b64 = publish_req(html, "Title", "", "");
    if let Request::PagePublish { html, .. } = &mut bad_b64 {
        *html = "not base64!".into();
    }
    assert!(
        err_req(&peer, bad_b64)
            .await
            .starts_with("page_bad_request")
    );
    // end_ms must be 0 or later than the computed publish time.
    let mut bad_end = publish_req(html, "Title", "", "");
    if let Request::PagePublish { end_ms, .. } = &mut bad_end {
        *end_ms = 1;
    }
    assert!(err_req(&peer, bad_end).await.starts_with("page_bad_header"));
    // Exactly one of contact or group, and the chat must exist.
    let other = Peer::new("PG_OTHER");
    let mut both = publish_req(html, "Title", "", "");
    if let Request::PagePublish { contact, group, .. } = &mut both {
        *contact = Some(other.id);
        *group = Some(other.id);
    }
    assert!(err_req(&peer, both).await.starts_with("page_bad_chat"));
    let mut stranger = publish_req(html, "Title", "", "");
    if let Request::PagePublish { contact, .. } = &mut stranger {
        *contact = Some(other.id);
    }
    assert!(err_req(&peer, stranger).await.starts_with("page_bad_chat"));
    // Bad page keys and labels on read/delete/block.
    assert!(
        err_req(
            &peer,
            Request::PageRead {
                page_key: "zz".into(),
                label: String::new(),
            }
        )
        .await
        .starts_with("page_bad_request")
    );
    assert!(
        err_req(
            &peer,
            Request::PageRead {
                page_key: "11".repeat(32),
                label: "no/slash".into(),
            }
        )
        .await
        .starts_with("page_bad_label")
    );
    assert!(
        err_req(
            &peer,
            Request::PageBlock {
                page_key: "AB".repeat(32),
            }
        )
        .await
        .starts_with("page_bad_request")
    );
    // Take-down of a page never published here is not found.
    assert!(
        err_req(
            &peer,
            Request::PageTakeDown {
                label: "none".into()
            }
        )
        .await
        .starts_with("page_not_found")
    );
    peer.stop().await;
}

#[tokio::test]
async fn block_is_by_author_page_key_and_unblock_does_not_restore() {
    let mut peer = start_peer("PG_BLOCK").await;
    let home = ok_req(&peer, publish_req(b"<p>home</p>", "Home", "", "")).await;
    let key = home["page_key"].as_str().unwrap().to_owned();
    ok_req(&peer, publish_req(b"<p>menu</p>", "Menu", "", "menu")).await;
    let space = ok_req(&peer, Request::PageSpace {}).await;
    assert_eq!(space["count"], 2);
    assert_eq!(space["limit"], 16_777_216);
    assert_eq!(space["count_limit"], 256);
    assert_eq!(space["html_limit"], 65_536);
    assert_eq!(space["blocks_limit"], 512);

    let blocked = ok_req(
        &peer,
        Request::PageBlock {
            page_key: key.clone(),
        },
    )
    .await;
    assert_eq!(blocked["blocked"], true);
    let blocks = ok_req(&peer, Request::PageBlocks {}).await;
    assert_eq!(blocks["blocks"], json!([key]));
    assert_eq!(blocks["total"], 1);
    let space = ok_req(&peer, Request::PageSpace {}).await;
    assert_eq!(space["count"], 0);
    assert_eq!(space["used"], 0);
    assert_eq!(space["blocks"], 1);
    let read = ok_req(
        &peer,
        Request::PageRead {
            page_key: key.clone(),
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["present"], false);
    assert_eq!(read["blocked"], true);
    assert!(
        err_req(&peer, publish_req(b"<p>new</p>", "New", "", ""))
            .await
            .starts_with("page_blocked")
    );
    // A failed publish must not have consumed a version or left a page.
    let unblocked = ok_req(
        &peer,
        Request::PageUnblock {
            page_key: key.clone(),
        },
    )
    .await;
    assert_eq!(unblocked["blocked"], false);
    let blocks = ok_req(&peer, Request::PageBlocks {}).await;
    assert_eq!(blocks["total"], 0);
    let after = ok_req(&peer, Request::PageSpace {}).await;
    assert_eq!(after["count"], 0);
    let republished = ok_req(&peer, publish_req(b"<p>back</p>", "Back", "", "")).await;
    assert!(republished["version"].as_u64().unwrap() > home["version"].as_u64().unwrap());
    peer.stop().await;
}

#[tokio::test]
async fn take_down_keeps_notice_and_counter() {
    let mut peer = start_peer("PG_DOWN").await;
    let live = ok_req(&peer, publish_req(b"<p>live</p>", "Live", "Aman", "")).await;
    let key = live["page_key"].as_str().unwrap().to_owned();
    let gone = ok_req(
        &peer,
        Request::PageTakeDown {
            label: String::new(),
        },
    )
    .await;
    assert_eq!(gone["size"], 0);
    assert_eq!(gone["html_sha256"], "0".repeat(64));
    assert!(gone["version"].as_u64().unwrap() > live["version"].as_u64().unwrap());
    let read = ok_req(
        &peer,
        Request::PageRead {
            page_key: key.clone(),
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["present"], true);
    assert_eq!(read["gone"], true);
    assert_eq!(read["size"], 0);
    assert_eq!(read.get("html"), None);
    assert_eq!(read["title"], "Live");
    // A newer live version after a take-down is allowed and keeps the counter moving.
    let back = ok_req(&peer, publish_req(b"<p>new</p>", "Back", "Aman", "")).await;
    assert_eq!(back["page_key"], key);
    assert!(back["version"].as_u64().unwrap() > gone["version"].as_u64().unwrap());
    let read = ok_req(
        &peer,
        Request::PageRead {
            page_key: key,
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["gone"], false);
    peer.stop().await;
}

#[tokio::test]
async fn page_revision_starts_high_and_pages_changed_is_coalesced() {
    let mut peer = start_peer("PG_REV").await;
    let revision = ok_req(&peer, Request::PageRevision {}).await["revision"]
        .as_u64()
        .unwrap();
    assert!((1 << 61..(1 << 63)).contains(&revision));
    let before = peer.events_named("pages_changed").len();
    // A burst of changes within one window: the latest revision is delivered, at most two
    // events in the window.
    for step in 1..=10_u64 {
        peer.node()
            .state
            .pages_changed(revision.saturating_add(step));
    }
    sleep(Duration::from_millis(750)).await;
    let events = peer.events_named("pages_changed");
    let new_events = &events[before..];
    assert!(
        new_events.len() <= 2,
        "{} pages_changed events in a burst",
        new_events.len()
    );
    assert!(!new_events.is_empty());
    let last = new_events.last().unwrap();
    assert_eq!(last["details"]["revision"], revision + 10);
    assert_eq!(last["details"].as_object().unwrap().len(), 1);
    peer.stop().await;
}

#[test]
fn page_commands_are_owner_only_and_refuse_unknown_fields() {
    let key = "11".repeat(32);
    for (command, payload) in [
        (
            "page_publish",
            json!({"command": "page_publish", "title": "T", "html": "PHA+"}),
        ),
        ("page_take_down", json!({"command": "page_take_down"})),
        (
            "page_send",
            json!({"command": "page_send", "page_key": key, "label": ""}),
        ),
        (
            "page_read",
            json!({"command": "page_read", "page_key": key, "label": ""}),
        ),
        ("page_list", json!({"command": "page_list"})),
        (
            "page_share",
            json!({"command": "page_share", "label": "", "on": true}),
        ),
        (
            "page_shelf",
            json!({"command": "page_shelf", "contact": "22".repeat(32)}),
        ),
        (
            "page_delete",
            json!({"command": "page_delete", "page_key": key, "label": ""}),
        ),
        (
            "page_block",
            json!({"command": "page_block", "page_key": key}),
        ),
        (
            "page_unblock",
            json!({"command": "page_unblock", "page_key": key}),
        ),
        ("page_blocks", json!({"command": "page_blocks"})),
        ("page_space", json!({"command": "page_space"})),
        ("page_revision", json!({"command": "page_revision"})),
        (
            "page_report_text",
            json!({"command": "page_report_text", "page_key": key, "label": ""}),
        ),
    ] {
        assert!(
            serde_json::from_value::<AppOperation>(payload.clone()).is_err(),
            "{command} must not be an app operation"
        );
        assert!(
            serde_json::from_value::<Request>(payload).is_ok(),
            "{command} must parse as an owner request"
        );
    }
    assert!(
        serde_json::from_str::<Request>(r#"{"command":"page_space","extra":1}"#).is_err(),
        "unknown fields are refused"
    );
    assert!(
        serde_json::from_str::<Request>(
            r#"{"command":"page_publish","label":null,"title":"T","html":"PHA+"}"#
        )
        .is_err(),
        "optional fields are absent, never null"
    );
    assert!(
        serde_json::from_str::<Request>(
            r#"{"command":"page_publish","label":"home","title":"T","html":"PHA+"}"#
        )
        .is_ok(),
        "optional fields may be absent"
    );
}

async fn item_rows(peer: &Peer, contact: NodeId) -> Value {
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

async fn wait_incoming_page(peer: &Peer, contact: NodeId, label: &str) -> Value {
    timeout(Duration::from_secs(30), async {
        loop {
            let list = item_rows(peer, contact).await;
            if let Some(row) = list["items"].as_array().unwrap().iter().find(|row| {
                row["own"] == false
                    && row["kind"] == "page"
                    && row["state"] == "received"
                    && row["label"] == label
            }) {
                let key = row["page_key"].as_str().unwrap().to_owned();
                let response = peer
                    .node()
                    .request(Request::PageRead {
                        page_key: key,
                        label: label.to_owned(),
                    })
                    .await;
                if response.ok
                    && response
                        .result
                        .as_ref()
                        .is_some_and(|read| read["present"] == true)
                {
                    return row.clone();
                }
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("incoming page {label} never reached"))
}

async fn wait_own_item(peer: &Peer, contact: NodeId, id: Uuid, state: &str) -> Value {
    timeout(Duration::from_secs(30), async {
        loop {
            let list = item_rows(peer, contact).await;
            if let Some(row) = list["items"].as_array().unwrap().iter().find(|row| {
                row["id"].as_str() == Some(id.to_string().as_str())
                    && row["own"] == true
                    && row["state"].as_str() == Some(state)
            }) {
                return row.clone();
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("own item {state} never reached"))
}

#[tokio::test(flavor = "multi_thread")]
async fn page_send_reaches_a_contact_stores_and_lists_the_bubble_row() {
    let (mut a, mut b) = (Peer::new("PGA"), Peer::new("PGB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let html = b"<h1>Menu</h1><p>Tea</p>";
    let published = ok_req(&a, publish_req(html, "Tea menu", "Aman", "menu")).await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    // Publish directly to one chat carries the same page and reports sent.
    let second = ok_req(
        &a,
        Request::PagePublish {
            label: "about".into(),
            title: "About".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(b"<p>About</p>"),
            contact: Some(b.id),
            group: None,
            share: None,
        },
    )
    .await;
    assert_eq!(second["sent"].as_array().unwrap().len(), 1);
    assert_eq!(second["sent"][0]["contact"], json!(b.id));
    let second_row = wait_incoming_page(&b, a.id, "about").await;
    assert_eq!(second_row["kind"], "page");
    assert_eq!(second_row["page_key"], second["page_key"]);
    assert_eq!(second_row["label"], "about");
    assert_eq!(second_row["version"], second["version"]);
    assert_eq!(second_row["gone"], false);
    let read_second = ok_req(
        &b,
        Request::PageRead {
            page_key: second["page_key"].as_str().unwrap().to_owned(),
            label: "about".into(),
        },
    )
    .await;
    assert_eq!(read_second["present"], true);
    assert_eq!(read_second["own"], false);
    assert_eq!(read_second["title"], "About");
    assert_eq!(
        B64.decode(read_second["html"].as_str().unwrap()).unwrap(),
        b"<p>About</p>"
    );

    // Pass the stored menu page on to B unchanged.
    let sent = ok_req(
        &a,
        Request::PageSend {
            page_key: key.clone(),
            label: "menu".into(),
            contact: Some(b.id),
            group: None,
        },
    )
    .await;
    assert!(sent["id"].as_str().is_some());
    let row = wait_incoming_page(&b, a.id, "menu").await;
    assert_eq!(row["kind"], "page");
    assert_eq!(row["page_key"], key);
    assert_eq!(row["label"], "menu");
    assert_eq!(row["version"], version);
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: key.clone(),
            label: "menu".into(),
        },
    )
    .await;
    assert_eq!(read["present"], true);
    assert_eq!(read["own"], false);
    assert_eq!(read["title"], "Tea menu");
    assert_eq!(read["name"], "Aman");
    assert_eq!(B64.decode(read["html"].as_str().unwrap()).unwrap(), html);
    // The bubble row carries the page extras, never the title or HTML.
    let item_id: Uuid = sent["id"].as_str().unwrap().parse().unwrap();
    let own = wait_own_item(&a, b.id, item_id, "sent").await;
    assert_eq!(own["id"], json!(item_id));
    assert_eq!(own["kind"], "page");
    assert_eq!(own["page_key"], key);
    assert_eq!(own["label"], "menu");
    assert_eq!(own["version"], version);
    // The page bytes travel in the thumbnail (header) and data (HTML) slots.
    let header = ok_req(
        &b,
        Request::ItemRead {
            id: row["id"].as_str().unwrap().parse().unwrap(),
            part: "thumbnail".into(),
            offset: 0,
            max: None,
        },
    )
    .await;
    let header_bytes = B64.decode(header["bytes"].as_str().unwrap()).unwrap();
    let parsed = PageHeader::decode_verified(&header_bytes).unwrap();
    assert_eq!(parsed.page_key.to_string(), key);
    let data = ok_req(
        &b,
        Request::ItemRead {
            id: row["id"].as_str().unwrap().parse().unwrap(),
            part: "data".into(),
            offset: 0,
            max: None,
        },
    )
    .await;
    assert_eq!(B64.decode(data["bytes"].as_str().unwrap()).unwrap(), html);
    let arrived = b.events_named("item_received");
    assert!(
        arrived
            .iter()
            .any(|event| event["details"]["kind"] == "page"
                && event["details"]["contact"] == json!(a.id))
    );
    for event in arrived {
        let text = event.to_string();
        assert!(!text.contains("Tea menu"), "{text}");
        assert!(!text.contains("<h1>"), "{text}");
    }
    assert!(!b.events_named("pages_changed").is_empty());
    let can = ok_req(
        &b,
        Request::ItemCanSend {
            contact: Some(a.id),
            group: None,
            kind: "page".into(),
        },
    )
    .await;
    assert!(can["kinds"].as_array().unwrap().contains(&json!("page")));
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn group_page_reaches_every_member_with_a_group_row() {
    let (mut a, mut b, mut c) = (Peer::new("GPGA"), Peer::new("GPGB"), Peer::new("GPGC"));
    a.start_direct(&[&b, &c], true).await;
    b.start_direct(&[&a, &c], true).await;
    c.start_direct(&[&a, &b], true).await;
    let group = group_of(&a, &[&b, &c]).await;
    let html = b"<h1>Group page</h1>";
    let published = group_request(
        &a,
        Request::PagePublish {
            label: "trip".into(),
            title: "Trip".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(html),
            contact: None,
            group: Some(group),
            share: None,
        },
    )
    .await;
    assert_eq!(published["sent"].as_array().unwrap().len(), 1);
    assert_eq!(published["sent"][0]["group"], json!(group));
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version = published["version"].as_u64().unwrap();
    let logical: Uuid = published["sent"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    for peer in [&b, &c] {
        let row = timeout(Duration::from_secs(60), async {
            loop {
                let response = peer
                    .node()
                    .request(Request::ItemList {
                        contact: None,
                        group: Some(group),
                        start: 0,
                        limit: None,
                    })
                    .await;
                if response.ok
                    && let Some(row) = response.result.unwrap()["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|row| {
                            row["own"] == false
                                && row["kind"] == "page"
                                && row["state"] == "received"
                                && row["label"] == "trip"
                        })
                    && matches!(
                        peer.node()
                            .request(Request::PageRead {
                                page_key: key.clone(),
                                label: "trip".into(),
                            })
                            .await,
                        response if response.ok
                            && response
                                .result
                                .as_ref()
                                .is_some_and(|read| read["present"] == true)
                    )
                {
                    return row.clone();
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("group member never received the page");
        assert_eq!(row["page_key"], key);
        assert_eq!(row["version"], version);
        assert_eq!(row["gone"], false);
        let read = ok_req(
            peer,
            Request::PageRead {
                page_key: key.clone(),
                label: "trip".into(),
            },
        )
        .await;
        assert_eq!(read["present"], true);
        assert_eq!(read["own"], false);
        assert_eq!(read["title"], "Trip");
        assert_eq!(B64.decode(read["html"].as_str().unwrap()).unwrap(), html);
        let arrived = peer.events_named("item_received");
        assert!(
            arrived.iter().any(|event| {
                event["details"]["kind"] == "page"
                    && event["details"]["group"] == json!(group)
                    && event["details"].get("contact").is_none()
            }),
            "{arrived:?}"
        );
        for event in arrived {
            let text = event.to_string();
            assert!(!text.contains("Group page"), "{text}");
            assert!(!text.contains("<h1>"), "{text}");
        }
    }
    // The author sees one own group row with both members served.
    let own = timeout(Duration::from_secs(60), async {
        loop {
            let response = a
                .node()
                .request(Request::ItemList {
                    contact: None,
                    group: Some(group),
                    start: 0,
                    limit: None,
                })
                .await;
            if response.ok
                && let Some(row) = response.result.unwrap()["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| {
                        row["id"].as_str() == Some(logical.to_string().as_str())
                            && row["state"] == "sent"
                    })
            {
                return row.clone();
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("own group page row never reached sent");
    assert_eq!(own["recipients_sent"], 2);
    assert_eq!(own["kind"], "page");
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn blocked_page_key_offer_is_dropped_silently_whatever_the_sender() {
    let (mut a, mut b) = (Peer::new("PBA"), Peer::new("PBB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let published = ok_req(&a, publish_req(b"<p>Hidden</p>", "Hidden", "", "")).await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    ok_req(
        &b,
        Request::PageBlock {
            page_key: key.clone(),
        },
    )
    .await;
    let sent = ok_req(
        &a,
        Request::PageSend {
            page_key: key.clone(),
            label: String::new(),
            contact: Some(b.id),
            group: None,
        },
    )
    .await;
    assert!(sent["id"].as_str().is_some());
    sleep(Duration::from_millis(900)).await;
    assert!(
        item_rows(&b, a.id).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["own"] == true),
        "no incoming row for a blocked page key"
    );
    assert!(
        b.events_named("item_received")
            .iter()
            .all(|event| event["details"]["kind"] != "page")
    );
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: key.clone(),
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["present"], false);
    assert_eq!(read["blocked"], true);
    // B cannot pass on a blocked key either.
    assert!(
        err_req(
            &b,
            Request::PageSend {
                page_key: key,
                label: String::new(),
                contact: Some(a.id),
                group: None,
            }
        )
        .await
        .starts_with("page_blocked")
    );
    a.stop().await;
    b.stop().await;
}

async fn sealed_message(a: &Peer, b: &Peer, inner: Inner) -> pathweft_core::Envelope {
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

#[tokio::test(flavor = "multi_thread")]
async fn page_from_the_future_fails_with_reason_page_future_and_stores_nothing() {
    let (mut a, mut b) = (Peer::new("PFA"), Peer::new("PFB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let now = crate::node::items::item_now_ms();
    let future = now + pathweft_core::page::PAGE_FUTURE_MS + 10_000;
    let signer = pathweft_core::SigningKey::from_seed([0x77; 32]).unwrap();
    let label = pathweft_core::PageLabel::home();
    let header = PageHeader::sign(
        &signer, &label, future, future, 0, true, "Future", "", 0, [0; 32],
    )
    .unwrap();
    let header_bytes = header.bytes().to_vec();
    let hash = pathweft_core::item_hash(&header_bytes);
    let key = [9_u8; 32];
    let wire = Uuid::new_v4();
    let offer = Inner::ItemOffer {
        item_id: wire,
        item_kind: pathweft_core::ItemKind::Page,
        group_id: None,
        total_len: header_bytes.len() as u32,
        piece_size: pathweft_core::ITEM_PIECE_BYTES as u32,
        piece_count: 1,
        hash,
        expiry_ms: now + 60 * 60 * 1000,
        sent_at_ms: now,
        key,
        photo: None,
        voice: None,
        duration_ms: None,
        codec: None,
        page: Some(pathweft_core::PageMeta {
            header_len: header_bytes.len() as u32,
            page_key: header.page_key,
            label: label.clone(),
            version: future,
            gone: true,
            visit: false,
        }),
        store: None,
    };
    let packet = sealed_message(&a, &b, offer).await;
    let _ = b.node().state.received(packet).await;
    timeout(Duration::from_secs(10), async {
        loop {
            if item_rows(&b, a.id).await["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["kind"] == "page")
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("page offer row accepted");
    let sealed = pathweft_core::seal_item_piece(
        &key,
        &wire,
        0,
        1,
        header_bytes.len() as u32,
        &hash,
        &header_bytes,
    )
    .unwrap();
    let piece = a
        .node()
        .state
        .identity
        .seal(
            b.key,
            Payload::ItemPiece {
                item_id: wire,
                index: 0,
                data: pathweft_core::encode_item_piece(&sealed),
            },
        )
        .unwrap();
    let _ = b.node().state.received(piece).await;
    let row = timeout(Duration::from_secs(20), async {
        loop {
            let list = item_rows(&b, a.id).await;
            if let Some(row) = list["items"].as_array().unwrap().iter().find(|row| {
                row["kind"] == "page" && row["state"] == "failed" && row["reason"] == "page_future"
            }) {
                return row.clone();
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("future page row failed with page_future");
    assert_eq!(row["own"], false);
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: header.page_key.to_string(),
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["present"], false);
    assert!(
        b.events_named("item_received")
            .iter()
            .all(|event| event["details"]["kind"] != "page")
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn page_meta_that_does_not_match_the_signed_header_is_refused_before_storage() {
    let (mut a, mut b) = (Peer::new("PMA"), Peer::new("PMB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let now = crate::node::items::item_now_ms();
    let signer = pathweft_core::SigningKey::from_seed([0x66; 32]).unwrap();
    let label = pathweft_core::PageLabel::parse("meta").unwrap();
    let html = b"<p>Meta mismatch</p>";
    let header = PageHeader::sign(
        &signer,
        &label,
        now,
        now,
        0,
        false,
        "Meta",
        "",
        html.len() as u32,
        pathweft_core::page::page_content_hash(html),
    )
    .unwrap();
    let mut bytes = header.bytes().to_vec();
    bytes.extend_from_slice(html);
    let hash = pathweft_core::item_hash(&bytes);
    let key = [8_u8; 32];
    let wire = Uuid::new_v4();
    let mut meta = pathweft_core::PageMeta {
        header_len: header.bytes().len() as u32,
        page_key: header.page_key,
        label: label.clone(),
        version: header.page_version,
        gone: false,
        visit: false,
    };
    meta.version = meta.version.wrapping_add(1);
    let offer = Inner::ItemOffer {
        item_id: wire,
        item_kind: pathweft_core::ItemKind::Page,
        group_id: None,
        total_len: bytes.len() as u32,
        piece_size: pathweft_core::ITEM_PIECE_BYTES as u32,
        piece_count: 1,
        hash,
        expiry_ms: now + 60 * 60 * 1000,
        sent_at_ms: now,
        key,
        photo: None,
        voice: None,
        duration_ms: None,
        codec: None,
        page: Some(meta),
        store: None,
    };
    let packet = sealed_message(&a, &b, offer).await;
    let _ = b.node().state.received(packet).await;
    timeout(Duration::from_secs(10), async {
        loop {
            if item_rows(&b, a.id).await["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["kind"] == "page")
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("page offer row accepted");
    let sealed =
        pathweft_core::seal_item_piece(&key, &wire, 0, 1, bytes.len() as u32, &hash, &bytes)
            .unwrap();
    let piece = a
        .node()
        .state
        .identity
        .seal(
            b.key,
            Payload::ItemPiece {
                item_id: wire,
                index: 0,
                data: pathweft_core::encode_item_piece(&sealed),
            },
        )
        .unwrap();
    let _ = b.node().state.received(piece).await;
    timeout(Duration::from_secs(20), async {
        loop {
            let list = item_rows(&b, a.id).await;
            if list["items"].as_array().unwrap().iter().any(|row| {
                row["kind"] == "page" && row["state"] == "failed" && row["reason"] == "broken"
            }) {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("mismatched page meta row failed");
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: header.page_key.to_string(),
            label: "meta".into(),
        },
    )
    .await;
    assert_eq!(read["present"], false);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn old_and_equal_offers_to_a_gone_notice_answer_once_and_never_ping_pong() {
    let (mut b, mut c) = (Peer::new("GNB"), Peer::new("GNC"));
    b.start_direct(&[&c], true).await;
    c.start_direct(&[&b], true).await;
    let html = b"<p>Gone soon</p>";
    let published = ok_req(
        &b,
        Request::PagePublish {
            label: String::new(),
            title: "Gone soon".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(html),
            contact: Some(c.id),
            group: None,
            share: None,
        },
    )
    .await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let version_live = published["version"].as_u64().unwrap();
    wait_incoming_page(&c, b.id, "").await;
    let gone = ok_req(
        &b,
        Request::PageTakeDown {
            label: String::new(),
        },
    )
    .await;
    let version_gone = gone["version"].as_u64().unwrap();
    assert!(version_gone > version_live);
    let gone_header_bytes = B64.decode(gone["header"].as_str().unwrap()).unwrap();
    let gone_header = PageHeader::decode_verified(&gone_header_bytes).unwrap();

    // C still holds the live page and passes it on to B: B refuses it as gone
    // and sends its stored header back as a header-only page item in the same chat.
    let passed = ok_req(
        &c,
        Request::PageSend {
            page_key: key.clone(),
            label: String::new(),
            contact: Some(b.id),
            group: None,
        },
    )
    .await;
    let passed_id: Uuid = passed["id"].as_str().unwrap().parse().unwrap();
    let row = timeout(Duration::from_secs(30), async {
        loop {
            let list = item_rows(&c, b.id).await;
            if let Some(row) = list["items"].as_array().unwrap().iter().find(|row| {
                row["id"].as_str() == Some(passed_id.to_string().as_str())
                    && row["state"] == "failed"
            }) {
                return row.clone();
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("old live offer refused");
    assert_eq!(row["reason"], "refused");
    let reason_gone_answers = |peer: &Peer| {
        peer.node()
            .state
            .item_store_in_answers()
            .into_iter()
            .filter(|(_, peer_node, _, status, reason, _)| {
                *peer_node == c.id
                    && *status == ItemWantStatus::Refused
                    && *reason == Some(ItemRefuseReason::Gone)
            })
            .count()
    };
    assert_eq!(
        reason_gone_answers(&b),
        1,
        "old live offer must be answered refused/gone"
    );

    // C gets B's stored header-only notice in the same chat and stores it.
    let notice_row = timeout(Duration::from_secs(30), async {
        loop {
            let list = item_rows(&c, b.id).await;
            if let Some(row) = list["items"].as_array().unwrap().iter().find(|row| {
                row["own"] == false
                    && row["kind"] == "page"
                    && row["version"] == version_gone
                    && row["gone"] == true
            }) {
                return row.clone();
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("gone notice arrived");
    let notice_id: Uuid = notice_row["id"].as_str().unwrap().parse().unwrap();
    // A stored gone notice drops its own item bytes once stored; the row stays.
    timeout(Duration::from_secs(30), async {
        loop {
            let thumb = item_read_error(&c, notice_id, "thumbnail").await;
            let data = item_read_error(&c, notice_id, "data").await;
            if thumb.starts_with("item_not_found") && data.starts_with("item_not_found") {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("gone notice item bytes dropped");
    let read = ok_req(
        &c,
        Request::PageRead {
            page_key: key.clone(),
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["present"], true);
    assert_eq!(read["gone"], true);
    assert_eq!(read["version"], version_gone);
    assert_eq!(read.get("html"), None);

    // Equal gone notice offered back: refused as gone with no notice in return,
    // so two phones with the same notice never answer each other endlessly.
    let own_page_rows = |list: &Value| {
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["own"] == true && row["kind"] == "page")
            .count()
    };
    let before_own = own_page_rows(&item_rows(&b, c.id).await);
    let before_answers = reason_gone_answers(&b);
    let (equal_logical, _) = c
        .node()
        .state
        .send_page_to_chat(
            crate::node::items::ChatRef::Contact(b.id),
            &gone_header,
            &[],
            crate::node::items::item_now_ms(),
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(30), async {
        loop {
            let list = item_rows(&c, b.id).await;
            if let Some(row) = list["items"].as_array().unwrap().iter().find(|row| {
                row["id"].as_str() == Some(equal_logical.to_string().as_str())
                    && row["state"] == "failed"
            }) {
                assert_eq!(row["reason"], "refused");
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("equal gone offer refused");
    timeout(Duration::from_secs(10), async {
        loop {
            if reason_gone_answers(&b) > before_answers {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("equal gone offer answered refused/gone");
    sleep(Duration::from_millis(700)).await;
    let after_list = item_rows(&b, c.id).await;
    assert_eq!(
        own_page_rows(&after_list),
        before_own,
        "an equal gone offer must not send the notice back"
    );
    assert!(
        after_list["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["own"] == true),
        "an equal gone offer must not create an incoming row"
    );
    assert_eq!(reason_gone_answers(&b), before_answers + 1);
    let read = ok_req(
        &c,
        Request::PageRead {
            page_key: key,
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["gone"], true);
    assert_eq!(read["version"], version_gone);
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn page_claim_is_sent_when_key_is_created_and_when_a_session_comes_up_once() {
    let (mut a, mut b) = (Peer::new("PCA"), Peer::new("PCB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let published = ok_req(&a, publish_req(b"<p>claimed</p>", "Claimed", "Aman", "")).await;
    let key_text = published["page_key"].as_str().unwrap().to_owned();
    let page_key = pathweft_core::PageKey::parse(&key_text).unwrap();
    // Key creation sends the claim even though the page was not sent to anyone.
    timeout(Duration::from_secs(30), async {
        loop {
            if b.node().state.pages.claim_state(&page_key)
                == crate::pages::ClaimState::Contact(a.id)
            {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("claim from the new key arrived");
    assert!(
        a.node()
            .state
            .pages_rt
            .lock()
            .unwrap()
            .claims_sent
            .contains(&b.id)
    );
    ok_req(
        &a,
        Request::PageSend {
            page_key: key_text.clone(),
            label: String::new(),
            contact: Some(b.id),
            group: None,
        },
    )
    .await;
    wait_incoming_page(&b, a.id, "").await;
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: key_text,
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["claim"], "contact");
    assert_eq!(read["claim_contact"], json!(a.id));
    assert_eq!(read.get("claim_name"), None);

    // Restart with an existing page key and no stored claim on the other phone:
    // the claim goes out when the session comes up, once for this start.
    b.stop().await;
    std::fs::remove_file(b.dir.0.join("page_claims.json")).unwrap();
    b.start_direct(&[&a], true).await;
    assert_eq!(
        b.node().state.pages.claim_state(&page_key),
        crate::pages::ClaimState::None
    );
    a.stop().await;
    a.start_direct(&[&b], true).await;
    {
        let rt = a.node().state.pages_rt.lock().unwrap();
        assert!(rt.has_page_key, "existing page key known at start");
        assert!(rt.claims_sent.is_empty(), "claims reset for this start");
    }
    let ack = sealed_message(&b, &a, Inner::SessionAck {}).await;
    let _ = a.node().state.received(ack).await;
    timeout(Duration::from_secs(30), async {
        loop {
            if b.node().state.pages.claim_state(&page_key)
                == crate::pages::ClaimState::Contact(a.id)
            {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("claim arrived when the session came up");
    assert!(
        a.node()
            .state
            .pages_rt
            .lock()
            .unwrap()
            .claims_sent
            .contains(&b.id)
    );
    sleep(Duration::from_millis(120)).await;
    let sent_before = a.node().state.pages_rt.lock().unwrap().claims_sealed;
    let ack = sealed_message(&b, &a, Inner::SessionAck {}).await;
    let _ = a.node().state.received(ack).await;
    sleep(Duration::from_millis(400)).await;
    assert_eq!(
        a.node().state.pages_rt.lock().unwrap().claims_sealed,
        sent_before,
        "claim must not be sent again for the same contact in one start"
    );
    assert!(
        a.node()
            .state
            .pages_rt
            .lock()
            .unwrap()
            .claims_sent
            .contains(&b.id)
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn page_claim_accepted_only_from_pinned_unblocked_matching_identity_and_second_conflicts() {
    let (mut b, mut c, mut d) = (Peer::new("PCB2"), Peer::new("PCC2"), Peer::new("PCD2"));
    b.start_direct(&[&c, &d], true).await;
    c.start_direct(&[&b], true).await;
    d.start_direct(&[&b], true).await;
    let signer = pathweft_core::SigningKey::from_seed([0x44; 32]).unwrap();
    let page_key = pathweft_core::PageKey::from_signing_key(&signer);
    let claim_inner = |identity: NodeId| {
        let claim = pathweft_core::PageClaim::sign(&signer, identity);
        Inner::PageClaim {
            page_key: claim.page_key,
            identity: claim.identity,
            signature: claim.signature,
            shelf: pathweft_core::PageShelf::default(),
        }
    };
    // Blocked contact: dropped, never recorded.
    ok_req(&b, Request::ContactBlock { contact: c.id }).await;
    let packet = sealed_message(&c, &b, claim_inner(c.id)).await;
    let _ = b.node().state.received(packet).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        b.node().state.pages.claim_state(&page_key),
        crate::pages::ClaimState::None
    );
    ok_req(&b, Request::ContactUnblock { contact: c.id }).await;
    // A valid claim whose identity is not the authenticated sender: ignored.
    let packet = sealed_message(&c, &b, claim_inner(b.id)).await;
    let _ = b.node().state.received(packet).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        b.node().state.pages.claim_state(&page_key),
        crate::pages::ClaimState::None
    );
    // First valid claim from a pinned unblocked contact wins.
    let before_events = b.events_named("pages_changed").len();
    let packet = sealed_message(&c, &b, claim_inner(c.id)).await;
    let _ = b.node().state.received(packet).await;
    timeout(Duration::from_secs(20), async {
        loop {
            if b.node().state.pages.claim_state(&page_key)
                == crate::pages::ClaimState::Contact(c.id)
            {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("first claim recorded");
    timeout(Duration::from_secs(10), async {
        loop {
            if b.events_named("pages_changed").len() > before_events {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("pages_changed after a new claim");
    let revision = b.node().state.pages.revision();
    let after_events = b.events_named("pages_changed").len();
    // The same contact sending it again changes nothing.
    let packet = sealed_message(&c, &b, claim_inner(c.id)).await;
    let _ = b.node().state.received(packet).await;
    sleep(Duration::from_millis(600)).await;
    assert_eq!(
        b.node().state.pages.claim_state(&page_key),
        crate::pages::ClaimState::Contact(c.id)
    );
    assert_eq!(b.node().state.pages.revision(), revision);
    assert_eq!(b.events_named("pages_changed").len(), after_events);
    // A second contact claiming the same key marks a conflict; the first stays.
    let packet = sealed_message(&d, &b, claim_inner(d.id)).await;
    let _ = b.node().state.received(packet).await;
    timeout(Duration::from_secs(20), async {
        loop {
            if b.node().state.pages.claim_state(&page_key) == crate::pages::ClaimState::Conflict {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("second claim marks conflict");
    timeout(Duration::from_secs(10), async {
        loop {
            if b.events_named("pages_changed").len() > after_events {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("pages_changed after a claim conflict");
    b.stop().await;
    c.stop().await;
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn update_and_take_down_go_to_every_chat_that_got_the_page_with_new_ids_and_keys() {
    let (mut a, mut b, mut c) = (Peer::new("UPA"), Peer::new("UPB"), Peer::new("UPC"));
    a.start_direct(&[&b, &c], true).await;
    b.start_direct(&[&a, &c], true).await;
    c.start_direct(&[&a, &b], true).await;
    let group = group_of(&a, &[&b, &c]).await;
    let html1 = b"<p>Version one</p>";
    let first = ok_req(
        &a,
        Request::PagePublish {
            label: String::new(),
            title: "V1".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(html1),
            contact: Some(b.id),
            group: None,
            share: None,
        },
    )
    .await;
    let key = first["page_key"].as_str().unwrap().to_owned();
    let v1 = first["version"].as_u64().unwrap();
    wait_incoming_page(&b, a.id, "").await;
    let to_c = ok_req(
        &a,
        Request::PageSend {
            page_key: key.clone(),
            label: String::new(),
            contact: Some(c.id),
            group: None,
        },
    )
    .await;
    wait_incoming_page(&c, a.id, "").await;
    let to_group = ok_req(
        &a,
        Request::PageSend {
            page_key: key.clone(),
            label: String::new(),
            contact: None,
            group: Some(group),
        },
    )
    .await;
    let mut old_ids: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    for entry in [
        &first["sent"][0],
        &json!({"id": to_c["id"], "revision": to_c["revision"]}),
        &json!({"id": to_group["id"], "revision": to_group["revision"]}),
    ] {
        old_ids.insert(entry["id"].as_str().unwrap().parse().unwrap());
    }
    let mut old_wires: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    let snapshot = a.node().state.items_snapshot().await.unwrap();
    for row in &snapshot.rows {
        if let crate::items::Row::Outgoing(row) = row
            && matches!(&row.meta, crate::items::StoredMeta::Page { page_key, .. } if page_key.to_string() == key)
        {
            old_wires.insert(row.wire_item_id);
        }
    }
    assert_eq!(old_ids.len(), 3);

    // A newer version with no chat named goes to all three chats that got the page.
    let html2 = b"<p>Version two updated</p>";
    let update = ok_req(&a, publish_req(html2, "V2", "Aman", "")).await;
    let v2 = update["version"].as_u64().unwrap();
    assert!(v2 > v1);
    let sent = update["sent"].as_array().unwrap();
    assert_eq!(sent.len(), 3, "{sent:?}");
    let mut update_ids: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    let mut chats = std::collections::HashSet::new();
    for entry in sent {
        let id: Uuid = entry["id"].as_str().unwrap().parse().unwrap();
        assert!(entry["revision"].as_u64().is_some());
        assert!(!old_ids.contains(&id), "update reused an item id");
        assert!(update_ids.insert(id), "update reused an item id");
        if let Some(contact) = entry.get("contact").and_then(Value::as_str) {
            chats.insert(contact.to_owned());
        } else if let Some(group) = entry.get("group").and_then(Value::as_str) {
            chats.insert(group.to_owned());
        } else {
            panic!("sent entry has no chat: {entry}");
        }
    }
    assert_eq!(chats.len(), 3);
    assert!(chats.contains(&b.id.to_string()));
    assert!(chats.contains(&c.id.to_string()));
    assert!(chats.contains(&group.to_string()));

    // New rows: one per recipient, fresh wire ids and fresh keys for every recipient.
    let snapshot = a.node().state.items_snapshot().await.unwrap();
    let mut update_wires = std::collections::HashSet::new();
    let mut update_keys = std::collections::HashSet::new();
    let mut group_recipients = 0;
    for row in &snapshot.rows {
        let crate::items::Row::Outgoing(row) = row else {
            continue;
        };
        let crate::items::StoredMeta::Page {
            page_key, version, ..
        } = &row.meta
        else {
            continue;
        };
        if page_key.to_string() != key || *version != v2 {
            continue;
        }
        assert!(update_ids.contains(&row.logical_id));
        assert!(
            update_wires.insert(row.wire_item_id),
            "update reused a wire id"
        );
        assert!(!old_wires.contains(&row.wire_item_id));
        let piece_key = a
            .node()
            .state
            .item_keys
            .get(&row.wire_item_id)
            .expect("fresh key kept for update row");
        assert!(update_keys.insert(piece_key), "update reused a piece key");
        if row.group_id == Some(group) {
            group_recipients += 1;
        }
    }
    assert_eq!(update_wires.len(), 4, "two contacts plus two group members");
    assert_eq!(update_keys.len(), 4);
    assert_eq!(group_recipients, 2);
    for (peer, contact, group_chat) in [
        (&b, Some(a.id), None),
        (&b, None, Some(group)),
        (&c, Some(a.id), None),
        (&c, None, Some(group)),
    ] {
        timeout(Duration::from_secs(60), async {
            loop {
                let list = ok_req(
                    peer,
                    Request::ItemList {
                        contact,
                        group: group_chat,
                        start: 0,
                        limit: None,
                    },
                )
                .await;
                if list["items"].as_array().unwrap().iter().any(|row| {
                    row["own"] == false
                        && row["kind"] == "page"
                        && row["state"] == "received"
                        && row["version"] == v2
                        && row["gone"] == false
                }) && matches!(
                    peer.node()
                        .request(Request::PageRead {
                            page_key: key.clone(),
                            label: String::new(),
                        })
                        .await,
                    response if response.ok
                        && response
                            .result
                            .as_ref()
                            .is_some_and(|read| read["version"] == v2)
                ) {
                    return;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("updated page reached a chat");
    }
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: key.clone(),
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["version"], v2);
    assert_eq!(B64.decode(read["html"].as_str().unwrap()).unwrap(), html2);

    // Take-down goes to the same three chats with new ids and keys, filled sent.
    let gone = ok_req(
        &a,
        Request::PageTakeDown {
            label: String::new(),
        },
    )
    .await;
    let v_gone = gone["version"].as_u64().unwrap();
    assert!(v_gone > v2);
    let sent = gone["sent"].as_array().unwrap();
    assert_eq!(sent.len(), 3, "{sent:?}");
    let mut gone_ids = std::collections::HashSet::new();
    let mut gone_chats = std::collections::HashSet::new();
    for entry in sent {
        let id: Uuid = entry["id"].as_str().unwrap().parse().unwrap();
        assert!(entry["revision"].as_u64().is_some());
        assert!(!old_ids.contains(&id) && !update_ids.contains(&id));
        assert!(gone_ids.insert(id), "take-down reused an item id");
        if let Some(contact) = entry.get("contact").and_then(Value::as_str) {
            gone_chats.insert(contact.to_owned());
        } else if let Some(group) = entry.get("group").and_then(Value::as_str) {
            gone_chats.insert(group.to_owned());
        } else {
            panic!("take-down sent entry has no chat: {entry}");
        }
    }
    assert_eq!(gone_chats, chats);
    let snapshot = a.node().state.items_snapshot().await.unwrap();
    let mut gone_wires = std::collections::HashSet::new();
    let mut gone_keys = std::collections::HashSet::new();
    for row in &snapshot.rows {
        let crate::items::Row::Outgoing(row) = row else {
            continue;
        };
        let crate::items::StoredMeta::Page {
            page_key,
            version,
            gone,
            ..
        } = &row.meta
        else {
            continue;
        };
        if page_key.to_string() != key || *version != v_gone {
            continue;
        }
        assert!(*gone);
        assert!(gone_ids.contains(&row.logical_id));
        assert!(
            gone_wires.insert(row.wire_item_id),
            "take-down reused a wire id"
        );
        assert!(!old_wires.contains(&row.wire_item_id));
        let piece_key = a
            .node()
            .state
            .item_keys
            .get(&row.wire_item_id)
            .expect("fresh key kept for take-down row");
        assert!(!update_keys.contains(&piece_key));
        assert!(gone_keys.insert(piece_key), "take-down reused a piece key");
    }
    assert_eq!(gone_wires.len(), 4);
    assert_eq!(gone_keys.len(), 4);
    // The first take-down offer to each receiver stores the gone notice; a second
    // chat's equal-version gone offer is refused as gone by the gone-notice rule
    // (docs/pages-design.md A/G), while the page is already gone for every chat.
    for peer in [&b, &c] {
        timeout(Duration::from_secs(60), async {
            loop {
                let mut got_gone_row = false;
                for (contact, group_chat) in [(Some(a.id), None), (None, Some(group))] {
                    let list = ok_req(
                        peer,
                        Request::ItemList {
                            contact,
                            group: group_chat,
                            start: 0,
                            limit: None,
                        },
                    )
                    .await;
                    if list["items"].as_array().unwrap().iter().any(|row| {
                        row["own"] == false
                            && row["kind"] == "page"
                            && row["state"] == "received"
                            && row["version"] == v_gone
                            && row["gone"] == true
                    }) {
                        got_gone_row = true;
                    }
                }
                let gone_stored = matches!(
                    peer.node()
                        .request(Request::PageRead {
                            page_key: key.clone(),
                            label: String::new(),
                        })
                        .await,
                    response if response.ok
                        && response.result.as_ref().is_some_and(|read| {
                            read["gone"] == true && read["version"] == v_gone
                        })
                );
                if got_gone_row && gone_stored {
                    return;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("take-down notice row reached {}", peer.name));
    }
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: key.clone(),
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["gone"], true);
    assert_eq!(read["version"], v_gone);
    assert_eq!(read.get("html"), None);
    let read = ok_req(
        &c,
        Request::PageRead {
            page_key: key,
            label: String::new(),
        },
    )
    .await;
    assert_eq!(read["gone"], true);
    assert_eq!(read["version"], v_gone);
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gone_answer_never_goes_to_the_group_and_is_rate_limited() {
    let (mut a, mut b, mut c, mut d) = (
        Peer::new("GAA"),
        Peer::new("GAB"),
        Peer::new("GAC"),
        Peer::new("GAD"),
    );
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a, &c, &d], true).await;
    c.start_direct(&[&b], true).await;
    d.start_direct(&[&b], true).await;
    let html = b"<p>Old live page</p>";
    let published = ok_req(
        &a,
        Request::PagePublish {
            label: String::new(),
            title: "Old".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(html),
            contact: Some(b.id),
            group: None,
            share: None,
        },
    )
    .await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let live_header_bytes = B64.decode(published["header"].as_str().unwrap()).unwrap();
    let live_header = PageHeader::decode_verified(&live_header_bytes).unwrap();
    wait_incoming_page(&b, a.id, "").await;
    let gone = ok_req(
        &a,
        Request::PageTakeDown {
            label: String::new(),
        },
    )
    .await;
    let gone_version = gone["version"].as_u64().unwrap();
    timeout(Duration::from_secs(30), async {
        loop {
            let read = ok_req(
                &b,
                Request::PageRead {
                    page_key: key.clone(),
                    label: String::new(),
                },
            )
            .await;
            if read["gone"] == true && read["version"] == gone_version {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("gone notice stored on B");

    let group = group_of(&b, &[&c]).await;
    let now = crate::node::items::item_now_ms();
    let mut bytes = live_header_bytes.clone();
    bytes.extend_from_slice(html);
    let hash = pathweft_core::item_hash(&bytes);
    let offer = |group_id: Option<NodeId>| Inner::ItemOffer {
        item_id: Uuid::new_v4(),
        item_kind: pathweft_core::ItemKind::Page,
        group_id,
        total_len: bytes.len() as u32,
        piece_size: pathweft_core::ITEM_PIECE_BYTES as u32,
        piece_count: 1,
        hash,
        expiry_ms: now + 60 * 60 * 1000,
        sent_at_ms: now,
        key: *pathweft_core::random_secret(),
        photo: None,
        voice: None,
        duration_ms: None,
        codec: None,
        page: Some(pathweft_core::PageMeta {
            header_len: live_header.bytes().len() as u32,
            page_key: live_header.page_key,
            label: live_header.label.clone(),
            version: live_header.page_version,
            gone: false,
            visit: false,
        }),
        store: None,
    };
    // Group offers from C: only refusals, never a stored header posted into the group.
    for _ in 0..30 {
        let packet = sealed_message(&c, &b, offer(Some(group))).await;
        let _ = b.node().state.received(packet).await;
    }
    sleep(Duration::from_millis(500)).await;
    let group_rows = ok_req(
        &b,
        Request::ItemList {
            contact: None,
            group: Some(group),
            start: 0,
            limit: None,
        },
    )
    .await;
    assert!(
        group_rows["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["own"] != true),
        "a gone answer must never go into a group: {group_rows}"
    );
    let snapshot = b.node().state.items_snapshot().await.unwrap();
    assert!(
        snapshot
            .rows
            .iter()
            .all(|row| !matches!(row, crate::items::Row::Outgoing(r)
                if r.group_id == Some(group) && r.kind == pathweft_core::ItemKind::Page)),
        "no own group page row from a group gone offer"
    );

    // Direct offers from D: one stored notice at most, and the offers are rate limited.
    for _ in 0..30 {
        let packet = sealed_message(&d, &b, offer(None)).await;
        let _ = b.node().state.received(packet).await;
    }
    sleep(Duration::from_millis(500)).await;
    let snapshot = b.node().state.items_snapshot().await.unwrap();
    let notices: Vec<_> = snapshot
        .rows
        .iter()
        .filter_map(|row| match row {
            crate::items::Row::Outgoing(r)
                if r.kind == pathweft_core::ItemKind::Page
                    && r.group_id.is_none()
                    && r.recipient == d.id
                    && matches!(
                        &r.meta,
                        crate::items::StoredMeta::Page {
                            version,
                            gone: true,
                            ..
                        } if *version == gone_version
                    ) =>
            {
                Some(r.wire_item_id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        notices.len(),
        1,
        "notice sent once per sender, page and version"
    );
    let answers = b
        .node()
        .state
        .item_store_in_answers()
        .into_iter()
        .filter(|(_, peer, _, status, reason, _)| {
            *peer == d.id
                && *status == ItemWantStatus::Refused
                && *reason == Some(ItemRefuseReason::Gone)
        })
        .count();
    assert!(answers > 0, "direct old offers were refused");
    assert!(
        answers < 30,
        "page gone answers are rate limited: {answers}"
    );
    a.stop().await;
    b.stop().await;
    c.stop().await;
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn take_down_reaches_the_rest_after_queue_full_and_can_be_repeated() {
    let (mut a, mut b, mut c) = (Peer::new("TDA"), Peer::new("TDB"), Peer::new("TDC"));
    a.start_direct(&[&b, &c], true).await;
    b.start_direct(&[&a], true).await;
    c.start_direct(&[&a], true).await;
    let html = b"<p>Take down reaches all</p>";
    let published = ok_req(
        &a,
        Request::PagePublish {
            label: String::new(),
            title: "Down".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(html),
            contact: Some(b.id),
            group: None,
            share: None,
        },
    )
    .await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    wait_incoming_page(&b, a.id, "").await;
    let to_c = ok_req(
        &a,
        Request::PageSend {
            page_key: key.clone(),
            label: String::new(),
            contact: Some(c.id),
            group: None,
        },
    )
    .await;
    wait_incoming_page(&c, a.id, "").await;
    wait_own_item(
        &a,
        b.id,
        published["sent"][0]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
        "sent",
    )
    .await;
    wait_own_item(
        &a,
        c.id,
        to_c["id"].as_str().unwrap().parse().unwrap(),
        "sent",
    )
    .await;
    b.stop().await;
    c.stop().await;
    // Fill all 20 waiting places with other own page items so take-down cannot queue.
    let now = crate::node::items::item_now_ms();
    let fill_signer = pathweft_core::SigningKey::from_seed([0x71; 32]).unwrap();
    let fill_label = pathweft_core::PageLabel::parse("fill").unwrap();
    let fill_html = b"<p>filler</p>";
    let fill_header = PageHeader::sign(
        &fill_signer,
        &fill_label,
        1,
        now,
        0,
        false,
        "Fill",
        "",
        fill_html.len() as u32,
        pathweft_core::page::page_content_hash(fill_html),
    )
    .unwrap();
    let mut fillers = Vec::new();
    for _ in 0..20 {
        let (logical, _) = a
            .node()
            .state
            .send_page_to_chat(
                crate::node::items::ChatRef::Contact(b.id),
                &fill_header,
                fill_html,
                now,
            )
            .await
            .unwrap();
        fillers.push(logical);
    }
    let space = ok_req(&a, Request::ItemSpace {}).await;
    assert_eq!(space["waiting_to_send"], space["waiting_limit"]);

    let first = ok_req(
        &a,
        Request::PageTakeDown {
            label: String::new(),
        },
    )
    .await;
    assert_eq!(first["sent"], json!([]));
    let failed = first["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 2, "{failed:?}");
    let failed_ids: std::collections::HashSet<String> = failed
        .iter()
        .flat_map(|entry| {
            entry
                .get("contact")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert!(failed_ids.contains(&b.id.to_string()));
    assert!(failed_ids.contains(&c.id.to_string()));
    for entry in failed {
        assert!(
            entry["error"]
                .as_str()
                .unwrap()
                .starts_with("item_queue_full"),
            "{entry}"
        );
    }
    // Free the queue and restart the author phone: the stored notice and its
    // waiting rows survive, so a repeated take-down reaches the rest.
    for id in fillers {
        ok_req(&a, Request::ItemDelete { id }).await;
    }
    let after_delete = ok_req(&a, Request::ItemSpace {}).await;
    assert_eq!(after_delete["waiting_to_send"], 0);
    a.stop().await;
    a.start_direct(&[&b, &c], true).await;
    let second = ok_req(
        &a,
        Request::PageTakeDown {
            label: String::new(),
        },
    )
    .await;
    assert_eq!(second["version"], first["version"]);
    assert_eq!(second["failed"], json!([]));
    let sent = second["sent"].as_array().unwrap();
    assert_eq!(sent.len(), 2, "{sent:?}");
    let notice_ids: Vec<Uuid> = sent
        .iter()
        .map(|entry| entry["id"].as_str().unwrap().parse().unwrap())
        .collect();
    // Calling take-down again with every chat still waiting sends no page_gone error.
    let third = ok_req(
        &a,
        Request::PageTakeDown {
            label: String::new(),
        },
    )
    .await;
    assert_eq!(third["version"], first["version"]);
    // The waiting notices survive another restart.
    a.stop().await;
    a.start_direct(&[&b, &c], true).await;
    let snapshot = a.node().state.items_snapshot().await.unwrap();
    for id in &notice_ids {
        assert!(
            snapshot.rows.iter().any(|row| matches!(
                row,
                crate::items::Row::Outgoing(r) if r.logical_id == *id && r.state.is_waiting()
            )),
            "waiting notice row survived restart"
        );
    }
    a.stop().await;
}

async fn item_read_error(peer: &Peer, id: Uuid, part: &str) -> String {
    let response = peer
        .node()
        .request(Request::ItemRead {
            id,
            part: part.into(),
            offset: 0,
            max: None,
        })
        .await;
    // A row shows just before its bytes are dropped, so the waiting loops must be able to ask
    // again; a direct check still fails, because this text matches no error code.
    if response.ok {
        return "item_read succeeded".into();
    }
    response.error.unwrap_or_default()
}

async fn rows_of(peer: &Peer, contact: NodeId) -> Vec<Value> {
    ok_req(
        peer,
        Request::ItemList {
            contact: Some(contact),
            group: None,
            start: 0,
            limit: None,
        },
    )
    .await["items"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn no_html_left_in_item_store_after_take_down_delete_or_block() {
    let (mut a, mut b) = (Peer::new("PNA"), Peer::new("PNB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let html = b"<h1>Tea</h1><p>Menu HTML</p>";

    // 1. Take-down drops the old live page bytes on both phones, and the stored gone
    // notice bytes; rows stay and survive a restart.
    let published = ok_req(
        &a,
        Request::PagePublish {
            label: "menu".into(),
            title: "Tea".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(html),
            contact: Some(b.id),
            group: None,
            share: None,
        },
    )
    .await;
    let key = published["page_key"].as_str().unwrap().to_owned();
    let own_menu: Uuid = published["sent"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let incoming_menu = wait_incoming_page(&b, a.id, "menu").await;
    let incoming_menu_id: Uuid = incoming_menu["id"].as_str().unwrap().parse().unwrap();
    wait_own_item(&a, b.id, own_menu, "sent").await;
    let read = ok_req(
        &b,
        Request::ItemRead {
            id: incoming_menu_id,
            part: "data".into(),
            offset: 0,
            max: None,
        },
    )
    .await;
    assert_eq!(B64.decode(read["bytes"].as_str().unwrap()).unwrap(), html);
    ok_req(
        &a,
        Request::PageTakeDown {
            label: "menu".into(),
        },
    )
    .await;
    timeout(Duration::from_secs(30), async {
        loop {
            let read = ok_req(
                &b,
                Request::PageRead {
                    page_key: key.clone(),
                    label: "menu".into(),
                },
            )
            .await;
            if read["present"] == true && read["gone"] == true {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("take-down notice stored on B");
    timeout(Duration::from_secs(30), async {
        loop {
            if item_read_error(&b, incoming_menu_id, "data")
                .await
                .starts_with("item_not_found")
                && item_read_error(&a, own_menu, "data")
                    .await
                    .starts_with("item_not_found")
            {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("live page item bytes dropped after take-down");
    let a_items = a.dir.0.join("control.sock.items");
    let b_items = b.dir.0.join("control.sock.items");
    assert!(!a_items.join(format!("{own_menu}.final")).exists());
    assert!(!b_items.join(format!("{incoming_menu_id}.final")).exists());
    // Restart B: the dropped row stays with its state and item_read still gives nothing.
    b.stop().await;
    b.start_direct(&[&a], true).await;
    let rows = rows_of(&b, a.id).await;
    assert!(rows.iter().any(|row| {
        row["id"].as_str() == Some(incoming_menu_id.to_string().as_str())
            && row["state"] == "received"
    }));
    assert!(
        item_read_error(&b, incoming_menu_id, "thumbnail")
            .await
            .starts_with("item_not_found")
    );
    assert!(
        item_read_error(&b, incoming_menu_id, "data")
            .await
            .starts_with("item_not_found")
    );

    // 2. A local delete drops this phone's own page item bytes and survives a restart.
    let about = ok_req(
        &a,
        Request::PagePublish {
            label: "about".into(),
            title: "About".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(b"<p>About page</p>"),
            contact: Some(b.id),
            group: None,
            share: None,
        },
    )
    .await;
    let own_about: Uuid = about["sent"][0]["id"].as_str().unwrap().parse().unwrap();
    let incoming_about = wait_incoming_page(&b, a.id, "about").await;
    let incoming_about_id: Uuid = incoming_about["id"].as_str().unwrap().parse().unwrap();
    wait_own_item(&a, b.id, own_about, "sent").await;
    ok_req(
        &a,
        Request::PageDelete {
            page_key: key.clone(),
            label: "about".into(),
        },
    )
    .await;
    assert!(
        item_read_error(&a, own_about, "data")
            .await
            .starts_with("item_not_found")
    );
    assert!(!a_items.join(format!("{own_about}.final")).exists());
    // The delete was local: B's page and its item bytes remain.
    let b_read = ok_req(
        &b,
        Request::ItemRead {
            id: incoming_about_id,
            part: "data".into(),
            offset: 0,
            max: None,
        },
    )
    .await;
    assert_eq!(
        B64.decode(b_read["bytes"].as_str().unwrap()).unwrap(),
        b"<p>About page</p>"
    );
    a.stop().await;
    a.start_direct(&[&b], true).await;
    let rows = rows_of(&a, b.id).await;
    assert!(rows.iter().any(|row| {
        row["id"].as_str() == Some(own_about.to_string().as_str()) && row["state"] == "sent"
    }));
    assert!(
        item_read_error(&a, own_about, "data")
            .await
            .starts_with("item_not_found")
    );

    // 3. Blocking the author drops every item row of that key here, on all labels.
    let news = ok_req(
        &a,
        Request::PagePublish {
            label: "news".into(),
            title: "News".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(b"<p>News page</p>"),
            contact: Some(b.id),
            group: None,
            share: None,
        },
    )
    .await;
    let own_news: Uuid = news["sent"][0]["id"].as_str().unwrap().parse().unwrap();
    let incoming_news = wait_incoming_page(&b, a.id, "news").await;
    let incoming_news_id: Uuid = incoming_news["id"].as_str().unwrap().parse().unwrap();
    wait_own_item(&a, b.id, own_news, "sent").await;
    ok_req(
        &b,
        Request::PageBlock {
            page_key: key.clone(),
        },
    )
    .await;
    for id in [incoming_about_id, incoming_news_id] {
        assert!(
            item_read_error(&b, id, "data")
                .await
                .starts_with("item_not_found")
        );
        assert!(!b_items.join(format!("{id}.final")).exists());
    }
    b.stop().await;
    b.start_direct(&[&a], true).await;
    let rows = rows_of(&b, a.id).await;
    for id in [incoming_about_id, incoming_news_id] {
        assert!(rows.iter().any(|row| {
            row["id"].as_str() == Some(id.to_string().as_str()) && row["state"] == "received"
        }));
        assert!(
            item_read_error(&b, id, "data")
                .await
                .starts_with("item_not_found")
        );
    }

    // 4. An older version replaced by a newer one drops the older item bytes on both phones.
    let (mut c, mut d) = (Peer::new("PNC"), Peer::new("PND"));
    c.start_direct(&[&d], true).await;
    d.start_direct(&[&c], true).await;
    let first = ok_req(
        &c,
        Request::PagePublish {
            label: "ver".into(),
            title: "V1".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(b"<p>old version</p>"),
            contact: Some(d.id),
            group: None,
            share: None,
        },
    )
    .await;
    let old_own: Uuid = first["sent"][0]["id"].as_str().unwrap().parse().unwrap();
    let old_incoming = wait_incoming_page(&d, c.id, "ver").await;
    let old_incoming_id: Uuid = old_incoming["id"].as_str().unwrap().parse().unwrap();
    let ver_key = first["page_key"].as_str().unwrap().to_owned();
    let v1 = first["version"].as_u64().unwrap();
    wait_own_item(&c, d.id, old_own, "sent").await;
    let updated = ok_req(&c, publish_req(b"<p>new version</p>", "V2", "Aman", "ver")).await;
    let v2 = updated["version"].as_u64().unwrap();
    assert!(v2 > v1);
    let new_own: Uuid = updated["sent"][0]["id"].as_str().unwrap().parse().unwrap();
    let new_incoming_id: Uuid = timeout(Duration::from_secs(30), async {
        loop {
            let rows = rows_of(&d, c.id).await;
            if let Some(row) = rows.iter().find(|row| {
                row["own"] == false
                    && row["kind"] == "page"
                    && row["label"] == "ver"
                    && row["state"] == "received"
                    && row["version"] == v2
            }) {
                return row["id"].as_str().unwrap().parse::<Uuid>().unwrap();
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("new version reached D");
    // The new page and its item bytes stay readable; the old ones are gone.
    let new_read = ok_req(
        &d,
        Request::ItemRead {
            id: new_incoming_id,
            part: "data".into(),
            offset: 0,
            max: None,
        },
    )
    .await;
    assert_eq!(
        B64.decode(new_read["bytes"].as_str().unwrap()).unwrap(),
        b"<p>new version</p>"
    );
    timeout(Duration::from_secs(30), async {
        loop {
            if item_read_error(&d, old_incoming_id, "data")
                .await
                .starts_with("item_not_found")
                && item_read_error(&c, old_own, "data")
                    .await
                    .starts_with("item_not_found")
            {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("old page item bytes dropped on both phones");
    // A stop between the update and the cleanup: starting again finishes it.
    c.stop().await;
    d.stop().await;
    c.start_direct(&[&d], true).await;
    d.start_direct(&[&c], true).await;
    assert!(
        item_read_error(&d, old_incoming_id, "data")
            .await
            .starts_with("item_not_found")
    );
    assert!(
        item_read_error(&c, old_own, "data")
            .await
            .starts_with("item_not_found")
    );
    let d_items = d.dir.0.join("control.sock.items");
    let c_items = c.dir.0.join("control.sock.items");
    assert!(!d_items.join(format!("{old_incoming_id}.final")).exists());
    assert!(!c_items.join(format!("{old_own}.final")).exists());
    // The page store holds the newer version and still answers normally.
    let page = ok_req(
        &d,
        Request::PageRead {
            page_key: ver_key,
            label: "ver".into(),
        },
    )
    .await;
    assert_eq!(page["present"], true);
    assert_eq!(page["version"], v2);
    let new_own_read = ok_req(
        &c,
        Request::ItemRead {
            id: new_own,
            part: "data".into(),
            offset: 0,
            max: None,
        },
    )
    .await;
    assert_eq!(
        B64.decode(new_own_read["bytes"].as_str().unwrap()).unwrap(),
        b"<p>new version</p>"
    );

    // 5. An older version still waiting to go out is cancelled on an update, with its
    // internet-store copy queued for deletion.
    let (mut e, f) = (Peer::new("PNE"), Peer::new("PNF"));
    e.start_direct(&[&f], true).await;
    let waiting = ok_req(
        &e,
        Request::PagePublish {
            label: "late".into(),
            title: "Late".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(b"<p>waiting old</p>"),
            contact: Some(f.id),
            group: None,
            share: None,
        },
    )
    .await;
    let waiting_id: Uuid = waiting["sent"][0]["id"].as_str().unwrap().parse().unwrap();
    let store_ref = crate::items::StoreRef {
        object_id: [0xAB; 16],
        delete_token: [0xCD; 16],
        uploaded: true,
        next_ms: 0,
        attempts: 0,
        copies: 0,
        stopped: false,
    };
    e.node()
        .state
        .items_call(move |store| store.set_outgoing_store(waiting_id, f.id, Some(store_ref)))
        .await
        .unwrap();
    let updated = ok_req(
        &e,
        publish_req(b"<p>waiting new</p>", "New", "Aman", "late"),
    )
    .await;
    assert!(updated["version"].as_u64().unwrap() > waiting["version"].as_u64().unwrap());
    let snapshot = e.node().state.items_snapshot().await.unwrap();
    let old_row = snapshot
        .rows
        .iter()
        .find_map(|row| match row {
            crate::items::Row::Outgoing(row) if row.logical_id == waiting_id => Some(row),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        old_row.state,
        crate::items::OutgoingState::Failed(crate::items::OutgoingFailReason::Refused)
    );
    assert!(old_row.dropped);
    assert!(old_row.store.is_none());
    assert!(
        snapshot
            .store_deletes
            .iter()
            .any(|delete| delete.object_id == [0xAB; 16])
    );
    e.stop().await;
    a.stop().await;
    b.stop().await;
    c.stop().await;
    d.stop().await;
    drop(f);
}

#[tokio::test(flavor = "multi_thread")]
async fn blocking_or_forgetting_a_contact_forgets_their_claims() {
    let (mut b, mut c, mut d) = (Peer::new("FCB"), Peer::new("FCC"), Peer::new("FCD"));
    b.start_direct(&[&c, &d], true).await;
    c.start_direct(&[&b], true).await;
    d.start_direct(&[&b], true).await;
    let from_c = ok_req(
        &c,
        Request::PagePublish {
            label: String::new(),
            title: "From C".into(),
            name: "C".into(),
            end_ms: 0,
            html: B64.encode(b"<p>c</p>"),
            contact: Some(b.id),
            group: None,
            share: None,
        },
    )
    .await;
    let key_c: pathweft_core::PageKey = from_c["page_key"].as_str().unwrap().parse().unwrap();
    wait_incoming_page(&b, c.id, "").await;
    timeout(Duration::from_secs(30), async {
        loop {
            if b.node().state.pages.claim_state(&key_c) == crate::pages::ClaimState::Contact(c.id) {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("claim from C arrives");
    // Blocking C forgets C's claim at once and tells the app.
    let before = b.events_named("pages_changed").len();
    ok_req(&b, Request::ContactBlock { contact: c.id }).await;
    assert_eq!(
        b.node().state.pages.claim_state(&key_c),
        crate::pages::ClaimState::None
    );
    timeout(Duration::from_secs(10), async {
        loop {
            if b.events_named("pages_changed").len() > before {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("pages_changed after blocking a contact with claims");

    let from_d = ok_req(
        &d,
        Request::PagePublish {
            label: String::new(),
            title: "From D".into(),
            name: "D".into(),
            end_ms: 0,
            html: B64.encode(b"<p>d</p>"),
            contact: Some(b.id),
            group: None,
            share: None,
        },
    )
    .await;
    let key_d: pathweft_core::PageKey = from_d["page_key"].as_str().unwrap().parse().unwrap();
    wait_incoming_page(&b, d.id, "").await;
    timeout(Duration::from_secs(30), async {
        loop {
            if b.node().state.pages.claim_state(&key_d) == crate::pages::ClaimState::Contact(d.id) {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("claim from D arrives");
    // Removing D forgets D's claim at once and tells the app.
    let before = b.events_named("pages_changed").len();
    ok_req(&b, Request::ContactForget { contact: d.id }).await;
    assert_eq!(
        b.node().state.pages.claim_state(&key_d),
        crate::pages::ClaimState::None
    );
    timeout(Duration::from_secs(10), async {
        loop {
            if b.events_named("pages_changed").len() > before {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("pages_changed after forgetting a contact with claims");
    b.stop().await;
    c.stop().await;
    d.stop().await;
}

async fn wait_shelf_pages(
    peer: &Peer,
    contact: NodeId,
    predicate: impl Fn(&[crate::pages::ShelfPageView]) -> bool,
) -> crate::pages::ShelfOutcome {
    timeout(Duration::from_secs(30), async {
        loop {
            let shelf = peer.node().state.pages.shelf(contact, 0);
            if predicate(&shelf.pages) {
                return shelf;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("expected shelf list")
}

#[tokio::test(flavor = "multi_thread")]
async fn publish_share_sends_shelf_and_each_list_change_resends_once() {
    let (mut a, mut b) = (Peer::new("SHL1"), Peer::new("SHL2"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let published = ok_req(
        &a,
        Request::PagePublish {
            label: "menu".into(),
            title: "Menu".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(b"<p>menu v1</p>"),
            contact: None,
            group: None,
            share: Some(true),
        },
    )
    .await;
    assert_eq!(published["shared"], true);
    let key_text = published["page_key"].as_str().unwrap().to_owned();
    let version1 = published["version"].as_u64().unwrap();
    let p_revision = published["page_revision"].as_u64().unwrap();
    let initial = wait_shelf_pages(&b, a.id, |pages| {
        pages.len() == 1
            && pages[0].header.label.as_str() == "menu"
            && pages[0].header.page_version == version1
    })
    .await;
    assert_eq!(initial.pages[0].have, 0);
    let shelf_json = ok_req(&b, Request::PageShelf { contact: a.id }).await;
    assert_eq!(shelf_json["contact"], json!(a.id));
    assert_eq!(shelf_json["page_key"], key_text);
    assert!(shelf_json["heard_ms"].as_u64().is_some());
    assert_eq!(shelf_json["pages"][0]["label"], "menu");
    assert_eq!(shelf_json["pages"][0]["title"], "Menu");
    assert_eq!(shelf_json["pages"][0]["version"], version1);
    assert_eq!(
        shelf_json["pages"][0]["publish_ms"],
        published["publish_ms"]
    );
    assert_eq!(shelf_json["pages"][0]["end_ms"], 0);
    assert_eq!(shelf_json["pages"][0]["gone"], false);
    assert_eq!(shelf_json["pages"][0]["have"], 0);
    assert!(shelf_json.get("ask").is_none(), "ask stays absent until V2");
    let list = ok_req(
        &a,
        Request::PageList {
            start: 0,
            limit: None,
        },
    )
    .await;
    let row = list["pages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["label"] == "menu")
        .unwrap();
    assert_eq!(row["own"], true);
    assert_eq!(row["shared"], true);
    // Send the page in the chat too: the visitor holds a copy (have = version) and
    // stopping publishing keeps a chat copy.
    ok_req(
        &a,
        Request::PageSend {
            page_key: key_text.clone(),
            label: "menu".into(),
            contact: Some(b.id),
            group: None,
        },
    )
    .await;
    wait_incoming_page(&b, a.id, "menu").await;
    let shelf_json = ok_req(&b, Request::PageShelf { contact: a.id }).await;
    assert_eq!(shelf_json["pages"][0]["have"], version1);

    let claims = || a.node().state.pages_rt.lock().unwrap().claims_sealed;
    let c0 = claims();
    // Stop publishing: the version rises and each contact gets the claim once more.
    let off = ok_req(
        &a,
        Request::PageShare {
            label: "menu".into(),
            on: false,
        },
    )
    .await;
    assert_eq!(off["shared"], false);
    assert!(off["page_revision"].as_u64().unwrap() > p_revision);
    wait_shelf_pages(&b, a.id, |pages| pages.is_empty()).await;
    let c1 = claims();
    assert!(c1 > c0, "claim resent after the mark changed");
    let read = ok_req(
        &b,
        Request::PageRead {
            page_key: key_text.clone(),
            label: "menu".into(),
        },
    )
    .await;
    assert_eq!(
        read["present"], true,
        "chat copy stays after stopping publishing"
    );
    // The same list version is not sent again on the next sealed message.
    let ack = sealed_message(&b, &a, Inner::SessionAck {}).await;
    let _ = a.node().state.received(ack).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(claims(), c1, "claim sent once per list version");
    // Mark again.
    let on = ok_req(
        &a,
        Request::PageShare {
            label: "menu".into(),
            on: true,
        },
    )
    .await;
    assert_eq!(on["shared"], true);
    wait_shelf_pages(&b, a.id, |pages| pages.len() == 1).await;
    let c2 = claims();
    assert!(c2 > c1);
    // A new version of a marked page keeps the mark and carries the new header.
    let v2 = ok_req(
        &a,
        Request::PagePublish {
            label: "menu".into(),
            title: "Menu v2".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(b"<p>menu v2</p>"),
            contact: None,
            group: None,
            share: None,
        },
    )
    .await;
    assert_eq!(v2["shared"], true);
    let version2 = v2["version"].as_u64().unwrap();
    assert!(version2 > version1);
    wait_shelf_pages(&b, a.id, |pages| {
        pages.len() == 1 && pages[0].header.page_version == version2
    })
    .await;
    let c3 = claims();
    assert!(c3 > c2);
    // Take-down: the mark stays and the gone notice travels on the list.
    let gone = ok_req(
        &a,
        Request::PageTakeDown {
            label: "menu".into(),
        },
    )
    .await;
    let gone_version = gone["version"].as_u64().unwrap();
    assert!(gone_version > version2);
    wait_shelf_pages(&b, a.id, |pages| {
        pages.len() == 1 && pages[0].header.gone && pages[0].header.page_version == gone_version
    })
    .await;
    let list = ok_req(
        &a,
        Request::PageList {
            start: 0,
            limit: None,
        },
    )
    .await;
    let row = list["pages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["label"] == "menu")
        .unwrap();
    assert_eq!(row["shared"], true);
    assert_eq!(row["gone"], true);
    // A page only sent in chats, and its take-down notice, never enters the list or
    // resends claims.
    let c4 = claims();
    let chatty = ok_req(
        &a,
        Request::PagePublish {
            label: "chatty".into(),
            title: "Chatty".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(b"<p>chat</p>"),
            contact: None,
            group: None,
            share: None,
        },
    )
    .await;
    assert_eq!(chatty["shared"], false);
    ok_req(
        &a,
        Request::PageTakeDown {
            label: "chatty".into(),
        },
    )
    .await;
    sleep(Duration::from_millis(400)).await;
    assert_eq!(claims(), c4, "a chat-only page changes no list");
    let shelf = ok_req(&b, Request::PageShelf { contact: a.id }).await;
    let pages = shelf["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0]["label"], "menu");
    assert_eq!(pages[0]["gone"], true);
    // Marking or unmarking a taken-down page is refused (own live pages only).
    let err = err_req(
        &a,
        Request::PageShare {
            label: "menu".into(),
            on: false,
        },
    )
    .await;
    assert!(err.starts_with("page_gone"), "{err}");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn page_share_and_shelf_commands_and_errors() {
    let (mut a, mut b) = (Peer::new("SHE1"), Peer::new("SHE2"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    for i in 0..8u64 {
        ok_req(
            &a,
            Request::PagePublish {
                label: format!("p{}", i),
                title: "Page".into(),
                name: "Aman".into(),
                end_ms: 0,
                html: B64.encode(b"<p>x</p>"),
                contact: None,
                group: None,
                share: Some(true),
            },
        )
        .await;
    }
    let ninth = ok_req(
        &a,
        Request::PagePublish {
            label: "ninth".into(),
            title: "Ninth".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(b"<p>nine</p>"),
            contact: None,
            group: None,
            share: None,
        },
    )
    .await;
    assert_eq!(ninth["shared"], false);
    let version_before = ninth["version"].as_u64().unwrap();
    let err = err_req(
        &a,
        Request::PageShare {
            label: "ninth".into(),
            on: true,
        },
    )
    .await;
    assert!(err.starts_with("page_shelf_full"), "{err}");
    let err = err_req(
        &a,
        Request::PagePublish {
            label: "tenth".into(),
            title: "Tenth".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(b"<p>ten</p>"),
            contact: None,
            group: None,
            share: Some(true),
        },
    )
    .await;
    assert!(err.starts_with("page_shelf_full"), "{err}");
    let key = ninth["page_key"].as_str().unwrap().to_owned();
    let read = ok_req(
        &a,
        Request::PageRead {
            page_key: key.clone(),
            label: "tenth".into(),
        },
    )
    .await;
    assert_eq!(read["present"], false, "nothing saved on page_shelf_full");
    let read = ok_req(
        &a,
        Request::PageRead {
            page_key: key,
            label: "ninth".into(),
        },
    )
    .await;
    assert_eq!(read["version"], version_before, "ninth unchanged");
    let err = err_req(
        &a,
        Request::PageShare {
            label: "missing".into(),
            on: true,
        },
    )
    .await;
    assert!(err.starts_with("page_not_found"), "{err}");
    // page_shelf of a stranger or blocked contact is page_bad_chat.
    let stranger: NodeId = "77".repeat(32).parse().unwrap();
    let err = err_req(&b, Request::PageShelf { contact: stranger }).await;
    assert!(err.starts_with("page_bad_chat"), "{err}");
    ok_req(&b, Request::ContactBlock { contact: a.id }).await;
    let err = err_req(&b, Request::PageShelf { contact: a.id }).await;
    assert!(err.starts_with("page_bad_chat"), "{err}");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shelf_received_from_claim_survives_restart_and_block_clears_it() {
    let (mut b, mut c, mut d) = (Peer::new("SHB3"), Peer::new("SHC3"), Peer::new("SHD3"));
    b.start_direct(&[&c, &d], true).await;
    c.start_direct(&[&b], true).await;
    d.start_direct(&[&b], true).await;
    let signer = pathweft_core::SigningKey::from_seed([0x46; 32]).unwrap();
    let page_key = pathweft_core::PageKey::from_signing_key(&signer);
    let html = b"<p>x</p>";
    let header = |label: &str, version: u64, gone: bool| {
        PageHeader::sign(
            &signer,
            &pathweft_core::PageLabel::parse(label).unwrap(),
            version,
            outbox::now_ms().unwrap(),
            0,
            gone,
            "T",
            "",
            if gone { 0 } else { html.len() as u32 },
            if gone {
                [0; 32]
            } else {
                pathweft_core::page::page_content_hash(html)
            },
        )
        .unwrap()
    };
    let claim = pathweft_core::PageClaim::sign(&signer, c.id);
    let h1 = header("menu", 5, false);
    let shelf100 = pathweft_core::PageShelf::from_headers(100, std::slice::from_ref(&h1));
    let packet = sealed_message(
        &c,
        &b,
        Inner::PageClaim {
            page_key: claim.page_key,
            identity: claim.identity,
            signature: claim.signature,
            shelf: shelf100,
        },
    )
    .await;
    let _ = b.node().state.received(packet).await;
    wait_shelf_pages(&b, c.id, |pages| pages.len() == 1).await;
    let before = ok_req(&b, Request::PageShelf { contact: c.id }).await;
    assert_eq!(before["pages"][0]["version"], 5);
    assert_eq!(before["page_key"], page_key.to_string());
    // One bad header drops the whole list, claim still checked as today.
    let other_signer = pathweft_core::SigningKey::from_seed([0x47; 32]).unwrap();
    let foreign = PageHeader::sign(
        &other_signer,
        &pathweft_core::PageLabel::home(),
        6,
        outbox::now_ms().unwrap(),
        0,
        false,
        "F",
        "",
        html.len() as u32,
        pathweft_core::page::page_content_hash(html),
    )
    .unwrap();
    let bad = pathweft_core::PageShelf::from_headers(200, &[foreign]);
    let packet = sealed_message(
        &c,
        &b,
        Inner::PageClaim {
            page_key: claim.page_key,
            identity: claim.identity,
            signature: claim.signature,
            shelf: bad,
        },
    )
    .await;
    let _ = b.node().state.received(packet).await;
    let after_bad = ok_req(&b, Request::PageShelf { contact: c.id }).await;
    assert_eq!(after_bad["pages"][0]["version"], 5);
    assert_eq!(after_bad["heard_ms"], before["heard_ms"]);
    // A lower version is ignored; restart keeps the received list.
    let h2 = header("other", 6, false);
    let lower = pathweft_core::PageShelf::from_headers(50, std::slice::from_ref(&h2));
    let packet = sealed_message(
        &c,
        &b,
        Inner::PageClaim {
            page_key: claim.page_key,
            identity: claim.identity,
            signature: claim.signature,
            shelf: lower,
        },
    )
    .await;
    let _ = b.node().state.received(packet).await;
    let lower_shelf = ok_req(&b, Request::PageShelf { contact: c.id }).await;
    assert_eq!(lower_shelf["pages"][0]["version"], 5);
    b.stop().await;
    b.start_direct(&[&c, &d], true).await;
    let after_restart = ok_req(&b, Request::PageShelf { contact: c.id }).await;
    assert_eq!(after_restart["page_key"], before["page_key"]);
    assert_eq!(after_restart["heard_ms"], before["heard_ms"]);
    assert_eq!(after_restart["pages"], before["pages"]);
    // A second contact claiming the same key conflicts: its list is dropped and the
    // conflicted key's later lists are dropped too.
    let claim_d = pathweft_core::PageClaim::sign(&signer, d.id);
    let shelf_d = pathweft_core::PageShelf::from_headers(300, std::slice::from_ref(&h2));
    let packet = sealed_message(
        &d,
        &b,
        Inner::PageClaim {
            page_key: claim_d.page_key,
            identity: claim_d.identity,
            signature: claim_d.signature,
            shelf: shelf_d,
        },
    )
    .await;
    let _ = b.node().state.received(packet).await;
    assert!(b.node().state.pages.shelf(d.id, 0).page_key.is_none());
    let h3 = header("newer", 7, false);
    let shelf_c = pathweft_core::PageShelf::from_headers(400, &[h3]);
    let packet = sealed_message(
        &c,
        &b,
        Inner::PageClaim {
            page_key: claim.page_key,
            identity: claim.identity,
            signature: claim.signature,
            shelf: shelf_c,
        },
    )
    .await;
    let _ = b.node().state.received(packet).await;
    let got = ok_req(&b, Request::PageShelf { contact: c.id }).await;
    assert_eq!(got["pages"][0]["version"], 5);
    // Blocking the contact deletes their list and visit copies; a chat copy stays.
    let hash = pathweft_core::item_hash(&[h1.bytes(), html].concat());
    b.node()
        .state
        .pages
        .store_received_visit(&h1, html, &hash, outbox::now_ms().unwrap(), c.id)
        .unwrap();
    assert!(
        b.node()
            .state
            .pages
            .is_visit(&page_key, &pathweft_core::PageLabel::parse("menu").unwrap())
    );
    ok_req(&b, Request::ContactBlock { contact: c.id }).await;
    assert!(b.node().state.pages.shelf(c.id, 0).page_key.is_none());
    assert!(b.node().state.pages.shelf(c.id, 0).pages.is_empty());
    assert!(
        b.node()
            .state
            .pages
            .read(&page_key, &pathweft_core::PageLabel::parse("menu").unwrap())
            .unwrap()
            .page
            .is_none(),
        "visit copy removed on block"
    );
    let err = err_req(&b, Request::PageShelf { contact: c.id }).await;
    assert!(err.starts_with("page_bad_chat"), "{err}");
    b.stop().await;
    c.stop().await;
    d.stop().await;
}
