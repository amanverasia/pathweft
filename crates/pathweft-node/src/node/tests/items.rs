//! Step P4 tests: photos end to end, restarts, relay, blocks, groups, hostile
//! pieces and the contract shapes (docs/items-node-contract.md). All peers run
//! protected links with forward-secrecy sessions (items ride the ratchet).
use super::group_messages::{group_of, request as group_request};
use super::scoped_group::secured_trio;
use super::*;
use crate::items::{IncomingFailReason, IncomingState, OutgoingFailReason, OutgoingState, Row};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::net::UnixStream;

/// A scanner-valid plain JPEG of `total` bytes: SOI, one APP0, SOS, entropy
/// filler, EOI. No APP1/COM, so the node's marker scan accepts it.
fn jpeg(total: usize) -> Vec<u8> {
    let mut bytes = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x02,
    ];
    bytes.resize(total.saturating_sub(2), 0x40);
    bytes.push(0xFF);
    bytes.push(0xD9);
    bytes
}

fn photo(data_len: usize) -> (String, String, Vec<u8>, Vec<u8>) {
    let thumbnail = jpeg(512);
    let data = jpeg(data_len);
    (B64.encode(&thumbnail), B64.encode(&data), thumbnail, data)
}

async fn send_photo(
    peer: &Peer,
    contact: Option<NodeId>,
    group: Option<NodeId>,
    data_len: usize,
) -> (Response, Vec<u8>) {
    let (thumbnail, data, _, raw) = photo(data_len);
    let response = peer
        .node()
        .item_send(
            contact,
            group,
            "photo",
            &thumbnail,
            &data,
            Some(2),
            Some(2),
            None,
            None,
        )
        .await;
    (response, raw)
}

async fn ok_send(
    peer: &Peer,
    contact: Option<NodeId>,
    group: Option<NodeId>,
    data_len: usize,
) -> Uuid {
    let (response, _) = send_photo(peer, contact, group, data_len).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn req(peer: &Peer, request: Request) -> Response {
    peer.node().request(request).await
}

async fn req_ok(peer: &Peer, request: Request) -> Value {
    let response = req(peer, request).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

async fn list_of(peer: &Peer, contact: Option<NodeId>, group: Option<NodeId>) -> Value {
    req_ok(
        peer,
        Request::ItemList {
            contact,
            group,
            start: 0,
            limit: None,
        },
    )
    .await
}

fn find_row(list: &Value, id: Uuid) -> Option<&Value> {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"].as_str() == Some(id.to_string().as_str()))
}

async fn wait_row_state(
    peer: &Peer,
    contact: Option<NodeId>,
    group: Option<NodeId>,
    id: Uuid,
    state: &str,
) -> Value {
    timeout(Duration::from_secs(60), async {
        loop {
            let list = list_of(peer, contact, group).await;
            if let Some(row) = find_row(&list, id)
                && row["state"].as_str() == Some(state)
            {
                return row.clone();
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{state} never reached on {}", peer.name))
}

async fn wait_incoming(peer: &Peer, contact: NodeId) -> Value {
    timeout(Duration::from_secs(60), async {
        loop {
            let list = list_of(peer, Some(contact), None).await;
            for row in list["items"].as_array().unwrap() {
                if row["own"].as_bool() == Some(false) && row["state"] == "received" {
                    return row.clone();
                }
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("incoming never received on {}", peer.name))
}

async fn read_all(peer: &Peer, id: Uuid, part: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut offset = 0;
    loop {
        let page = req_ok(
            peer,
            Request::ItemRead {
                id,
                part: part.into(),
                offset,
                max: None,
            },
        )
        .await;
        let bytes = B64.decode(page["bytes"].as_str().unwrap()).unwrap();
        offset += bytes.len();
        out.extend(bytes);
        if page["more"].as_bool() != Some(true) {
            assert_eq!(offset as u64, page["total"].as_u64().unwrap());
            return out;
        }
    }
}

async fn text_ok(peer: &Peer, to: NodeId, message: &str) {
    let response = req(
        peer,
        Request::Send {
            to,
            message: message.into(),
            timeout_ms: 5000,
            channel: None,
            reply: None,
        },
    )
    .await;
    assert!(response.ok, "{:?}", response.error);
}

fn texts_of(peer: &Peer) -> Vec<String> {
    peer.events_named("text_received")
        .iter()
        .filter_map(|event| event["details"]["text"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn personal_photo_arrives_and_reads_back() {
    let (mut a, mut b) = (Peer::new("IA"), Peer::new("IB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let id = ok_send(&a, Some(b.id), None, 20_000).await;
    let row = wait_incoming(&b, a.id).await;
    let incoming_id: Uuid = row["id"].as_str().unwrap().parse().unwrap();
    let (_, _, thumbnail, data) = photo(20_000);
    assert_eq!(read_all(&b, incoming_id, "data").await, data);
    assert_eq!(read_all(&b, incoming_id, "thumbnail").await, thumbnail);
    let own = wait_row_state(&a, Some(b.id), None, id, "sent").await;
    assert_eq!(own["own"], true);
    // Photos carry their sending time like texts, shown on both sides.
    let sent_at = own["sent_at_ms"]
        .as_u64()
        .expect("own photo has sent_at_ms");
    assert_eq!(row["sent_at_ms"].as_u64(), Some(sent_at));
    assert!(row["created_ms"].as_u64().unwrap() >= sent_at);
    assert_eq!(own["size"], 20_000 + 512);
    assert_eq!(read_all(&a, id, "data").await, data);
    let arrived = b.events_named("item_received");
    assert_eq!(arrived.len(), 1, "{arrived:?}");
    let details = &arrived[0]["details"];
    assert_eq!(details["id"], json!(incoming_id));
    assert_eq!(details["kind"], "photo");
    assert_eq!(details["author"], json!(a.id));
    assert_eq!(details["contact"], json!(a.id));
    assert!(!b.events_named("items_changed").is_empty());
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn photo_caption_travels_nearby_person_and_group_and_bad_captions_never_stall() {
    // Person nearby: cleaned caption on both rows, in the event, and after a receiver restart.
    let (mut a, mut b) = (Peer::new("QCA"), Peer::new("QCB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let raw = "  Line one\n\n\nLine two \u{1F600} \u{1F680}\t\u{202E}  ";
    let cleaned = "Line one\n\nLine two \u{1F600} \u{1F680}";
    let (thumbnail, data, _, _) = photo(12_000);
    let response = a
        .node()
        .item_send(
            Some(b.id),
            None,
            "photo",
            &thumbnail,
            &data,
            Some(2),
            Some(2),
            None,
            Some(raw.to_string()),
        )
        .await;
    assert!(response.ok, "{:?}", response.error);
    let id: Uuid = response.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row = wait_incoming(&b, a.id).await;
    assert_eq!(row["caption"], json!(cleaned));
    let own = wait_row_state(&a, Some(b.id), None, id, "sent").await;
    assert_eq!(own["caption"], json!(cleaned));
    assert!(
        b.events_named("item_received")
            .iter()
            .any(|event| event["details"]["caption"] == json!(cleaned)),
        "item_received lacks the caption"
    );
    // A longer caption than 500 characters is refused cleanly, never saved or stuck.
    let overlong = "\u{1F600}".repeat(501);
    let refused = a
        .node()
        .item_send(
            Some(b.id),
            None,
            "photo",
            &thumbnail,
            &data,
            Some(2),
            Some(2),
            None,
            Some(overlong),
        )
        .await;
    assert!(!refused.ok);
    assert!(
        refused
            .error
            .unwrap_or_default()
            .starts_with("item_bad_request"),
        "overlong caption was not refused as a bad request"
    );
    // The sealed index keeps the caption across a restart.
    b.stop().await;
    b.start_direct(&[&a], true).await;
    let after = wait_incoming(&b, a.id).await;
    assert_eq!(after["caption"], json!(cleaned));

    // A hostile offer whose caption is overlong and full of control and direction characters:
    // the photo still completes and the caption is cleaned and capped at 500 characters.
    let item = {
        let mut bytes = jpeg(512);
        bytes.extend_from_slice(&jpeg(1_500));
        bytes
    };
    let hash = pathweft_core::item_hash(&item);
    let wire = Uuid::new_v4();
    let bad_caption = format!(
        "\u{202E}\u{0007}{}\u{2066}\u{200B}",
        "\u{1F600}".repeat(600)
    );
    let bad = match offer(wire, &item, hash, 1) {
        Inner::ItemOffer {
            item_id,
            item_kind,
            group_id,
            total_len,
            piece_size,
            piece_count,
            hash,
            expiry_ms,
            sent_at_ms,
            key,
            voice,
            duration_ms,
            codec,
            store,
            ..
        } => Inner::ItemOffer {
            item_id,
            item_kind,
            group_id,
            total_len,
            piece_size,
            piece_count,
            hash,
            expiry_ms,
            sent_at_ms,
            key,
            photo: Some(pathweft_core::PhotoMeta {
                thumbnail_len: 512,
                width: 2,
                height: 2,
                caption: Some(bad_caption),
            }),
            voice,
            duration_ms,
            codec,
            store,
            page: None,
        },
        _ => unreachable!(),
    };
    deliver(&a, &b, bad).await;
    let pieces = item.len().div_ceil(pathweft_core::ITEM_PIECE_BYTES);
    assert_eq!(pieces, 1);
    let sealed =
        pathweft_core::seal_item_piece(&[7_u8; 32], &wire, 0, 1, item.len() as u32, &hash, &item)
            .unwrap();
    let packet = a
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
    let _ = b.node().state.received(packet).await;
    let bad_row = timeout(Duration::from_secs(30), async {
        loop {
            let list = list_of(&b, Some(a.id), None).await;
            if let Some(row) = find_row(&list, wire)
                && row["state"] == "received"
            {
                return row.clone();
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("hostile caption stalled the photo");
    assert_eq!(bad_row["caption"], json!("\u{1F600}".repeat(500)));
    a.stop().await;
    b.stop().await;

    // Group nearby: all members get the cleaned caption as part of the same photo item.
    let (mut a, mut b, mut c) = (Peer::new("QGA"), Peer::new("QGB"), Peer::new("QGC"));
    a.start_direct(&[&b, &c], true).await;
    b.start_direct(&[&a, &c], true).await;
    c.start_direct(&[&a, &b], true).await;
    let group = group_of(&a, &[&b, &c]).await;
    let group_raw = "Group\ncaption\u{202E}\u{0007} \u{1F600}";
    let group_cleaned = "Group\ncaption \u{1F600}";
    let (thumbnail, data, _, _) = photo(15_600);
    let response = a
        .node()
        .item_send(
            None,
            Some(group),
            "photo",
            &thumbnail,
            &data,
            Some(2),
            Some(2),
            None,
            Some(group_raw.to_string()),
        )
        .await;
    assert!(response.ok, "{:?}", response.error);
    let logical: Uuid = response.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    for peer in [&b, &c] {
        let row = timeout(Duration::from_secs(60), async {
            loop {
                let list = list_of(peer, None, Some(group)).await;
                if let Some(row) = list["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["own"] == false && row["state"] == "received")
                {
                    return row.clone();
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("group member never received the captioned photo");
        assert_eq!(row["caption"], json!(group_cleaned));
    }
    let own = wait_row_state(&a, None, Some(group), logical, "sent").await;
    assert_eq!(own["caption"], json!(group_cleaned));
    assert_eq!(own["recipients_sent"], 2);
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn photo_sent_time_outside_limits_is_stored_but_hidden() {
    let (mut a, mut b) = (Peer::new("SA"), Peer::new("SB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let now = outbox::now_ms().unwrap();
    for bad in [crate::storage::SENT_AT_FLOOR_MS - 1, now + 600_000] {
        let item = jpeg(4_000);
        let wire = Uuid::new_v4();
        let mut inner = offer(wire, &item, pathweft_core::item_hash(&item), 1);
        if let Inner::ItemOffer { sent_at_ms, .. } = &mut inner {
            *sent_at_ms = bad;
        }
        deliver(&a, &b, inner).await;
        timeout(Duration::from_secs(20), async {
            loop {
                let list = list_of(&b, Some(a.id), None).await;
                if let Some(row) = find_row(&list, wire)
                    && row["state"] == "receiving"
                {
                    assert!(row.get("sent_at_ms").is_none(), "{row}");
                    return;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("offer with bad clock {bad} was not listed"));
        let stored = incoming_rows(&b)
            .await
            .into_iter()
            .find(|row| row.item_id == wire)
            .expect("incoming row");
        assert_eq!(stored.sent_at_ms, bad, "the raw sender time stays stored");
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn receiver_restart_resumes_and_sender_restart_keeps_keys() {
    let (mut a, mut b) = (Peer::new("RA"), Peer::new("RB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    // Receiver restart: pieces B already wrote survive and the transfer resumes.
    let id = ok_send(&a, Some(b.id), None, 40_000).await;
    timeout(Duration::from_secs(30), async {
        loop {
            let list = list_of(&b, Some(a.id), None).await;
            let progressed = list["items"].as_array().unwrap().iter().any(|row| {
                row["own"] == false
                    && matches!(
                        row["state"].as_str(),
                        Some("receiving" | "paused" | "received")
                    )
                    && row["progress"].as_u64().unwrap_or(0) > 0
            });
            if progressed {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    b.stop().await;
    b.start_direct(&[&a], true).await;
    let row = wait_incoming(&b, a.id).await;
    let incoming_id: Uuid = row["id"].as_str().unwrap().parse().unwrap();
    let (_, _, _, data) = photo(40_000);
    assert_eq!(read_all(&b, incoming_id, "data").await, data);
    wait_row_state(&a, Some(b.id), None, id, "sent").await;
    // Sender restart before the peer is there: the saved row and its sealed
    // key vault carry the transfer once the route returns.
    let second = ok_send(&a, Some(b.id), None, 9_000).await;
    b.stop().await;
    a.stop().await;
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    wait_row_state(&a, Some(b.id), None, second, "sent").await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn receiver_row_pauses_when_sender_goes_away() {
    let (mut a, mut b) = (Peer::new("PA"), Peer::new("PB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let _id = ok_send(&a, Some(b.id), None, 60_000).await;
    // Wait until B holds a receiving row, then take A away: B pauses the row.
    timeout(Duration::from_secs(30), async {
        loop {
            let list = list_of(&b, Some(a.id), None).await;
            if list["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["own"] == false && row["state"] == "receiving")
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    a.stop().await;
    timeout(Duration::from_secs(30), async {
        loop {
            let list = list_of(&b, Some(a.id), None).await;
            if list["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["own"] == false && row["state"] == "paused")
            {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    a.start_direct(&[&b], true).await;
    wait_incoming(&b, a.id).await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn relayed_photo_keeps_texts_flowing() {
    let (mut a, mut b, mut c) = (Peer::new("YA"), Peer::new("YB"), Peer::new("YC"));
    let (a_ref, b_ref, c_ref) = (
        (a.id, a.key, a.addr),
        (b.id, b.key, b.addr),
        (c.id, c.key, c.addr),
    );
    start_peer_config(&mut b, |cfg| {
        cfg.public_relay = true;
        cfg.forward_secrecy = true;
        cfg.routes = vec![
            Route {
                destination: a_ref.0,
                via: a_ref.2,
                expected_peer: None,
            },
            Route {
                destination: c_ref.0,
                via: c_ref.2,
                expected_peer: None,
            },
        ];
    })
    .await;
    start_peer_config(&mut a, |cfg| {
        cfg.contacts = vec![c_ref.1];
        cfg.forward_secrecy = true;
        cfg.routes = vec![Route {
            destination: c_ref.0,
            via: b_ref.2,
            expected_peer: Some(b_ref.1),
        }];
    })
    .await;
    start_peer_config(&mut c, |cfg| {
        cfg.contacts = vec![a_ref.1];
        cfg.forward_secrecy = true;
        cfg.routes = vec![Route {
            destination: a_ref.0,
            via: b_ref.2,
            expected_peer: None,
        }];
    })
    .await;
    let id = ok_send(&a, Some(c.id), None, 60_000).await;
    // Texts sent while the photo crosses the relay all arrive (the receiver
    // pull window stops pieces filling the relay's queue behind them).
    for text in ["relay-text-1", "relay-text-2"] {
        text_ok(&a, c.id, text).await;
    }
    timeout(Duration::from_secs(60), async {
        while texts_of(&c).len() < 2 {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        texts_of(&c),
        vec!["relay-text-1".to_owned(), "relay-text-2".to_owned()]
    );
    let row = wait_incoming(&c, a.id).await;
    let incoming_id: Uuid = row["id"].as_str().unwrap().parse().unwrap();
    let (_, _, _, data) = photo(60_000);
    assert_eq!(read_all(&c, incoming_id, "data").await, data);
    wait_row_state(&a, Some(c.id), None, id, "sent").await;
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recipient_without_a_nearby_route_waits() {
    let (mut a, b) = (Peer::new("WA"), Peer::new("WB"));
    let b_ref = (b.id, b.key);
    start_peer_config(&mut a, |cfg| {
        cfg.contacts = vec![b_ref.1];
        cfg.forward_secrecy = true;
    })
    .await;
    let can = req_ok(
        &a,
        Request::ItemCanSend {
            contact: Some(b.id),
            group: None,
            kind: "photo".into(),
        },
    )
    .await;
    assert_eq!(can["nearby"], false, "{can}");
    let id = ok_send(&a, Some(b.id), None, 8_000).await;
    sleep(Duration::from_millis(800)).await;
    let list = list_of(&a, Some(b.id), None).await;
    assert_eq!(find_row(&list, id).unwrap()["state"], "waiting");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn blocked_sender_gets_no_answer_and_no_row() {
    let (mut a, mut b) = (Peer::new("BA"), Peer::new("BB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    req_ok(&b, Request::ContactBlock { contact: a.id }).await;
    let id = ok_send(&a, Some(b.id), None, 8_000).await;
    sleep(Duration::from_secs(2)).await;
    let snapshot = b.node().state.items.snapshot_async().await.unwrap();
    assert!(
        snapshot
            .rows
            .iter()
            .all(|row| !matches!(row, crate::items::Row::Incoming(row) if row.sender == a.id)),
        "blocked sender left a row behind"
    );
    let list = list_of(&a, Some(b.id), None).await;
    let row = find_row(&list, id).unwrap();
    assert_ne!(row["state"], "sent");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn group_photo_reaches_members_and_recipients_report() {
    let (mut a, mut b, mut c) = (Peer::new("GA"), Peer::new("GB"), Peer::new("GC"));
    a.start_direct(&[&b, &c], true).await;
    b.start_direct(&[&a, &c], true).await;
    c.start_direct(&[&a, &b], true).await;
    let group = group_of(&a, &[&b, &c]).await;
    let id = ok_send(&a, None, Some(group), 25_000).await;
    for peer in [&b, &c] {
        timeout(Duration::from_secs(60), async {
            loop {
                let list = list_of(peer, None, Some(group)).await;
                if list["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["own"] == false && row["state"] == "received")
                {
                    break;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
    }
    let own = wait_row_state(&a, None, Some(group), id, "sent").await;
    assert_eq!(own["recipients_total"], 2);
    assert_eq!(own["recipients_sent"], 2);
    let recipients = req_ok(&a, Request::ItemRecipients { id }).await;
    assert_eq!(recipients["recipients"].as_array().unwrap().len(), 2);
    assert!(
        recipients["recipients"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["state"] == "sent")
    );
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn member_removed_mid_transfer_stops_their_row() {
    let (mut a, mut b, mut c) = (Peer::new("MA"), Peer::new("MB"), Peer::new("MC"));
    a.start_direct(&[&b, &c], true).await;
    b.start_direct(&[&a, &c], true).await;
    c.start_direct(&[&a, &b], true).await;
    let group = group_of(&a, &[&b, &c]).await;
    c.stop().await;
    let id = ok_send(&a, None, Some(group), 40_000).await;
    // B gets the photo; C is away. Removing C stops C's row on A at once.
    timeout(Duration::from_secs(60), async {
        loop {
            let list = list_of(&b, None, Some(group)).await;
            if list["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["own"] == false && row["state"] == "received")
            {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    group_request(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    timeout(Duration::from_secs(30), async {
        loop {
            let recipients = req_ok(&a, Request::ItemRecipients { id }).await;
            let crow = recipients["recipients"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["member"] == c.id.to_string());
            if crow.is_some_and(|row| row["state"] == "failed") {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_pieces_are_dropped_and_the_photo_still_lands() {
    let (mut a, mut b, mut c) = (Peer::new("HA"), Peer::new("HB"), Peer::new("HC"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    c.start_direct(&[&b], true).await;
    let id = ok_send(&a, Some(b.id), None, 30_000).await;
    // B holds a receiving row; note its transfer id.
    timeout(Duration::from_secs(30), async {
        loop {
            let snap = b.node().state.items.snapshot_async().await.unwrap();
            if snap.rows.iter().any(
                |row| matches!(row, crate::items::Row::Incoming(row) if row.state.is_incomplete()),
            ) {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let wire_id = {
        let snap = b.node().state.items.snapshot_async().await.unwrap();
        snap.rows
            .iter()
            .find_map(|row| match row {
                crate::items::Row::Incoming(row) if row.sender == a.id => Some(row.item_id),
                _ => None,
            })
            .unwrap()
    };
    let forged = |identity: &Identity, index: u32, fill: u8| {
        identity
            .seal(
                b.key,
                Payload::ItemPiece {
                    item_id: wire_id,
                    index,
                    data: pathweft_core::encode_item_piece(&vec![fill; 3088]),
                },
            )
            .unwrap()
    };
    // Wrong sender (C seals a piece for A's item): dropped, no write.
    let c_identity = c.node().state.identity.clone();
    let _ = b.node().state.received(forged(&c_identity, 0, 9)).await;
    // Right sender, wrong bytes (does not open under the row key): dropped.
    let a_identity = a.node().state.identity.clone();
    let _ = b.node().state.received(forged(&a_identity, 0, 3)).await;
    // The real transfer still completes from the sender's wants.
    let row = wait_incoming(&b, a.id).await;
    let incoming_id: Uuid = row["id"].as_str().unwrap().parse().unwrap();
    let (_, _, _, data) = photo(30_000);
    assert_eq!(read_all(&b, incoming_id, "data").await, data);
    wait_row_state(&a, Some(b.id), None, id, "sent").await;
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn third_offer_from_one_sender_waits_for_a_place() {
    let (mut a, mut b) = (Peer::new("FA"), Peer::new("FB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    // Wait until A's session to B speaks, then craft three offers by hand:
    // the store keeps at most two incomplete rows per sender.
    timeout(Duration::from_secs(30), async {
        let sessions = a.node().state.sessions.as_ref().unwrap();
        loop {
            let guard = sessions.lock(b.id).await.unwrap();
            if sessions.peer_speaks_locked(&guard).unwrap() {
                break;
            }
            drop(guard);
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let mut wires = Vec::new();
    for _ in 0..3 {
        let thumbnail = jpeg(512);
        let data = jpeg(9_000);
        let mut item = thumbnail.clone();
        item.extend_from_slice(&data);
        let wire = Uuid::new_v4();
        wires.push(wire);
        let inner = Inner::ItemOffer {
            item_id: wire,
            item_kind: pathweft_core::ItemKind::Photo,
            group_id: None,
            total_len: item.len() as u32,
            piece_size: pathweft_core::ITEM_PIECE_BYTES as u32,
            piece_count: item.len().div_ceil(pathweft_core::ITEM_PIECE_BYTES) as u16,
            hash: pathweft_core::item_hash(&item),
            expiry_ms: outbox::now_ms().unwrap() + 24 * 60 * 60 * 1000,
            sent_at_ms: outbox::now_ms().unwrap(),
            key: [7_u8; 32],
            photo: Some(pathweft_core::PhotoMeta {
                thumbnail_len: thumbnail.len() as u32,
                width: 2,
                height: 2,
                caption: None,
            }),
            voice: None,
            duration_ms: None,
            codec: None,
            page: None,
            store: None,
        };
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
        let packet = a
            .node()
            .state
            .identity
            .seal(b.key, Payload::secure(&sealed.header, &sealed.ciphertext))
            .unwrap();
        let _ = b.node().state.received(packet).await;
    }
    // Two are taken; the third leaves no row and is not refused for good.
    sleep(Duration::from_secs(1)).await;
    let snap = b.node().state.items.snapshot_async().await.unwrap();
    let held: Vec<Uuid> = snap
        .rows
        .iter()
        .filter_map(|row| match row {
            crate::items::Row::Incoming(row) if row.sender == a.id => {
                assert!(row.state.is_incomplete());
                Some(row.item_id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(held.len(), 2);
    assert!(!held.contains(&wires[2]));
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn contract_shapes_and_error_prefixes() {
    let (mut a, mut b) = (Peer::new("CA"), Peer::new("CB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    // item_space: exact keys, and answering changes nothing (same revision).
    let space1 = req_ok(&a, Request::ItemSpace).await;
    let keys: Vec<&str> = space1
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut expected = vec![
        "used",
        "limit",
        "per_chat_limit",
        "count",
        "kinds",
        "waiting_to_send",
        "waiting_limit",
    ];
    let mut keys = keys;
    keys.sort_unstable();
    expected.sort_unstable();
    assert_eq!(keys, expected);
    let revision = req_ok(&a, Request::ItemRevision).await["revision"].clone();
    req_ok(&a, Request::ItemSpace).await;
    assert_eq!(
        req_ok(&a, Request::ItemRevision).await["revision"],
        revision
    );
    // Bad chat: both or neither.
    let both = req(
        &a,
        Request::ItemList {
            contact: Some(b.id),
            group: Some(b.id),
            start: 0,
            limit: None,
        },
    )
    .await;
    assert!(both.error.unwrap().starts_with("item_bad_chat"));
    let neither = req(
        &a,
        Request::ItemCanSend {
            contact: None,
            group: None,
            kind: "photo".into(),
        },
    )
    .await;
    assert!(neither.error.unwrap().starts_with("item_bad_chat"));
    let bad_kind = req(
        &a,
        Request::ItemCanSend {
            contact: Some(b.id),
            group: None,
            kind: "video".into(),
        },
    )
    .await;
    assert!(bad_kind.error.unwrap().starts_with("item_unknown_kind"));
    let bad_part = req(
        &a,
        Request::ItemRead {
            id: Uuid::new_v4(),
            part: "middle".into(),
            offset: 0,
            max: None,
        },
    )
    .await;
    assert!(bad_part.error.unwrap().starts_with("item_bad_request"));
    let missing = req(&a, Request::ItemDelete { id: Uuid::new_v4() }).await;
    assert!(missing.error.unwrap().starts_with("item_not_found"));
    // An APP1 segment (EXIF) makes the send fail as a bad file before saving.
    let mut app1 = jpeg(8_000);
    app1.splice(2..2, [0xFF, 0xE1, 0x00, 0x04, 0x00, 0x00]);
    let (thumb_b64, ..) = photo(8_000);
    let response = a
        .node()
        .item_send(
            Some(b.id),
            None,
            "photo",
            &thumb_b64,
            &B64.encode(&app1),
            Some(2),
            Some(2),
            None,
            None,
        )
        .await;
    assert!(!response.ok);
    assert!(response.error.unwrap().starts_with("item_bad_file"));
    // A real send: revision rises, row keys are exactly the contract's.
    let before = req_ok(&a, Request::ItemRevision).await["revision"]
        .as_u64()
        .unwrap();
    let id = ok_send(&a, Some(b.id), None, 8_000).await;
    let after = req_ok(&a, Request::ItemRevision).await;
    assert!(after["revision"].as_u64().unwrap() > before);
    let own = wait_row_state(&a, Some(b.id), None, id, "sent").await;
    let own_keys: Vec<&str> = own
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    for key in [
        "id",
        "kind",
        "own",
        "author",
        "created_ms",
        "size",
        "thumbnail_size",
        "width",
        "height",
        "thumbnail_ready",
        "state",
        "retry",
    ] {
        assert!(
            own_keys.contains(&key),
            "own row missing {key}: {own_keys:?}"
        );
    }
    assert!(
        own.get("expires_ms").is_none(),
        "sent rows leave expires_ms out"
    );
    let incoming = wait_incoming(&b, a.id).await;
    let in_keys: Vec<&str> = incoming
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    for key in [
        "id",
        "kind",
        "own",
        "author",
        "created_ms",
        "size",
        "thumbnail_size",
        "width",
        "height",
        "thumbnail_ready",
        "state",
        "retry",
    ] {
        assert!(
            in_keys.contains(&key),
            "incoming row missing {key}: {in_keys:?}"
        );
    }
    assert!(incoming.get("expires_ms").is_none());
    assert!(
        incoming.get("progress").is_none(),
        "received rows leave progress out"
    );
    a.stop().await;
    b.stop().await;
}

#[test]
fn piece_write_timeout_counts_as_maybe_sent() {
    let timed_out = anyhow::anyhow!("protected link write timed out");
    assert!(super::super::items::item_write_maybe_sent(&timed_out));
    let full = anyhow::anyhow!("protected link bulk send queue is full");
    assert!(!super::super::items::item_write_maybe_sent(&full));
}

// ----- adapter links (how two phones meet over Bluetooth: no routes at all) -----

async fn start_adapter(peer: &mut Peer, contacts: &[&Peer]) {
    let keys: Vec<PublicKey> = contacts.iter().map(|c| c.key).collect();
    let config: Config = serde_json::from_value(json!({
        "name": peer.name,
        "identity": peer.dir.0.join("identity.json"),
        "control_socket": peer.dir.0.join("control.sock"),
        "listen": peer.addr,
        "adapter_socket": peer.dir.0.join("adapter.sock"),
        "contacts": keys,
        "discovery": true,
        "forward_secrecy": true,
    }))
    .unwrap();
    let events = peer.events.clone();
    peer.node = Some(
        Node::start(config, Arc::new(move |v| events.lock().unwrap().push(v)))
            .await
            .unwrap(),
    );
}

/// The byte pipe of the Bluetooth adapters, at `rate` bytes a second each way
/// (0 = as fast as it goes). Aborting the task is a lost link.
async fn radio(a: &Peer, b: &Peer, rate: Arc<AtomicU64>) -> tokio::task::JoinHandle<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let attach = async |peer: &Peer, role| {
        let mut stream = UnixStream::connect(peer.dir.0.join("adapter.sock"))
            .await
            .unwrap();
        let body = serde_json::to_vec(&crate::AdapterAttach {
            adapter: 1,
            role,
            kind: DiscoveryLinkKind::Ble,
            slot: "test-ble".to_owned(),
            expected_peer: None,
            transport: None,
        })
        .unwrap();
        stream.write_u32(body.len() as u32).await.unwrap();
        stream.write_all(&body).await.unwrap();
        stream
    };
    let left = attach(a, AdapterRole::Initiator).await;
    let right = attach(b, AdapterRole::Responder).await;
    tokio::spawn(async move {
        let (mut left_read, mut left_write) = left.into_split();
        let (mut right_read, mut right_write) = right.into_split();
        async fn carry(
            from: &mut tokio::net::unix::OwnedReadHalf,
            to: &mut tokio::net::unix::OwnedWriteHalf,
            rate: &AtomicU64,
        ) {
            let mut chunk = [0_u8; 1024];
            let mut free_at = tokio::time::Instant::now();
            loop {
                let Ok(read @ 1..) = from.read(&mut chunk).await else {
                    return;
                };
                let rate = rate.load(Ordering::Relaxed);
                if rate > 0 {
                    free_at = free_at.max(tokio::time::Instant::now())
                        + Duration::from_secs_f64(read as f64 / rate as f64);
                    tokio::time::sleep_until(free_at).await;
                }
                if to.write_all(&chunk[..read]).await.is_err() {
                    return;
                }
            }
        }
        tokio::select! {
            _ = carry(&mut left_read, &mut right_write, &rate) => {}
            _ = carry(&mut right_read, &mut left_write, &rate) => {}
        }
    })
}

fn progress_on(list: &Value, own: bool) -> u64 {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["own"] == own)
        .map(|row| {
            if row["state"] == "received" || row["state"] == "sent" {
                100
            } else {
                row["progress"].as_u64().unwrap_or(0)
            }
        })
        .max()
        .unwrap_or(0)
}

async fn wait_progress(peer: &Peer, contact: NodeId, own: bool, at_least: u64) {
    timeout(Duration::from_secs(120), async {
        while progress_on(&list_of(peer, Some(contact), None).await, own) < at_least {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("progress {at_least} never reached on {}", peer.name))
}

/// One text, timed from the send until its receipt came back.
async fn timed_text(peer: &Peer, to: NodeId, text: &str) -> Duration {
    let started = tokio::time::Instant::now();
    text_ok(peer, to, text).await;
    started.elapsed()
}

async fn timed_group_text(from: &Peer, to: &Peer, group: NodeId, text: &str) -> Duration {
    let started = tokio::time::Instant::now();
    group_request(
        from,
        Request::GroupMessageSend {
            group,
            text: text.into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    timeout(Duration::from_secs(60), async {
        loop {
            let held = group_request(to, Request::GroupMessages { group, start: 0 }).await;
            if held.to_string().contains(text) {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("group text");
    started.elapsed()
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

/// A slow Bluetooth-like link: 64 KiB a second each way. The envelope of one
/// 3 KiB piece is about 16 KB, about 21 KB (a third of a second) on the link.
const RADIO_RATE: u64 = 64 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_photos_over_a_slow_radio_do_not_slow_texts_receipts_or_group_texts() {
    let (mut a, mut b) = (Peer::new("SA"), Peer::new("SB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let group = group_of(&a, &[&b]).await;
    a.stop().await;
    b.stop().await;
    start_adapter(&mut a, &[&b]).await;
    start_adapter(&mut b, &[&a]).await;
    let rate = Arc::new(AtomicU64::new(RADIO_RATE));
    let link = radio(&a, &b, rate).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    // Warm up sessions, then measure with nothing else on the link.
    for (from, to) in [(&a, b.id), (&b, a.id)] {
        text_ok(from, to, "warm").await;
    }
    timed_group_text(&a, &b, group, "warm group").await;
    let (mut texts, mut group_texts) = (Vec::new(), Vec::new());
    for n in 0..5 {
        texts.push(timed_text(&a, b.id, &format!("base a {n}")).await);
        texts.push(timed_text(&b, a.id, &format!("base b {n}")).await);
        group_texts.push(timed_group_text(&a, &b, group, &format!("base group {n}")).await);
    }
    // One 67-piece photo, a to b: a text of a waits behind at most one piece.
    // The piece's time on this link is learned from the photo itself, so the
    // limits follow the machine's load (a loaded run once failed a fixed limit
    // while the frame trace showed the text waiting behind one piece, not two).
    let single_started = tokio::time::Instant::now();
    let single = ok_send(&a, Some(b.id), None, 204_800).await;
    wait_progress(&b, a.id, false, 5).await;
    let mut one_way = Vec::new();
    for n in 0..5 {
        one_way.push(timed_text(&a, b.id, &format!("one {n}")).await);
    }
    assert!(progress_on(&list_of(&b, Some(a.id), None).await, false) < 100);
    wait_row_state(&a, Some(b.id), None, single, "sent").await;
    let single_took = single_started.elapsed();
    let pieces = (204_800_u64 + 512).div_ceil(pathweft_core::ITEM_PIECE_BYTES as u64) as u32;
    let piece_time = single_took / pieces;
    let worst_one = *one_way.iter().max().unwrap();
    let loaded_one = median(one_way);
    let base_max = *texts.iter().max().unwrap();
    let base_group_max = *group_texts.iter().max().unwrap();
    // A 69-piece photo each way.
    let started = tokio::time::Instant::now();
    let from_a = ok_send(&a, Some(b.id), None, 204_800).await;
    let from_b = ok_send(&b, Some(a.id), None, 204_800).await;
    // The first photo is already a finished row on both sides.
    timeout(Duration::from_secs(60), async {
        loop {
            let both = [(&a, b.id), (&b, a.id)];
            let mut moving = 0;
            for (peer, contact) in both {
                let list = list_of(peer, Some(contact), None).await;
                moving += usize::from(list["items"].as_array().unwrap().iter().any(|row| {
                    row["own"] == false && row["progress"].as_u64().is_some_and(|p| p >= 5)
                }));
            }
            if moving == 2 {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("both photos moving");
    let (mut busy, mut busy_group) = (Vec::new(), Vec::new());
    for n in 0..5 {
        busy.push(timed_text(&a, b.id, &format!("busy a {n}")).await);
        busy.push(timed_text(&b, a.id, &format!("busy b {n}")).await);
        busy_group.push(timed_group_text(&a, &b, group, &format!("busy group {n}")).await);
    }
    assert!(
        list_of(&b, Some(a.id), None).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["own"] == false && row["state"] == "receiving"),
        "the photo finished before the texts were measured"
    );
    wait_row_state(&a, Some(b.id), None, from_a, "sent").await;
    wait_row_state(&b, Some(a.id), None, from_b, "sent").await;
    let took = started.elapsed();
    let worst = *busy.iter().max().unwrap();
    let worst_group = *busy_group.iter().max().unwrap();
    let (base, base_group) = (median(texts), median(group_texts));
    let (loaded, loaded_group) = (median(busy), median(busy_group));
    println!(
        "MEASURED text+receipt median {base:?} idle (worst {base_max:?}), {loaded:?} with two photos (worst {worst:?}); \
         group text median {base_group:?} idle (worst {base_group_max:?}), {loaded_group:?} with photos (worst {worst_group:?}); \
         two 200 KiB photos both ways in {took:?}; one photo one way in {single_took:?} (~{piece_time:?} a piece): \
         text median {loaded_one:?} (worst {worst_one:?})"
    );
    // One piece may be ahead of the text and one of its receipt. The idle
    // longest text is the baseline, so a loaded machine does not fail the test.
    assert!(
        worst_one <= base_max + piece_time + Duration::from_millis(100),
        "one photo: text {worst_one:?} against idle worst {base_max:?} + one piece {piece_time:?}"
    );
    let allowed = base_max + piece_time * 2 + Duration::from_millis(150);
    assert!(
        worst <= allowed,
        "text {worst:?} against idle worst {base_max:?} + two pieces {piece_time:?} x 2"
    );
    let allowed_group = base_group_max + piece_time * 2 + Duration::from_millis(150);
    assert!(
        worst_group <= allowed_group,
        "group text {worst_group:?} against idle worst {base_group_max:?} + two pieces {piece_time:?} x 2"
    );
    link.abort();
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_radio_link_pauses_and_resumes_and_both_restarts_keep_progress() {
    let (mut a, mut b) = (Peer::new("LA"), Peer::new("LB"));
    start_adapter(&mut a, &[&b]).await;
    start_adapter(&mut b, &[&a]).await;
    let rate = Arc::new(AtomicU64::new(2 * RADIO_RATE));
    let link = radio(&a, &b, rate.clone()).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    let id = ok_send(&a, Some(b.id), None, 200_000).await;
    wait_progress(&b, a.id, false, 10).await;
    link.abort();
    wait_row_state_any(&b, a.id, "paused").await;
    wait_row_state(&a, Some(b.id), None, id, "waiting").await;
    // The receiver restarts while apart, the sender too.
    let held = progress_on(&list_of(&b, Some(a.id), None).await, false);
    b.stop().await;
    start_adapter(&mut b, &[&a]).await;
    assert!(
        progress_on(&list_of(&b, Some(a.id), None).await, false) > 0,
        "had {held}"
    );
    a.stop().await;
    start_adapter(&mut a, &[&b]).await;
    let link = radio(&a, &b, rate).await;
    let row = wait_incoming(&b, a.id).await;
    let incoming: Uuid = row["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(read_all(&b, incoming, "data").await, photo(200_000).3);
    wait_row_state(&a, Some(b.id), None, id, "sent").await;
    link.abort();
    a.stop().await;
    b.stop().await;
}

async fn wait_row_state_any(peer: &Peer, contact: NodeId, state: &str) {
    timeout(Duration::from_secs(60), async {
        loop {
            let list = list_of(peer, Some(contact), None).await;
            if list["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["state"] == state)
            {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{state} never reached on {}", peer.name))
}

// ----- helpers -----

async fn incoming_rows(peer: &Peer) -> Vec<crate::items::IncomingRow> {
    peer.node()
        .state
        .items
        .snapshot_async()
        .await
        .unwrap()
        .rows
        .into_iter()
        .filter_map(|row| match row {
            Row::Incoming(row) => Some(row),
            Row::Outgoing(_) => None,
        })
        .collect()
}

/// Build one hand-made ratchet message from `a` to `b`.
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

/// Deliver one hand-made ratchet message from `a` to `b`.
async fn deliver(a: &Peer, b: &Peer, inner: Inner) {
    let packet = sealed_message(a, b, inner).await;
    let _ = b.node().state.received(packet).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn photos_never_cross_the_internet() {
    let (mut a, mut b) = (Peer::new("NIA"), Peer::new("NIB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let item = jpeg(4_000);
    let hash = pathweft_core::item_hash(&item);
    let pieces = item.len().div_ceil(pathweft_core::ITEM_PIECE_BYTES) as u16;
    // A valid offer from the internet endpoint leaves no row behind.
    let wire = Uuid::new_v4();
    let internet_offer = sealed_message(&a, &b, offer(wire, &item, hash, 1)).await;
    let _ = internet::as_internet(b.node().state.received(internet_offer)).await;
    sleep(Duration::from_millis(800)).await;
    assert!(
        incoming_rows(&b).await.is_empty(),
        "an internet offer wrote a row"
    );
    // A valid offer over the nearby link starts a row; a valid piece from the
    // internet endpoint does not count as received.
    let wire = Uuid::new_v4();
    deliver(&a, &b, offer(wire, &item, hash, 1)).await;
    timeout(Duration::from_secs(10), async {
        while incoming_rows(&b).await.is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the nearby offer was accepted");
    let chunk = &item[..pathweft_core::ITEM_PIECE_BYTES.min(item.len())];
    let sealed = pathweft_core::seal_item_piece(
        &[7_u8; 32],
        &wire,
        0,
        pieces,
        item.len() as u32,
        &hash,
        chunk,
    )
    .unwrap();
    let packet = a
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
    let _ = internet::as_internet(b.node().state.received(packet)).await;
    sleep(Duration::from_millis(500)).await;
    assert!(
        incoming_rows(&b).await[0].received.is_empty(),
        "an internet piece was written"
    );
    a.stop().await;
    b.stop().await;
}

/// Rule: a disk fault (a full or unwritable phone) is reported as its own
/// storage error, leaves no row and does not stop the node.
#[tokio::test(flavor = "multi_thread")]
async fn a_disk_fault_on_send_is_reported_and_leaves_no_row() {
    let (mut a, mut b) = (Peer::new("DFA"), Peer::new("DFB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let items = a.dir.0.join("control.sock.items");
    fs::set_permissions(&items, fs::Permissions::from_mode(0o500)).unwrap();
    let (response, _) = send_photo(&a, Some(b.id), None, 8_000).await;
    fs::set_permissions(&items, fs::Permissions::from_mode(0o700)).unwrap();
    let error = response.error.unwrap_or_default();
    assert!(error.starts_with("item_storage"), "{error}");
    assert!(outgoing_rows(&a).await.is_empty());
    assert_eq!(req_ok(&a, Request::ItemSpace).await["used"], 0);
    a.stop().await;
    b.stop().await;
}

/// Rule: only contacts and group members can send photos. An offer from a
/// node that is not a pinned contact of the receiver leaves no row behind.
#[tokio::test(flavor = "multi_thread")]
async fn only_contacts_and_group_members_can_send_photos() {
    let (mut a, mut b, mut stranger, mut nonmember) = (
        Peer::new("SCA"),
        Peer::new("SCB"),
        Peer::new("SCC"),
        Peer::new("SCD"),
    );
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a, &nonmember], true).await;
    stranger.start_direct(&[&b], true).await;
    nonmember.start_direct(&[&b], true).await;
    let group = group_of(&a, &[&b]).await;
    let item = jpeg(4_000);
    let hash = pathweft_core::item_hash(&item);
    // A node that is not a pinned contact of B.
    deliver(&stranger, &b, offer(Uuid::new_v4(), &item, hash, 1)).await;
    sleep(Duration::from_millis(800)).await;
    assert!(
        incoming_rows(&b).await.is_empty(),
        "a stranger's offer wrote a row"
    );
    // A pinned contact of B who is not a member of the group.
    let mut grouped = offer(Uuid::new_v4(), &item, hash, 1);
    if let Inner::ItemOffer { group_id, .. } = &mut grouped {
        *group_id = Some(group);
    }
    deliver(&nonmember, &b, grouped).await;
    sleep(Duration::from_millis(800)).await;
    assert!(
        incoming_rows(&b).await.is_empty(),
        "a non-member's group offer wrote a row"
    );
    a.stop().await;
    b.stop().await;
    stranger.stop().await;
    nonmember.stop().await;
}

fn offer(wire: Uuid, item: &[u8], hash: [u8; 32], expires_in_days: u64) -> Inner {
    Inner::ItemOffer {
        item_id: wire,
        item_kind: pathweft_core::ItemKind::Photo,
        group_id: None,
        total_len: item.len() as u32,
        piece_size: pathweft_core::ITEM_PIECE_BYTES as u32,
        piece_count: item.len().div_ceil(pathweft_core::ITEM_PIECE_BYTES) as u16,
        hash,
        expiry_ms: outbox::now_ms().unwrap() + expires_in_days * 24 * 60 * 60 * 1000,
        sent_at_ms: outbox::now_ms().unwrap(),
        key: [7_u8; 32],
        photo: Some(pathweft_core::PhotoMeta {
            thumbnail_len: 512,
            width: 2,
            height: 2,
            caption: None,
        }),
        voice: None,
        duration_ms: None,
        codec: None,
        page: None,
        store: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_offers_are_refused_quietly_with_no_row_or_notice() {
    let (mut a, mut b) = (Peer::new("OUA"), Peer::new("OUB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let item = vec![0x5A_u8; 4_000];
    let wire = Uuid::new_v4();
    let mut voice = offer(wire, &item, pathweft_core::item_hash(&item), 1);
    if let Inner::ItemOffer {
        item_kind,
        photo,
        voice: voice_meta,
        duration_ms,
        codec,
        ..
    } = &mut voice
    {
        *item_kind = pathweft_core::ItemKind::Voice;
        *photo = None;
        *voice_meta = Some(pathweft_core::VoiceMeta { waveform_len: 64 });
        *duration_ms = Some(5_000);
        *codec = Some(pathweft_core::ItemCodec::AacLcMp4);
    }
    deliver(&a, &b, voice).await;
    sleep(Duration::from_millis(600)).await;
    assert!(
        incoming_rows(&b).await.is_empty(),
        "unsupported voice offer wrote a row"
    );
    assert!(
        b.events_named("item_received").is_empty(),
        "unsupported voice offer posted a notice"
    );
    assert_eq!(req_ok(&b, Request::ItemSpace).await["used"], 0);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_voice_offer_flood_from_one_contact_cannot_block_another_contacts_done() {
    let (mut a, mut b, mut c) = (Peer::new("FA"), Peer::new("FB"), Peer::new("FC"));
    a.start_direct(&[&b], true).await;
    c.start_direct(&[&b], true).await;
    // B knows A but has no route back to A: answers to A stay waiting.
    let (c_ref, a_key) = ((c.id, c.addr), a.key);
    start_peer_config(&mut b, |cfg| {
        cfg.contacts = vec![a_key, c.key];
        cfg.routes = vec![Route {
            destination: c_ref.0,
            via: c_ref.1,
            expected_peer: None,
        }];
        cfg.forward_secrecy = true;
    })
    .await;
    let item = vec![0x5A_u8; 4_000];
    let hash = pathweft_core::item_hash(&item);
    for _ in 0..70 {
        let wire = Uuid::new_v4();
        let mut voice = offer(wire, &item, hash, 1);
        if let Inner::ItemOffer {
            item_kind,
            photo,
            voice: voice_meta,
            duration_ms,
            codec,
            ..
        } = &mut voice
        {
            *item_kind = pathweft_core::ItemKind::Voice;
            *photo = None;
            *voice_meta = Some(pathweft_core::VoiceMeta { waveform_len: 64 });
            *duration_ms = Some(5_000);
            *codec = Some(pathweft_core::ItemCodec::AacLcMp4);
        }
        deliver(&a, &b, voice).await;
    }
    // C's photo still completes and B's `done` goes out.
    let id = ok_send(&c, Some(b.id), None, 4_000).await;
    timeout(Duration::from_secs(15), async {
        loop {
            let list = list_of(&c, Some(b.id), None).await;
            if find_row(&list, id).is_some_and(|row| row["state"] == "sent") {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("a flood from A blocked C's done answer");
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn endless_offers_stop_writing_and_far_expiries_and_bad_bytes_are_refused() {
    let (mut a, mut b) = (Peer::new("EA"), Peer::new("EB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let item = jpeg(4_000);
    let hash = pathweft_core::item_hash(&item);
    // Longer than 7 days (plus the store's one day of clock grace): no row.
    deliver(&a, &b, offer(Uuid::new_v4(), &item, hash, 9)).await;
    assert!(incoming_rows(&b).await.is_empty());
    // Pieces that open under the key but do not add up to the offered hash.
    let wire = Uuid::new_v4();
    let wrong = [3_u8; 32];
    deliver(&a, &b, offer(wire, &item, wrong, 1)).await;
    for (index, chunk) in item.chunks(pathweft_core::ITEM_PIECE_BYTES).enumerate() {
        let piece = |data: &[u8]| {
            let sealed = pathweft_core::seal_item_piece(
                &[7_u8; 32],
                &wire,
                index as u32,
                2,
                item.len() as u32,
                &wrong,
                data,
            );
            a.node()
                .state
                .identity
                .seal(
                    b.key,
                    Payload::ItemPiece {
                        item_id: wire,
                        index: index as u32,
                        data: pathweft_core::encode_item_piece(&sealed.unwrap()),
                    },
                )
                .unwrap()
        };
        // A piece of the wrong size is not written.
        if let Ok(short) = pathweft_core::seal_item_piece(
            &[7_u8; 32],
            &wire,
            index as u32,
            2,
            item.len() as u32,
            &wrong,
            &chunk[..chunk.len() - 1],
        ) {
            let packet = a
                .node()
                .state
                .identity
                .seal(
                    b.key,
                    Payload::ItemPiece {
                        item_id: wire,
                        index: index as u32,
                        data: pathweft_core::encode_item_piece(&short),
                    },
                )
                .unwrap();
            let _ = b.node().state.received(packet).await;
            assert!(
                incoming_rows(&b).await[0]
                    .received
                    .iter()
                    .all(|range| !(range.start..range.end).contains(&(index as u32)))
            );
        }
        let _ = b.node().state.received(piece(chunk)).await;
    }
    timeout(Duration::from_secs(30), async {
        while incoming_rows(&b).await[0].state != IncomingState::Failed(IncomingFailReason::Broken)
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("broken");
    // Far more offers than the limit: at most two incomplete rows and four failed
    // ones, and after the limit nothing is written at all.
    for _ in 0..40 {
        deliver(&a, &b, offer(Uuid::new_v4(), &item, hash, 1)).await;
    }
    let rows = incoming_rows(&b).await;
    assert!(rows.len() <= 6, "{}", rows.len());
    assert!(rows.iter().filter(|row| row.state.is_incomplete()).count() <= 2);
    sleep(Duration::from_millis(600)).await;
    let ids = |rows: Vec<crate::items::IncomingRow>| {
        rows.into_iter().map(|row| row.item_id).collect::<Vec<_>>()
    };
    let before = ids(incoming_rows(&b).await);
    for _ in 0..10 {
        deliver(&a, &b, offer(Uuid::new_v4(), &item, hash, 1)).await;
    }
    assert_eq!(ids(incoming_rows(&b).await), before);
    // Texts still pass: the ratchet stayed in step through all of it.
    text_ok(&a, b.id, "still in step").await;
    a.stop().await;
    b.stop().await;
}

async fn outgoing_rows(peer: &Peer) -> Vec<crate::items::OutgoingRow> {
    peer.node()
        .state
        .items
        .snapshot_async()
        .await
        .unwrap()
        .rows
        .into_iter()
        .filter_map(|row| match row {
            Row::Outgoing(row) => Some(row),
            Row::Incoming(_) => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn wants_from_strangers_are_ignored_and_endless_wants_end_the_row() {
    let (mut a, mut b) = (Peer::new("QA"), Peer::new("QB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    // B never answers the offers itself: the wants below are the only ones.
    req_ok(&b, Request::ContactBlock { contact: a.id }).await;
    let id = ok_send(&a, Some(b.id), None, 8_000).await;
    let row = outgoing_rows(&a).await.remove(0);
    let want = |status, ranges| crate::node::items::ItemWantMsg {
        item_id: row.wire_item_id,
        status,
        ranges,
        reason: None,
    };
    let all = vec![pathweft_core::PieceRange {
        start: 0,
        end: u32::from(row.piece_count),
    }];
    // Someone else's `done` changes nothing.
    let stranger = Peer::new("QS");
    a.node().state.item_want_received(
        stranger.id,
        None,
        want(pathweft_core::ItemWantStatus::Done, Vec::new()),
    );
    sleep(Duration::from_millis(600)).await;
    assert!(outgoing_rows(&a).await[0].state.is_waiting());
    timeout(Duration::from_secs(60), async {
        loop {
            a.node().state.item_want_received(
                b.id,
                None,
                want(pathweft_core::ItemWantStatus::Missing, all.clone()),
            );
            if !outgoing_rows(&a).await[0].state.is_waiting() {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("the row ends");
    let row_now = wait_row_state(&a, Some(b.id), None, id, "failed").await;
    assert_eq!(row_now["reason"], "refused");
    // Ended is ended: a late `done` does not revive it.
    a.node().state.item_want_received(
        b.id,
        None,
        want(pathweft_core::ItemWantStatus::Done, Vec::new()),
    );
    sleep(Duration::from_millis(600)).await;
    assert!(matches!(
        outgoing_rows(&a).await[0].state,
        OutgoingState::Failed(_)
    ));
    a.stop().await;
    b.stop().await;
}

// ----- full store, retry, expiry, deletion, block -----

/// Fill the whole store of `peer` with finished own items.
async fn fill(peer: &Peer) {
    let store = Arc::clone(&peer.node().state.items);
    tokio::task::spawn_blocking(move || {
        for chat in 0..8_u8 {
            let recipient = Identity::generate().unwrap().public_key().node_id();
            let mut size = 200_000;
            loop {
                let logical = Uuid::new_v4();
                let added = store.add_outgoing(crate::items::AddOutgoing {
                    logical_id: logical,
                    kind: pathweft_core::ItemKind::Photo,
                    meta: crate::items::StoredMeta::Photo {
                        thumbnail_len: 512,
                        width: 2,
                        height: 2,
                        caption: None,
                    },
                    group_id: None,
                    recipients: vec![crate::items::OutgoingRecipient {
                        recipient,
                        wire_item_id: Uuid::new_v4(),
                        key: [chat + 1; 32],
                    }],
                    item: jpeg(size),
                    created_ms: outbox::now_ms().unwrap(),
                    expiry_ms: outbox::now_ms().unwrap() + 60_000,
                    ahead: false,
                });
                if added.is_err() {
                    if size > 1_000 {
                        size = 1_000;
                        continue;
                    }
                    break;
                }
                store
                    .mark_outgoing(logical, recipient, OutgoingState::Sent, None)
                    .unwrap();
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_store_on_either_side_says_so_and_retry_works_after_room() {
    let (mut a, mut b) = (Peer::new("UA"), Peer::new("UB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    fill(&b).await;
    let id = ok_send(&a, Some(b.id), None, 100_000).await;
    let row = wait_row_state(&a, Some(b.id), None, id, "failed").await;
    assert_eq!(row["reason"], "no_room", "{row}");
    assert_eq!(row["retry"], true);
    wait_row_state_any(&b, a.id, "failed").await;
    assert_eq!(
        list_of(&b, Some(a.id), None).await["items"][0]["reason"],
        "space_full"
    );
    // The sender's own store full: refused before anything is saved.
    fill(&a).await;
    let (response, _) = send_photo(&a, Some(b.id), None, 100_000).await;
    assert!(response.error.unwrap().starts_with("item_space_full"));
    // Room again on B: retry delivers under a new transfer id.
    let old_wire = outgoing_rows(&a)
        .await
        .into_iter()
        .find(|row| row.logical_id == id)
        .unwrap()
        .wire_item_id;
    req_ok(&b, Request::ItemDeleteAll { kind: None }).await;
    req_ok(&a, Request::ItemRetry { id }).await;
    let new_wire = outgoing_rows(&a)
        .await
        .into_iter()
        .find(|row| row.logical_id == id)
        .unwrap()
        .wire_item_id;
    assert_ne!(old_wire, new_wire);
    wait_row_state(&a, Some(b.id), None, id, "sent").await;
    wait_incoming(&b, a.id).await;
    let again = req(&a, Request::ItemRetry { id }).await;
    assert!(again.error.unwrap().starts_with("item_not_retryable"));
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn twenty_waiting_items_fill_the_queue_and_they_expire_with_a_retry() {
    let mut a = Peer::new("XA");
    let b = Peer::new("XB");
    let b_key = b.key;
    start_peer_config(&mut a, |cfg| {
        cfg.contacts = vec![b_key];
        cfg.forward_secrecy = true;
    })
    .await;
    let mut ids = Vec::new();
    for _ in 0..20 {
        ids.push(ok_send(&a, Some(b.id), None, 1_000).await);
    }
    let (response, _) = send_photo(&a, Some(b.id), None, 1_000).await;
    assert!(response.error.unwrap().starts_with("item_queue_full"));
    let can = req_ok(
        &a,
        Request::ItemCanSend {
            contact: Some(b.id),
            group: None,
            kind: "photo".into(),
        },
    )
    .await;
    assert_eq!(can["node_ok"], false);
    assert_eq!(can["node_reason"], "queue_full");
    let store = Arc::clone(&a.node().state.items);
    let later = outbox::now_ms().unwrap() + 8 * 24 * 60 * 60 * 1000;
    tokio::task::spawn_blocking(move || store.sweep(later).unwrap())
        .await
        .unwrap();
    let row = wait_row_state(&a, Some(b.id), None, ids[0], "failed").await;
    assert_eq!(row["reason"], "expired");
    assert_eq!(row["retry"], true);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn blocked_group_member_gets_no_row_and_retry_leaves_them_out() {
    let (mut a, mut b, mut c) = (Peer::new("BA"), Peer::new("BB"), Peer::new("BC"));
    a.start_direct(&[&b, &c], true).await;
    b.start_direct(&[&a, &c], true).await;
    c.start_direct(&[&a, &b], true).await;
    let group = group_of(&a, &[&b, &c]).await;
    req_ok(&a, Request::ContactBlock { contact: b.id }).await;
    let id = ok_send(&a, None, Some(group), 3_000).await;
    timeout(Duration::from_secs(30), async {
        loop {
            let recipients = req_ok(&a, Request::ItemRecipients { id }).await;
            if recipients["recipients"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["member"] == json!(c.id) && row["state"] == "sent")
            {
                return recipients;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let recipients = req_ok(&a, Request::ItemRecipients { id }).await;
    let rows = recipients["recipients"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "blocked member got a row: {recipients}");
    assert_eq!(rows[0]["member"], json!(c.id));
    assert!(
        outgoing_rows(&a)
            .await
            .iter()
            .all(|row| row.recipient != b.id || row.logical_id != id),
        "blocked member got a row in the store"
    );
    // Unblocking later must not deliver the photo sent while blocked.
    req_ok(&a, Request::ContactUnblock { contact: b.id }).await;
    sleep(Duration::from_millis(800)).await;
    assert!(
        incoming_rows(&b).await.is_empty(),
        "photo sent while blocked reached the member after unblocking"
    );
    // A failed personal row cannot be re-armed while that contact is blocked.
    let personal = ok_send(&a, Some(b.id), None, 3_000).await;
    wait_row_state(&a, Some(b.id), None, personal, "sent").await;
    let store = Arc::clone(&a.node().state.items);
    tokio::task::spawn_blocking(move || {
        store
            .mark_outgoing(
                personal,
                b.id,
                OutgoingState::Failed(OutgoingFailReason::Expired),
                None,
            )
            .unwrap();
    })
    .await
    .unwrap();
    req_ok(&a, Request::ContactBlock { contact: b.id }).await;
    let wire_before = outgoing_rows(&a)
        .await
        .iter()
        .find(|row| row.logical_id == personal && row.recipient == b.id)
        .unwrap()
        .wire_item_id;
    let response = req(&a, Request::ItemRetry { id: personal }).await;
    assert!(
        !response.ok,
        "retry re-armed a blocked recipient: {:?}",
        response.result
    );
    let rows = outgoing_rows(&a).await;
    let row = rows
        .iter()
        .find(|row| row.logical_id == personal && row.recipient == b.id)
        .unwrap();
    assert_eq!(row.wire_item_id, wire_before);
    assert!(matches!(row.state, OutgoingState::Failed(_)));
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn blocking_and_deleting_a_chat_remove_items_and_group_items_stay() {
    let (mut a, mut b) = (Peer::new("KA"), Peer::new("KB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let group = group_of(&a, &[&b]).await;
    let personal = ok_send(&a, Some(b.id), None, 3_000).await;
    let grouped = ok_send(&a, None, Some(group), 3_000).await;
    wait_row_state(&a, Some(b.id), None, personal, "sent").await;
    wait_row_state(&a, None, Some(group), grouped, "sent").await;
    // Called straight from an async thread, as at node start: it must not panic.
    a.node().forget_personal_messages(b.id).unwrap();
    assert!(
        list_of(&a, Some(b.id), None).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(list_of(&a, None, Some(group)).await["total"], 1);
    // A block during a transfer removes the unfinished rows on both ends of it.
    ok_send(&a, Some(b.id), None, 200_000).await;
    wait_row_state_any(&b, a.id, "receiving").await;
    req_ok(&b, Request::ContactBlock { contact: a.id }).await;
    assert!(
        incoming_rows(&b)
            .await
            .iter()
            .all(|row| !row.state.is_incomplete())
    );
    req_ok(&a, Request::ContactBlock { contact: b.id }).await;
    assert!(
        outgoing_rows(&a)
            .await
            .iter()
            .all(|row| !row.state.is_waiting())
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_removes_items_of_groups_no_longer_held() {
    let (mut a, mut b) = (Peer::new("FGA"), Peer::new("FGB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let group = group_of(&a, &[&b]).await;
    let personal = ok_send(&a, Some(b.id), None, 3_000).await;
    let grouped = ok_send(&a, None, Some(group), 3_000).await;
    wait_row_state(&a, Some(b.id), None, personal, "sent").await;
    wait_row_state(&a, None, Some(group), grouped, "sent").await;
    // Simulate the crash after the group was forgotten but before its items went:
    // forget the group's own store directly, leaving the item rows behind.
    let owner = a.node().state.identity.id();
    a.node()
        .state
        .groups
        .forget(owner, group, || anyhow::Ok(()))
        .await
        .unwrap();
    a.stop().await;
    a.start_direct(&[&b], true).await;
    let snap = a.node().state.items.snapshot_async().await.unwrap();
    assert!(
        snap.rows.iter().all(|row| match row {
            Row::Outgoing(r) => r.group_id.is_none(),
            Row::Incoming(r) => r.group_id.is_none(),
        }),
        "forgotten group items survived the restart"
    );
    assert_eq!(snap.rows.len(), 1, "the personal photo must stay");
    let items_dir = storage::state_path(&a.node().state.control_socket, ".items").unwrap();
    let finals: Vec<String> = fs::read_dir(items_dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".final"))
        .collect();
    assert_eq!(finals, vec![format!("{personal}.final")]);
    a.stop().await;
    b.stop().await;
}

// ----- group-only members -----

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_only_member_gets_a_group_photo_and_sends_one_back() {
    let t = secured_trio().await;
    for (from, to) in [(&t.b, &t.c), (&t.c, &t.b)] {
        let id = {
            timeout(Duration::from_secs(60), async {
                loop {
                    let (response, _) = send_photo(from, None, Some(t.group), 9_000).await;
                    if response.ok {
                        let id = response.result.unwrap()["id"].as_str().unwrap().to_owned();
                        break id.parse::<Uuid>().unwrap();
                    }
                    sleep(Duration::from_millis(200)).await;
                }
            })
            .await
            .expect("send")
        };
        timeout(Duration::from_secs(90), async {
            loop {
                let recipients = req_ok(from, Request::ItemRecipients { id }).await;
                if recipients["recipients"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["member"] == json!(to.id) && row["state"] == "sent")
                {
                    break;
                }
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{} never got {}'s photo", to.name, from.name));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preview_that_is_not_a_plain_jpeg_is_not_handed_out() {
    let a = Peer::new("QA");
    let mut b = Peer::new("QB");
    b.start_direct(&[&a], true).await;
    let mut thumbnail = jpeg(512);
    thumbnail[2..6].copy_from_slice(&[0xFF, 0xE1, 0x00, 0x02]);
    let mut item = thumbnail.clone();
    item.extend(jpeg(9_000));
    let id = Uuid::new_v4();
    let hash = pathweft_core::item_hash(&item);
    let count = item.len().div_ceil(pathweft_core::ITEM_PIECE_BYTES) as u16;
    let now = outbox::now_ms().unwrap();
    let store = &b.node().state.items;
    store
        .accept_incoming_async(crate::items::AcceptIncoming {
            item_id: id,
            sender: a.id,
            group_id: None,
            kind: pathweft_core::ItemKind::Photo,
            meta: crate::items::StoredMeta::Photo {
                thumbnail_len: 512,
                width: 2,
                height: 2,
                caption: None,
            },
            total_len: item.len() as u32,
            piece_size: pathweft_core::ITEM_PIECE_BYTES as u32,
            piece_count: count,
            hash,
            expiry_ms: now + 24 * 60 * 60 * 1000,
            key: [7; 32],
            created_ms: now,
            sent_at_ms: now,
            store: None,
        })
        .await
        .unwrap();
    let piece = pathweft_core::seal_item_piece(
        &[7; 32],
        &id,
        0,
        count,
        item.len() as u32,
        &hash,
        &item[..pathweft_core::ITEM_PIECE_BYTES],
    )
    .unwrap();
    store.write_piece_async(id, 0, piece).await.unwrap();
    let response = req(
        &b,
        Request::ItemRead {
            id,
            part: "thumbnail".into(),
            offset: 0,
            max: None,
        },
    )
    .await;
    assert!(!response.ok, "the preview was handed out");
    assert!(response.error.unwrap().starts_with("item_not_found"));
    b.stop().await;
}

/// Photo commands are the owner's: an app's request cannot even name one.
#[test]
fn no_item_command_exists_for_apps() {
    for command in [
        "item_send",
        "item_list",
        "item_read",
        "item_space",
        "item_delete",
        "item_delete_all",
        "item_retry",
        "item_recipients",
        "item_can_send",
        "item_revision",
    ] {
        let request = json!({"command": command});
        let error = serde_json::from_value::<crate::apps::AppRequest>(request)
            .err()
            .expect("an app request parsed");
        assert!(error.to_string().contains("unknown variant"), "{command}");
    }
}

// ----- after a restart the photo goes on at once -----

#[derive(Clone, Copy, Debug, PartialEq)]
enum Restart {
    Receiver,
    Sender,
    Both,
    /// Everything arrived, the `done` was lost and the receiver restarted.
    LostDone,
}

/// The time from "both phones are up again" until the sender's row says sent.
async fn resume_time(case: Restart) -> Duration {
    let (mut a, mut b) = (Peer::new("ZA"), Peer::new("ZB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    if case == Restart::LostDone {
        b.node().state.items_rt.lock().unwrap().lose_done = true;
    }
    let id = ok_send(&a, Some(b.id), None, 204_800).await;
    if case == Restart::LostDone {
        wait_incoming(&b, a.id).await;
    } else {
        wait_progress(&b, a.id, false, 10).await;
        assert!(progress_on(&list_of(&b, Some(a.id), None).await, false) < 100);
    }
    let receiver = matches!(case, Restart::Receiver | Restart::Both | Restart::LostDone);
    let sender = matches!(case, Restart::Sender | Restart::Both);
    if receiver {
        b.stop().await;
    }
    if sender {
        a.stop().await;
        a.start_direct(&[&b], true).await;
    }
    if receiver {
        b.start_direct(&[&a], true).await;
    }
    let back = tokio::time::Instant::now();
    wait_row_state(&a, Some(b.id), None, id, "sent").await;
    let took = back.elapsed();
    wait_incoming(&b, a.id).await;
    a.stop().await;
    b.stop().await;
    took
}

async fn resumes_soon(case: Restart) {
    let took = resume_time(case).await;
    println!("MEASURED resume {case:?}: {took:?}");
    assert!(took < Duration::from_secs(5), "{case:?} took {took:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_receiver_restart_the_photo_goes_on_at_once() {
    resumes_soon(Restart::Receiver).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_sender_restart_the_photo_goes_on_at_once() {
    resumes_soon(Restart::Sender).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_both_restart_the_photo_goes_on_at_once() {
    resumes_soon(Restart::Both).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_done_is_repeated_at_once_after_a_restart() {
    resumes_soon(Restart::LostDone).await;
}

/// A link that keeps coming back, or a contact that keeps saying so, gets one
/// offer every few seconds and no more.
#[tokio::test(flavor = "multi_thread")]
async fn a_flapping_link_cannot_make_offers_pour_out() {
    let (mut a, mut b) = (Peer::new("FA"), Peer::new("FB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    // B never answers, so the row stays open.
    req_ok(&b, Request::ContactBlock { contact: a.id }).await;
    ok_send(&a, Some(b.id), None, 8_000).await;
    sleep(Duration::from_secs(1)).await;
    let sent = || a.node().state.counters.secure_sent.load(Ordering::Relaxed);
    let resyncs = || a.node().state.items_rt.lock().unwrap().resyncs;
    let (sent_before, resyncs_before) = (sent(), resyncs());
    for _ in 0..200 {
        a.node().state.item_peer_back(b.id, true);
        sleep(Duration::from_millis(10)).await;
    }
    sleep(Duration::from_millis(500)).await;
    assert!(
        resyncs() - resyncs_before <= 2,
        "{}",
        resyncs() - resyncs_before
    );
    assert!(sent() - sent_before <= 2, "{}", sent() - sent_before);
    a.stop().await;
    b.stop().await;
}

/// Texts wait while the store syncs, so a transfer saves the index every eight
/// pieces and at the end, not once a piece.
#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_saves_the_index_every_few_pieces_not_every_piece() {
    let (mut a, mut b) = (Peer::new("WA"), Peer::new("WB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let saves = |peer: &Peer| {
        let store = Arc::clone(&peer.node().state.items);
        async move {
            tokio::task::spawn_blocking(move || store.saves_for_test())
                .await
                .unwrap()
        }
    };
    let before = saves(&b).await;
    let id = ok_send(&a, Some(b.id), None, 204_800).await;
    wait_row_state(&a, Some(b.id), None, id, "sent").await;
    let used = saves(&b).await - before;
    assert!(used <= 20, "{used} saves for 69 pieces");
    a.stop().await;
    b.stop().await;
}

/// The `done` is lost, the person deletes the photo (or the chat), the phone
/// restarts and the sender offers again: it must not come back.
async fn a_deleted_photo_stays_deleted(whole_chat: bool) {
    let (mut a, mut b) = (Peer::new("GA"), Peer::new("GB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    b.node().state.items_rt.lock().unwrap().lose_done = true;
    let id = ok_send(&a, Some(b.id), None, 9_000).await;
    let row = wait_incoming(&b, a.id).await;
    let incoming: Uuid = row["id"].as_str().unwrap().parse().unwrap();
    if whole_chat {
        b.node().forget_personal_messages(a.id).unwrap();
    } else {
        req_ok(&b, Request::ItemDelete { id: incoming }).await;
    }
    b.stop().await;
    b.start_direct(&[&a], true).await;
    wait_row_state(&a, Some(b.id), None, id, "sent").await;
    assert!(incoming_rows(&b).await.is_empty(), "the photo came back");
    assert_eq!(b.events_named("item_received").len(), 1);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_photo_is_not_fetched_again_when_done_was_lost() {
    a_deleted_photo_stays_deleted(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_chat_does_not_get_its_photo_back_when_done_was_lost() {
    a_deleted_photo_stays_deleted(true).await;
}

// ----- the transfer tick sleeps -----

/// Ticks over `window`, and the sleep the last tick asked for.
async fn ticks_over(peer: &Peer, window: Duration) -> (u32, Option<Duration>) {
    let ticks = || peer.node().state.items_rt.lock().unwrap().ticks;
    let before = ticks();
    sleep(window).await;
    let asked = peer.node().state.items_rt.lock().unwrap().asked_wait;
    (ticks() - before, asked)
}

#[tokio::test(flavor = "multi_thread")]
async fn without_photos_the_tick_only_waits_to_be_woken() {
    let (mut a, mut b) = (Peer::new("TA"), Peer::new("TB"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    text_ok(&a, b.id, "a text is no reason to tick").await;
    sleep(Duration::from_secs(1)).await;
    let (ticks, asked) = ticks_over(&a, Duration::from_secs(5)).await;
    assert_eq!((ticks, asked), (0, None));
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_photo_waiting_for_a_phone_that_is_away_ticks_once_a_minute_at_most() {
    let (mut a, b) = (Peer::new("IA"), Peer::new("IB"));
    // B has a route set but is not running.
    a.start_direct(&[&b], true).await;
    ok_send(&a, Some(b.id), None, 9_000).await;
    // The two quick looks after a link is lost are over after 16 s.
    sleep(Duration::from_secs(19)).await;
    let (ticks, asked) = ticks_over(&a, Duration::from_secs(10)).await;
    assert_eq!(ticks, 0, "ticks in ten seconds");
    assert!(
        asked.is_none_or(|wait| wait >= Duration::from_secs(60)),
        "{asked:?}"
    );
    a.stop().await;
}

/// Two phones that have never exchanged anything: a photo sent at once waits
/// only for a link, a matter of seconds. `late`: the other person adds this
/// one a little afterwards, as two people do by hand (nearby only: a contact
/// added by hand has no address for a direct link).
async fn brand_new_contact(nearby: bool, late: bool) {
    let (mut a, mut b) = (Peer::new("BN"), Peer::new("BO"));
    let mut link = None;
    let known: &[&Peer] = if late { &[] } else { &[&a] };
    if nearby {
        start_adapter(&mut b, known).await;
        start_adapter(&mut a, &[&b]).await;
        link = Some(radio(&a, &b, Arc::new(AtomicU64::new(0))).await);
    } else {
        b.start_direct(known, true).await;
        a.start_direct(&[&b], true).await;
    }
    let mut began = tokio::time::Instant::now();
    let id = ok_send(&a, Some(b.id), None, 20_000).await;
    if late {
        sleep(Duration::from_secs(30)).await;
        req_ok(&b, Request::AddContact { public_key: a.key }).await;
        began = tokio::time::Instant::now();
    }
    wait_row_state(&a, Some(b.id), None, id, "sent").await;
    let took = began.elapsed();
    println!("MEASURED new contact, nearby {nearby}, late {late}: {took:?}");
    assert!(
        took < Duration::from_secs(20),
        "nearby {nearby} took {took:?}"
    );
    if let Some(link) = link {
        link.abort();
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_photo_to_a_brand_new_contact_goes_within_seconds() {
    brand_new_contact(false, false).await;
    brand_new_contact(true, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_photo_over_nearby_goes_soon_after_the_other_person_adds_this_one() {
    brand_new_contact(true, true).await;
}
