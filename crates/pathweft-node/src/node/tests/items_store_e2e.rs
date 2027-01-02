//! End-to-end photos over the internet (E-134): two real nodes in the test and
//! the loopback lab store (never a real server, never a real relay).
//! Covers one-to-one and group delivery, offline/restart/retry cases, removal
//! gates and what the store operator can see.
#![allow(dead_code)]
use super::items_store_common::*;
use super::*;
use crate::internet::service::chat_relay::{Mock, settings};
use crate::items::{IncomingState, OutgoingFailReason, OutgoingRow, OutgoingState, Row, StoreRef};
use crate::node::items::item_now_ms;
use crate::node::tests::internet_chat::{now, services_at};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use std::time::Duration;

async fn fresh_lab(names: (&str, &str)) -> Lab {
    super::items_store_common::lab(names).await
}

fn photo_jpeg(total: usize) -> Vec<u8> {
    jpeg(total)
}

fn photo_jpeg_with_marker(total: usize, marker: &[u8]) -> Vec<u8> {
    let mut bytes = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x02,
    ];
    assert!(total >= bytes.len() + marker.len() + 2);
    bytes.extend_from_slice(marker);
    bytes.resize(total - 2, 0x40);
    bytes.extend_from_slice(&[0xFF, 0xD9]);
    bytes
}

async fn send_photo_bytes(peer: &Peer, contact: NodeId, thumbnail: &[u8], data: &[u8]) -> Uuid {
    let response = peer
        .node()
        .item_send(
            Some(contact),
            None,
            "photo",
            &B64.encode(thumbnail),
            &B64.encode(data),
            Some(2),
            Some(2),
            None,
            None,
        )
        .await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn send_photo(peer: &Peer, contact: NodeId, data_len: usize) -> Uuid {
    send_photo_bytes(peer, contact, &jpeg(512), &photo_jpeg(data_len)).await
}

async fn outgoing_rows(peer: &Peer) -> Vec<OutgoingRow> {
    peer.node()
        .state
        .items_snapshot()
        .await
        .unwrap()
        .rows
        .into_iter()
        .filter_map(|row| match row {
            Row::Outgoing(row) => Some(row),
            _ => None,
        })
        .collect()
}

async fn outgoing_row(peer: &Peer, logical: Uuid) -> Option<OutgoingRow> {
    outgoing_rows(peer)
        .await
        .into_iter()
        .find(|row| row.logical_id == logical)
}

async fn outgoing_row_for(peer: &Peer, logical: Uuid, recipient: NodeId) -> Option<OutgoingRow> {
    outgoing_rows(peer)
        .await
        .into_iter()
        .find(|row| row.logical_id == logical && row.recipient == recipient)
}

async fn wait_outgoing<F: Fn(&OutgoingRow) -> bool>(
    peer: &Peer,
    logical: Uuid,
    check: F,
    what: &str,
) -> OutgoingRow {
    timeout(Duration::from_secs(20), async {
        loop {
            if let Some(row) = outgoing_row(peer, logical).await
                && check(&row)
            {
                return row;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn wait_outgoing_recipient<F: Fn(&OutgoingRow) -> bool>(
    peer: &Peer,
    logical: Uuid,
    recipient: NodeId,
    check: F,
    what: &str,
) -> OutgoingRow {
    timeout(Duration::from_secs(20), async {
        loop {
            if let Some(row) = outgoing_row_for(peer, logical, recipient).await
                && check(&row)
            {
                return row;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn wait_uploaded(peer: &Peer, logical: Uuid) -> (OutgoingRow, StoreRef) {
    let row = wait_outgoing(
        peer,
        logical,
        |row| row.store.is_some_and(|store| store.uploaded),
        "stored copy uploaded",
    )
    .await;
    let store_ref = row.store.unwrap();
    (row, store_ref)
}

async fn wait_store_deletes_empty(peer: &Peer) {
    wait_async(
        || async {
            peer.node()
                .state
                .items
                .snapshot_async()
                .await
                .unwrap()
                .store_deletes
                .is_empty()
        },
        "pending store deletes empty",
    )
    .await;
}

async fn wait_object_gone(store: &FakeStore, object_id: [u8; 16], what: &str) {
    let store = store.clone();
    wait_until(move || store.object_body(object_id).is_none(), what).await;
}

async fn wait_offer(peer: &Peer, count: usize, what: &str) {
    timeout(Duration::from_secs(20), async {
        loop {
            if peer
                .node()
                .state
                .store_out
                .lock()
                .unwrap()
                .sent_offers
                .len()
                >= count
            {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {count} internet offers ({what})"));
}

async fn restart_both_quiet(lab: &mut Lab, generation: u64) {
    lab.sa.stop().await;
    lab.sb.stop().await;
    let (sa, sb) = start_internet_quiet(&lab.a, &lab.b, &lab.relays, generation).await;
    lab.sa = sa;
    lab.sb = sb;
}

async fn resume_sender_quiet(lab: &mut Lab, generation: u64) {
    lab.a.start_custom(vec![lab.b.key], vec![], true).await;
    lab.a.node().state.item_store_use_lab(lab.store.port);
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let (sa, sb) = start_internet_quiet(&lab.a, &lab.b, &lab.relays, generation).await;
    lab.sa = sa;
    lab.sb = sb;
}

async fn stop_sender_lab(lab: &mut Lab) {
    lab.sa.stop().await;
    lab.sb.stop().await;
    lab.a.stop().await;
}

async fn wait_both_sent(peer: &Peer, logical: Uuid, recipients: &[NodeId]) {
    timeout(Duration::from_secs(20), async {
        loop {
            let rows = outgoing_rows(peer).await;
            let all_sent = recipients.iter().all(|recipient| {
                rows.iter().any(|row| {
                    row.logical_id == logical
                        && row.recipient == *recipient
                        && row.state == OutgoingState::Sent
                })
            });
            if all_sent {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("group rows did not become sent"));
}

fn advance_store_clock(peer: &Peer, ms: u64) {
    peer.node().state.item_store_in_advance_test_clock(ms);
}

async fn wait_hold(peer: &Peer) -> u64 {
    let mut hold = None;
    wait_until(
        || {
            hold = peer.node().state.item_store_test_hold_until();
            hold.is_some()
        },
        "local save-failure hold",
    )
    .await;
    hold.unwrap()
}

async fn wait_next_hold(peer: &Peer, old: u64, what: &str) -> u64 {
    let mut hold = None;
    wait_until(
        || {
            hold = peer
                .node()
                .state
                .item_store_test_hold_until()
                .filter(|new| *new > old);
            hold.is_some()
        },
        what,
    )
    .await;
    hold.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn one_to_one_photo_arrives_over_store_with_same_bytes_and_clean_up() {
    let lab = fresh_lab(("E1A", "E1B")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let thumbnail = jpeg(512);
    let data = photo_jpeg(6_000);
    let logical = send_photo_bytes(&lab.a, lab.b.id, &thumbnail, &data).await;
    let row = wait_outgoing(
        &lab.a,
        logical,
        |row| row.store.is_some_and(|store| store.uploaded),
        "uploaded",
    )
    .await;
    let wire = row.wire_item_id;
    let copy = row.store.unwrap();
    wait_offer(&lab.a, 1, "first offer").await;
    let received = wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "photo received over the store",
    )
    .await;
    assert!(received.store_received, "row did not record the store path");
    assert_eq!(read_all(&lab.b, wire, "data").await, data);
    wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Sent,
        "sender row delivered",
    )
    .await;
    let sent_json = list_row(&lab.a, lab.b.id, logical)
        .await
        .expect("sent row in A list");
    assert_eq!(sent_json["state"], "sent");
    assert!(sent_json.get("store").is_none());
    let got_json = list_row(&lab.b, lab.a.id, wire)
        .await
        .expect("received row in B list");
    assert_eq!(got_json["state"], "received");
    assert_eq!(got_json["over"], "internet");
    assert!(got_json.get("store").is_none());
    wait_object_gone(&lab.store, copy.object_id, "stored copy deleted").await;
    wait_store_deletes_empty(&lab.a).await;
    wait_store_deletes_empty(&lab.b).await;
    assert_eq!(
        incoming_rows(&lab.b)
            .await
            .iter()
            .filter(|row| row.item_id == wire)
            .count(),
        1,
        "photo arrived twice"
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn photo_caption_travels_over_the_store_and_is_cleaned() {
    let lab = fresh_lab(("QCA", "QCB")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let thumbnail = jpeg(512);
    let data = photo_jpeg(6_000);
    let raw = "Over the store\n\u{1F600}\u{202E}\u{0007}";
    let cleaned = "Over the store\n\u{1F600}";
    let response = lab
        .a
        .node()
        .item_send(
            Some(lab.b.id),
            None,
            "photo",
            &B64.encode(&thumbnail),
            &B64.encode(&data),
            Some(2),
            Some(2),
            None,
            Some(raw.into()),
        )
        .await;
    assert!(response.ok, "{:?}", response.error);
    let logical: Uuid = response.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row = wait_outgoing(
        &lab.a,
        logical,
        |row| row.store.is_some_and(|store| store.uploaded),
        "uploaded",
    )
    .await;
    let wire = row.wire_item_id;
    wait_offer(&lab.a, 1, "first offer").await;
    let received = wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "captioned photo received over the store",
    )
    .await;
    assert_eq!(
        received.meta.caption(),
        Some(cleaned),
        "stored copy lost its caption"
    );
    assert_eq!(read_all(&lab.b, wire, "data").await, data);
    let got_json = list_row(&lab.b, lab.a.id, wire)
        .await
        .expect("received row in B list");
    assert_eq!(got_json["caption"], serde_json::json!(cleaned));
    assert_eq!(got_json["over"], "internet");
    wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Sent,
        "sender row delivered",
    )
    .await;
    let sent_json = list_row(&lab.a, lab.b.id, logical)
        .await
        .expect("sent row in A list");
    assert_eq!(sent_json["caption"], serde_json::json!(cleaned));
    assert!(
        lab.b
            .events_named("item_received")
            .iter()
            .any(|event| event["details"]["caption"] == serde_json::json!(cleaned)),
        "store delivery event lacks the caption"
    );
    wait_object_gone(
        &lab.store,
        row.store.unwrap().object_id,
        "stored copy deleted",
    )
    .await;
    wait_store_deletes_empty(&lab.a).await;
    wait_store_deletes_empty(&lab.b).await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn receiver_offline_during_upload_gets_the_photo_later() {
    let mut lab = fresh_lab(("E2BA", "E2BB")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    lab.sb.stop().await; // B is offline (no internet worker).
    let data = photo_jpeg(5_500);
    let logical = send_photo_bytes(&lab.a, lab.b.id, &jpeg(512), &data).await;
    let (row, copy) = wait_uploaded(&lab.a, logical).await;
    let wire = row.wire_item_id;
    wait_offer(&lab.a, 1, "offer stored while B is offline").await;
    assert_eq!(lab.store.puts(), 1);
    assert!(
        incoming_rows(&lab.b).await.is_empty(),
        "offline receiver made a row"
    );
    assert!(!lab.store.deletes().contains(&copy.object_id));
    // B comes later: both internet workers come back with the same pinned contacts.
    lab.sa.stop().await;
    let (sa, sb) = start_internet_quiet(&lab.a, &lab.b, &lab.relays, 2).await;
    lab.sa = sa;
    lab.sb = sb;
    wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "photo received once B is online",
    )
    .await;
    assert_eq!(read_all(&lab.b, wire, "data").await, data);
    wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Sent,
        "sender row delivered later",
    )
    .await;
    wait_object_gone(&lab.store, copy.object_id, "stored copy deleted").await;
    assert_eq!(lab.store.puts(), 1, "photo was uploaded again");
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nearby_mid_upload_delivers_once_and_deletes_the_stale_copy() {
    let lab = fresh_lab(("E3A", "E3B")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let hold = lab.store.hold_next_put();
    let data = photo_jpeg(4_500);
    let logical = send_photo_bytes(&lab.a, lab.b.id, &jpeg(512), &data).await;
    wait_until(|| lab.store.puts() >= 1, "PUT started").await;
    let row = wait_outgoing(
        &lab.a,
        logical,
        |row| row.store.is_some(),
        "saved store ref",
    )
    .await;
    let wire = row.wire_item_id;
    let object_id = row.store.unwrap().object_id;
    // Both phones meet in the middle of the upload.
    set_nearby(&lab.a, &lab.b, true).await;
    set_nearby(&lab.b, &lab.a, true).await;
    wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Sent,
        "nearby delivery finished",
    )
    .await;
    wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "nearby photo received",
    )
    .await;
    assert_eq!(read_all(&lab.b, wire, "data").await, data);
    hold.add_permits(1);
    wait_object_gone(&lab.store, object_id, "stale uploaded copy deleted").await;
    wait_store_deletes_empty(&lab.a).await;
    wait_store_deletes_empty(&lab.b).await;
    assert_eq!(lab.store.gets(), 0, "B fetched the store copy after nearby");
    let b_rows = incoming_rows(&lab.b).await;
    assert_eq!(b_rows.len(), 1, "double row on B: {b_rows:?}");
    assert!(b_rows[0].store.is_none());
    assert_eq!(
        outgoing_rows(&lab.a)
            .await
            .iter()
            .filter(|row| row.logical_id == logical)
            .count(),
        1,
        "double row on A"
    );
    let b_json = list_row(&lab.b, lab.a.id, wire).await.expect("B row");
    assert!(b_json.get("store").is_none());
    assert!(b_json.get("over").is_none());
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn store_down_then_back_retries_once_without_a_hot_loop() {
    let lab = fresh_lab(("E4A", "E4B")).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = listener.local_addr().unwrap().port();
    drop(listener);
    lab.a.node().state.item_store_use_lab(closed);
    lab.b.node().state.item_store_use_lab(closed);
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let data = photo_jpeg(3_500);
    let logical = send_photo_bytes(&lab.a, lab.b.id, &jpeg(512), &data).await;
    let row = wait_outgoing(
        &lab.a,
        logical,
        |row| {
            row.store
                .is_some_and(|store| store.attempts == 1 && store.next_ms > 0)
        },
        "first failed PUT scheduled",
    )
    .await;
    let wire = row.wire_item_id;
    let first_next = row.store.unwrap().next_ms;
    assert!(
        first_next.saturating_sub(item_now_ms()) >= 25_000,
        "first retry is not the 30 s step"
    );
    sleep(Duration::from_millis(350)).await;
    assert_eq!(lab.store.requests().len(), 0, "store contacted while down");
    let again = outgoing_row(&lab.a, logical).await.unwrap();
    assert_eq!(again.store.unwrap().attempts, 1, "hot retry loop");
    assert_eq!(again.store.unwrap().next_ms, first_next);
    // Store is back; the scheduled retry is the only new transfer.
    lab.a.node().state.item_store_use_lab(lab.store.port);
    lab.b.node().state.item_store_use_lab(lab.store.port);
    lab.a.node().state.item_store_in_advance_test_clock(30_000);
    lab.a.node().state.item_wake();
    wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "photo received after store returned",
    )
    .await;
    assert_eq!(read_all(&lab.b, wire, "data").await, data);
    wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Sent,
        "delivered after retry",
    )
    .await;
    let requests = lab.store.requests();
    let puts = requests.iter().filter(|r| r.method == "PUT").count();
    let gets = requests.iter().filter(|r| r.method == "GET").count();
    assert_eq!(puts, 1, "PUT count: {puts}");
    assert_eq!(gets, 1, "GET count: {gets}");
    assert!(
        requests.len() <= 4,
        "more requests than expected: {}",
        requests.len()
    );
    wait_store_deletes_empty(&lab.a).await;
    wait_store_deletes_empty(&lab.b).await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sender_restart_after_put_committed_still_delivers() {
    let mut lab = fresh_lab(("E5AA", "E5AB")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let hold = lab.store.hold_next_put_after_store();
    let data = photo_jpeg(4_000);
    let logical = send_photo_bytes(&lab.a, lab.b.id, &jpeg(512), &data).await;
    wait_until(|| lab.store.puts() >= 1, "PUT request").await;
    let row = wait_outgoing(
        &lab.a,
        logical,
        |row| row.store.is_some_and(|store| !store.uploaded),
        "saved store ref before PUT answer",
    )
    .await;
    let wire = row.wire_item_id;
    let saved = row.store.unwrap();
    wait_until(
        || lab.store.object_body(saved.object_id).is_some(),
        "object committed on the store",
    )
    .await;
    // A restarts after the upload reached the store but before `done` (the notice).
    stop_sender_lab(&mut lab).await;
    hold.add_permits(1);
    sleep(Duration::from_millis(100)).await;
    resume_sender_quiet(&mut lab, 3).await;
    let row = wait_outgoing(
        &lab.a,
        logical,
        |row| row.store.is_some_and(|store| store.uploaded),
        "uploaded after restart (Exists)",
    )
    .await;
    assert_eq!(row.store.unwrap().object_id, saved.object_id);
    wait_offer(&lab.a, 1, "offer after restart").await;
    wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "photo received after A restart",
    )
    .await;
    assert_eq!(read_all(&lab.b, wire, "data").await, data);
    wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Sent,
        "done after A restart",
    )
    .await;
    wait_object_gone(&lab.store, saved.object_id, "stored copy deleted").await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn receiver_restart_mid_download_still_delivers() {
    let mut lab = fresh_lab(("E5BA", "E5BB")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let hold = lab.store.hold_next_get();
    let data = photo_jpeg(5_000);
    let logical = send_photo_bytes(&lab.a, lab.b.id, &jpeg(512), &data).await;
    let row = wait_outgoing(
        &lab.a,
        logical,
        |row| row.store.is_some(),
        "saved store ref",
    )
    .await;
    let wire = row.wire_item_id;
    let object_id = row.store.unwrap().object_id;
    wait_until(|| lab.store.gets() >= 1, "GET in flight").await;
    let hold_new = lab.store.hold_next_get();
    // Restart B while the download is in flight.
    restart_receiver(&mut lab).await;
    // Make sure both internet workers are live before B can finish and answer.
    let mid = queue_text(lab.b.node(), lab.a.id).await;
    wait_until(
        || owner_state(lab.b.node(), mid) == "delivered",
        "text over the internet after B restart",
    )
    .await;
    hold.add_permits(1);
    hold_new.add_permits(1);
    lab.b.node().state.item_store_in_advance_test_clock(60_000);
    lab.b.node().state.item_wake();
    wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "received after B restart",
    )
    .await;
    assert_eq!(read_all(&lab.b, wire, "data").await, data);
    wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Sent,
        "sent after B restart",
    )
    .await;
    wait_object_gone(&lab.store, object_id, "stored copy deleted").await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn group_photo_three_members_one_near_one_far() {
    let store = FakeStore::start().await;
    let (mut a, mut b, mut c) = (Peer::new("E6A"), Peer::new("E6B"), Peer::new("E6C"));
    a.start_direct(&[&b, &c], true).await;
    b.start_direct(&[&a], true).await;
    c.start_direct(&[&a], true).await;
    let group = super::group_messages::group_of(&a, &[&b, &c]).await;
    a.stop().await;
    b.stop().await;
    c.stop().await;
    a.start_custom(vec![b.key, c.key], vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    c.start_custom(vec![a.key], vec![], true).await;
    a.node().state.item_store_use_lab(store.port);
    b.node().state.item_store_use_lab(store.port);
    c.node().state.item_store_use_lab(store.port);
    a.node().state.item_store_set_no_nearby_ms(0);
    let relays = vec![Mock::new().await];
    // Internet between A and C only (group-capable static lab routes).
    let (mut sa, mut sc) = services_at(&a, &c, &relays, now, 1);
    let s = settings(&relays, Default::default());
    sa.enable(s.clone()).await.unwrap();
    sc.enable(s).await.unwrap();
    wait_until(
        || a.node().state.internet_group(group, c.id),
        "A group internet way to C",
    )
    .await;
    wait_until(
        || c.node().state.internet_group(group, a.id),
        "C group internet way to A",
    )
    .await;
    // B receives nearby; C is far and needs the store.
    set_nearby(&a, &b, true).await;
    set_nearby(&b, &a, true).await;
    let thumbnail = jpeg(512);
    let data = photo_jpeg(4_500);
    let response = a
        .node()
        .item_send(
            None,
            Some(group),
            "photo",
            &B64.encode(&thumbnail),
            &B64.encode(&data),
            Some(2),
            Some(2),
            None,
            Some("Group store \u{1F600}\u{202E}\u{0007}caption".into()),
        )
        .await;
    assert!(response.ok, "{:?}", response.error);
    let logical: Uuid = response.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row_b = wait_outgoing_recipient(
        &a,
        logical,
        b.id,
        |row| row.store.is_none(),
        "near member has no stored copy",
    )
    .await;
    let row_c = wait_outgoing_recipient(
        &a,
        logical,
        c.id,
        |row| row.store.is_some_and(|store| store.uploaded),
        "far member uploaded",
    )
    .await;
    assert_eq!(store.puts(), 1, "only the far member uploads");
    wait_incoming(
        &b,
        row_b.wire_item_id,
        |row| row.state == IncomingState::Received,
        "near member received nearby",
    )
    .await;
    wait_incoming(
        &c,
        row_c.wire_item_id,
        |row| row.state == IncomingState::Received,
        "far member received over store",
    )
    .await;
    assert_eq!(read_all(&b, row_b.wire_item_id, "data").await, data);
    assert_eq!(read_all(&c, row_c.wire_item_id, "data").await, data);
    wait_both_sent(&a, logical, &[b.id, c.id]).await;
    wait_store_empty(&store, "group stored copy deleted").await;
    wait_store_deletes_empty(&a).await;
    wait_store_deletes_empty(&c).await;
    let c_row = c
        .node()
        .state
        .items_snapshot()
        .await
        .unwrap()
        .rows
        .into_iter()
        .find_map(|row| match row {
            Row::Incoming(row) if row.item_id == row_c.wire_item_id => Some(row),
            _ => None,
        })
        .unwrap();
    assert!(c_row.store_received);
    assert_eq!(c_row.meta.caption(), Some("Group store \u{1F600}caption"));
    let b_row = b
        .node()
        .state
        .items_snapshot()
        .await
        .unwrap()
        .rows
        .into_iter()
        .find_map(|row| match row {
            Row::Incoming(row) if row.item_id == row_b.wire_item_id => Some(row),
            _ => None,
        })
        .unwrap();
    assert!(!b_row.store_received);
    assert_eq!(b_row.meta.caption(), Some("Group store \u{1F600}caption"));
    assert_eq!(
        b.events_named("item_received")
            .iter()
            .filter(|event| event["details"]["caption"]
                == serde_json::json!("Group store \u{1F600}caption"))
            .count(),
        1
    );
    sa.stop().await;
    sc.stop().await;
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn blocked_or_deleted_contact_uploads_nothing_and_fetches_nothing() {
    // Sender's view: a blocked or deleted contact is never uploaded for.
    let mut lab = fresh_lab(("E7SA", "E7SB")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let blocked = lab
        .a
        .node()
        .request(Request::ContactBlock { contact: lab.b.id })
        .await;
    assert!(blocked.ok, "{:?}", blocked.error);
    let response = lab
        .a
        .node()
        .item_send(
            Some(lab.b.id),
            None,
            "photo",
            &B64.encode(jpeg(512)),
            &B64.encode(photo_jpeg(2_000)),
            Some(2),
            Some(2),
            None,
            None,
        )
        .await;
    assert!(!response.ok, "blocked contact accepted a photo");
    let unblocked = lab
        .a
        .node()
        .request(Request::ContactUnblock { contact: lab.b.id })
        .await;
    assert!(unblocked.ok, "{:?}", unblocked.error);
    let forgotten = lab
        .a
        .node()
        .request(Request::ContactForget { contact: lab.b.id })
        .await;
    assert!(forgotten.ok, "{:?}", forgotten.error);
    // A deleted contact is one the phone no longer pins (the app starts without it).
    stop_sender_lab(&mut lab).await;
    lab.a.start_custom(vec![], vec![], true).await;
    lab.a.node().state.item_store_use_lab(lab.store.port);
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let response = lab
        .a
        .node()
        .item_send(
            Some(lab.b.id),
            None,
            "photo",
            &B64.encode(jpeg(512)),
            &B64.encode(photo_jpeg(2_000)),
            Some(2),
            Some(2),
            None,
            None,
        )
        .await;
    assert!(!response.ok, "deleted contact accepted a photo");
    sleep(Duration::from_millis(300)).await;
    assert!(outgoing_rows(&lab.a).await.is_empty());
    assert!(incoming_rows(&lab.b).await.is_empty());
    assert!(
        lab.store.requests().is_empty(),
        "store contacted for a blocked/deleted contact"
    );
    lab.stop().await;

    // Receiver's view: an offer from a blocked contact is never fetched.
    for forget in [false, true] {
        let mut lab = fresh_lab(("E7RA", "E7RB")).await;
        lab.a.node().state.item_store_set_no_nearby_ms(0);
        lab.sb.stop().await;
        let logical = send_photo(&lab.a, lab.b.id, 2_500).await;
        let (row, copy) = wait_uploaded(&lab.a, logical).await;
        let wire = row.wire_item_id;
        wait_offer(&lab.a, 1, "offer to offline blocked receiver").await;
        if forget {
            let gone = lab
                .b
                .node()
                .request(Request::ContactForget { contact: lab.a.id })
                .await;
            assert!(gone.ok, "{:?}", gone.error);
            // The deleted contact is no longer pinned after the phone restarts.
            lab.sb.stop().await;
            lab.b.stop().await;
            lab.b.start_custom(vec![], vec![], true).await;
            lab.b.node().state.item_store_use_lab(lab.store.port);
            lab.sa.stop().await;
            let (sa, sb) = start_internet_quiet(&lab.a, &lab.b, &lab.relays, 3).await;
            lab.sa = sa;
            lab.sb = sb;
        } else {
            let blocked = lab
                .b
                .node()
                .request(Request::ContactBlock { contact: lab.a.id })
                .await;
            assert!(blocked.ok, "{:?}", blocked.error);
            lab.sa.stop().await;
            let (sa, sb) = start_internet_quiet(&lab.a, &lab.b, &lab.relays, 2).await;
            lab.sa = sa;
            lab.sb = sb;
        }
        sleep(Duration::from_millis(1_000)).await;
        assert!(
            incoming_rows(&lab.b).await.is_empty(),
            "blocked/deleted sender created a row"
        );
        assert_eq!(lab.store.gets(), 0, "blocked/deleted sender was fetched");
        assert!(
            lab.store.object_body(copy.object_id).is_some(),
            "copy was deleted by a refused receiver"
        );
        let _ = wire;
        lab.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn internet_off_or_roaming_makes_no_store_request_and_row_waits() {
    // Internet switch off.
    let mut lab = fresh_lab(("E8OA", "E8OB")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    lab.sa.stop().await;
    let logical = send_photo(&lab.a, lab.b.id, 2_000).await;
    let row = wait_outgoing(&lab.a, logical, |_| true, "waiting row").await;
    assert!(row.state.is_waiting());
    assert!(row.store.is_none());
    sleep(Duration::from_millis(400)).await;
    let row = outgoing_row(&lab.a, logical).await.unwrap();
    assert!(row.state.is_waiting());
    assert!(row.store.is_none());
    assert!(
        lab.store.requests().is_empty(),
        "store request with internet off"
    );
    assert!(incoming_rows(&lab.b).await.is_empty());
    lab.stop().await;

    // Roaming: the phone's internet worker stops, exactly like the switch;
    // no store request is made while it is stopped.
    let mut lab = fresh_lab(("E8RA", "E8RB")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    lab.sa.stop().await;
    let logical = send_photo(&lab.a, lab.b.id, 2_000).await;
    let row = wait_outgoing(&lab.a, logical, |_| true, "waiting row in roaming").await;
    assert!(row.state.is_waiting());
    assert!(row.store.is_none());
    sleep(Duration::from_millis(400)).await;
    let row = outgoing_row(&lab.a, logical).await.unwrap();
    assert!(row.state.is_waiting());
    assert!(row.store.is_none());
    assert!(
        lab.store.requests().is_empty(),
        "store request while roaming"
    );
    assert!(incoming_rows(&lab.b).await.is_empty());
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn store_operator_sees_no_people_keys_or_image_bytes() {
    let name_a = "OpViewAlice";
    let name_b = "OpViewBob";
    let lab = lab((name_a, name_b)).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let (arrived, release) = lab.a.node().state.item_store_pause_before_put();
    let thumb_marker = b"THUMB-OPVIEW-MARKER-7d19";
    let photo_marker = b"PHOTO-OPVIEW-MARKER-c4e2";
    let thumbnail = photo_jpeg_with_marker(512, thumb_marker);
    let data = photo_jpeg_with_marker(2_800, photo_marker);
    let response = lab
        .a
        .node()
        .item_send(
            Some(lab.b.id),
            None,
            "photo",
            &B64.encode(&thumbnail),
            &B64.encode(&data),
            Some(2),
            Some(2),
            None,
            None,
        )
        .await;
    assert!(response.ok, "{:?}", response.error);
    let logical: Uuid = response.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    timeout(Duration::from_secs(10), arrived.notified())
        .await
        .expect("upload paused before PUT");
    let row = wait_outgoing(
        &lab.a,
        logical,
        |row| row.store.is_some(),
        "saved store ref",
    )
    .await;
    let wire = row.wire_item_id;
    let saved = row.store.unwrap();
    let key = lab.a.node().state.item_keys.get(&wire).expect("item key");
    release.notify_one();
    wait_offer(&lab.a, 1, "offer").await;
    wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "photo received",
    )
    .await;
    assert_eq!(read_all(&lab.b, wire, "data").await, data);
    wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Sent,
        "delivered",
    )
    .await;
    wait_object_gone(&lab.store, saved.object_id, "copy deleted").await;
    wait_store_deletes_empty(&lab.a).await;
    wait_store_deletes_empty(&lab.b).await;

    let requests = lab.store.requests();
    let bodies = lab.store.put_bodies();
    assert!(!requests.is_empty(), "no store requests recorded");
    assert_eq!(bodies.len(), 1, "expected one stored object");
    let stored = &bodies[0].1;
    let object_hex = hex::encode(saved.object_id);
    let token_hex = hex::encode(saved.delete_token);
    let key_hex = hex::encode(key);
    let forbidden_text = [
        name_a.to_string(),
        name_b.to_string(),
        lab.a.id.to_string(),
        lab.b.id.to_string(),
        logical.to_string(),
        logical.simple().to_string(),
        wire.to_string(),
        wire.simple().to_string(),
        key_hex.clone(),
        key_hex.to_uppercase(),
        token_hex.clone(),
        "http://".to_string(),
        "https://".to_string(),
    ];
    let mut forbidden_bytes: Vec<Vec<u8>> = vec![
        name_a.as_bytes().to_vec(),
        name_b.as_bytes().to_vec(),
        lab.a.id.to_string().into_bytes(),
        lab.b.id.to_string().into_bytes(),
        logical.to_string().into_bytes(),
        logical.simple().to_string().into_bytes(),
        wire.to_string().into_bytes(),
        wire.simple().to_string().into_bytes(),
        key.to_vec(),
        key_hex.into_bytes(),
        token_hex.clone().into_bytes(),
        thumb_marker.to_vec(),
        photo_marker.to_vec(),
        thumbnail[..12].to_vec(),
        data[..12].to_vec(),
    ];
    forbidden_bytes.push(saved.object_id.to_vec());
    let allowed_headers = [
        "host",
        "user-agent",
        "connection",
        "content-length",
        "x-delete-hash",
        "x-delete-token",
        "range",
    ];
    let mut saw_put = false;
    let mut saw_get = false;
    let mut saw_delete = false;
    for req in &requests {
        assert!(
            matches!(req.method.as_str(), "PUT" | "GET" | "DELETE"),
            "unexpected method {}",
            req.method
        );
        saw_put |= req.method == "PUT";
        saw_get |= req.method == "GET";
        saw_delete |= req.method == "DELETE";
        let rest = req
            .path
            .strip_prefix("/v1/o/")
            .unwrap_or_else(|| panic!("unexpected path {}", req.path));
        assert_eq!(rest.len(), 32, "path is not a bare object id: {}", req.path);
        assert!(
            rest.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "path is not lower hex: {}",
            req.path
        );
        assert!(!req.path.contains('?'), "query in store path {}", req.path);
        for text in &forbidden_text {
            assert!(
                !req.path.contains(text),
                "store path leaked {text:?}: {}",
                req.path
            );
        }
        let mut token_headers = 0;
        for (name, value) in &req.headers {
            let lower = name.to_ascii_lowercase();
            assert!(
                allowed_headers.contains(&lower.as_str()),
                "unexpected store header {name}: {value}"
            );
            if lower == "x-delete-token" {
                token_headers += 1;
                assert_eq!(req.method, "DELETE", "delete token sent on {}", req.method);
                assert_eq!(value, &token_hex, "wrong delete token header");
                assert_eq!(value.len(), 32);
                continue;
            }
            for text in &forbidden_text {
                assert!(
                    !value.contains(text),
                    "store header {name} leaked {text:?}: {value}"
                );
            }
            if lower == "x-delete-hash" {
                assert_eq!(value.len(), 64, "delete hash not 32 bytes hex");
            }
        }
        if req.method == "DELETE" {
            assert_eq!(token_headers, 1, "DELETE without one delete token header");
        } else {
            assert_eq!(token_headers, 0, "delete token header on {}", req.method);
        }
        if req.method == "PUT" {
            assert_eq!(req.body.len(), stored.len());
        } else {
            assert!(req.body.is_empty(), "body on {}", req.method);
        }
        for bytes in &forbidden_bytes {
            assert!(
                !contains_bytes(&req.body, bytes),
                "request body contains forbidden bytes ({})",
                bytes.len()
            );
        }
    }
    assert!(saw_put && saw_get && saw_delete, "missing PUT/GET/DELETE");
    for bytes in &forbidden_bytes {
        assert!(
            !contains_bytes(stored, bytes),
            "stored bytes contain forbidden bytes ({})",
            bytes.len()
        );
    }
    assert!(stored.len() < data.len() + thumbnail.len() + 1024);
    assert!(!contains_bytes(stored, &saved.object_id));
    assert!(!contains_bytes(stored, object_hex.as_bytes()));
    // Not logged or printed anywhere: only lengths are useful in a failure.
    let _ = requests.len();
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_done_is_answered_again_on_the_next_offer_without_another_upload() {
    let lab = fresh_lab(("E5CA", "E5CB")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    lab.b.node().state.items_rt.lock().unwrap().lose_done = true;
    let thumbnail = jpeg(512);
    let data = photo_jpeg(5_000);
    let logical = send_photo_bytes(&lab.a, lab.b.id, &thumbnail, &data).await;
    let (row, copy) = wait_uploaded(&lab.a, logical).await;
    let wire = row.wire_item_id;
    wait_offer(&lab.a, 1, "first offer").await;
    wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "photo received",
    )
    .await;
    assert_eq!(read_all(&lab.b, wire, "data").await, data);
    wait_object_gone(
        &lab.store,
        copy.object_id,
        "stored copy deleted after the done was lost",
    )
    .await;
    wait_store_deletes_empty(&lab.b).await;
    // B's done never reached A.
    sleep(Duration::from_millis(300)).await;
    let waiting = outgoing_row(&lab.a, logical).await.expect("A row");
    assert!(
        waiting.state.is_waiting(),
        "A already thought it was delivered"
    );
    let offer_ref = waiting.store.expect("store ref");
    assert!(offer_ref.uploaded);
    assert_eq!(offer_ref.attempts, 1);
    assert_eq!(
        lab.a
            .node()
            .state
            .store_out
            .lock()
            .unwrap()
            .sent_offers
            .len(),
        1,
        "hot offer loop"
    );
    assert_eq!(lab.store.puts(), 1);
    assert_eq!(lab.store.gets(), 1);
    // A asks again at its normal 10-minute retry time; B answers done again.
    lab.b.node().state.items_rt.lock().unwrap().lose_done = false;
    lab.a.node().state.item_store_in_advance_test_clock(600_001);
    wait_offer(&lab.a, 2, "offer after the retry time").await;
    wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Sent,
        "delivered after the lost done",
    )
    .await;
    let rows = incoming_rows(&lab.b).await;
    assert_eq!(
        rows.iter().filter(|row| row.item_id == wire).count(),
        1,
        "B showed the photo twice"
    );
    assert_eq!(
        rows.iter().find(|row| row.item_id == wire).unwrap().state,
        IncomingState::Received
    );
    assert_eq!(read_all(&lab.b, wire, "data").await, data);
    assert_eq!(lab.store.puts(), 1, "A uploaded again after a lost done");
    assert_eq!(lab.store.gets(), 1, "B fetched again after a lost done");
    wait_store_deletes_empty(&lab.a).await;
    wait_store_deletes_empty(&lab.b).await;
    let requests = lab.store.requests();
    assert_eq!(requests.iter().filter(|r| r.method == "PUT").count(), 1);
    assert_eq!(requests.iter().filter(|r| r.method == "GET").count(), 1);
    assert!(
        requests.iter().filter(|r| r.method == "DELETE").count() <= 2,
        "extra DELETE after the lost done"
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_store_request_goes_out_after_node_stop() {
    // GET: stop the receiver while its download is held.
    {
        let mut lab = fresh_lab(("E5NA", "E5NB")).await;
        lab.a.node().state.item_store_set_no_nearby_ms(0);
        let hold = lab.store.hold_next_get();
        let logical = send_photo(&lab.a, lab.b.id, 3_500).await;
        let _ = wait_uploaded(&lab.a, logical).await;
        wait_until(|| lab.store.gets() >= 1, "GET in flight").await;
        let before = lab.store.requests().len();
        let b_state = Arc::clone(&lab.b.node().state);
        lab.sb.stop().await;
        lab.b.stop().await;
        hold.add_permits(1);
        b_state.item_store_in_advance_test_clock(600_000);
        sleep(Duration::from_millis(400)).await;
        assert_eq!(
            lab.store.requests().len(),
            before,
            "GET went out after Node::stop"
        );
        assert!(lab.store.deletes().is_empty());
        lab.sa.stop().await;
        lab.a.stop().await;
    }
    // PUT: stop the sender while its upload is paused before the request.
    {
        let mut lab = fresh_lab(("E5PA", "E5PB")).await;
        lab.a.node().state.item_store_set_no_nearby_ms(0);
        let (arrived, release) = lab.a.node().state.item_store_pause_before_put();
        let logical = send_photo(&lab.a, lab.b.id, 3_000).await;
        let _ = wait_outgoing(&lab.a, logical, |row| row.store.is_some(), "store ref").await;
        timeout(Duration::from_secs(10), arrived.notified())
            .await
            .expect("upload paused before PUT");
        let before = lab.store.requests().len();
        let a_state = Arc::clone(&lab.a.node().state);
        lab.sa.stop().await;
        lab.a.stop().await;
        release.notify_one();
        a_state.item_store_in_advance_test_clock(600_000);
        sleep(Duration::from_millis(400)).await;
        assert_eq!(
            lab.store.requests().len(),
            before,
            "PUT went out after Node::stop"
        );
        assert_eq!(lab.store.puts(), 0);
        lab.sb.stop().await;
        lab.b.stop().await;
    }
    // DELETE: stop the receiver while its delete is paused before the request.
    {
        let mut lab = fresh_lab(("E5DA", "E5DB")).await;
        lab.a.node().state.item_store_set_no_nearby_ms(0);
        let (arrived, release) = lab.b.node().state.item_store_pause_before_delete();
        let logical = send_photo(&lab.a, lab.b.id, 3_000).await;
        let _ = wait_uploaded(&lab.a, logical).await;
        timeout(Duration::from_secs(10), arrived.notified())
            .await
            .expect("delete paused before DELETE");
        let before = lab.store.requests().len();
        assert!(lab.store.deletes().is_empty());
        let b_state = Arc::clone(&lab.b.node().state);
        lab.sb.stop().await;
        lab.b.stop().await;
        release.notify_one();
        b_state.item_store_in_advance_test_clock(600_000);
        sleep(Duration::from_millis(400)).await;
        assert_eq!(
            lab.store.requests().len(),
            before,
            "DELETE went out after Node::stop"
        );
        assert!(lab.store.deletes().is_empty());
        lab.sa.stop().await;
        lab.a.stop().await;
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

// ----- security review repair: local index-save failure hold (finding 1), group removal (5) -----

#[tokio::test(flavor = "multi_thread")]
async fn index_save_failure_holds_successful_put_requests_thirty_seconds() {
    let lab = fresh_lab(("H1A", "H1B")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let (arrived, release) = lab.a.node().state.item_store_pause_before_put();
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    timeout(Duration::from_secs(10), arrived.notified())
        .await
        .unwrap();
    lab.a
        .node()
        .state
        .item_store_test_arm_index_save_failure(200);
    release.notify_one();
    wait_until(|| lab.store.puts() == 1, "first PUT").await;
    let mut hold = wait_hold(&lab.a).await;
    let mut puts = 1usize;
    for _ in 0..10 {
        advance_store_clock(&lab.a, 30_000);
        puts += 1;
        wait_until(|| lab.store.puts() == puts, "retry after 30 s").await;
        hold = wait_next_hold(&lab.a, hold, "hold set again after save fails").await;
    }
    assert!(puts <= 11, "{puts} PUTs over a simulated 5 minutes");
    lab.a
        .node()
        .state
        .item_store_test_disarm_index_save_failure();
    advance_store_clock(&lab.a, 30_000);
    let row = wait_outgoing(
        &lab.a,
        id,
        |row| row.store.is_some_and(|store| store.uploaded),
        "uploaded once saving works",
    )
    .await;
    assert_eq!(row.recipient, lab.b.id);
    assert_eq!(lab.store.puts(), 12);
    assert_eq!(outgoing_rows(&lab.a).await.len(), 1);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn index_save_failure_holds_failed_put_requests_thirty_seconds() {
    let lab = fresh_lab(("H2A", "H2B")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    for _ in 0..100 {
        lab.store.push_put(PutAction::BadServer);
    }
    let (arrived, release) = lab.a.node().state.item_store_pause_before_put();
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    timeout(Duration::from_secs(10), arrived.notified())
        .await
        .unwrap();
    lab.a
        .node()
        .state
        .item_store_test_arm_index_save_failure(200);
    release.notify_one();
    wait_until(|| lab.store.puts() == 1, "first failing PUT").await;
    let mut hold = wait_hold(&lab.a).await;
    let mut puts = 1usize;
    for _ in 0..10 {
        advance_store_clock(&lab.a, 30_000);
        puts += 1;
        wait_until(|| lab.store.puts() == puts, "failed PUT retry after 30 s").await;
        hold = wait_next_hold(&lab.a, hold, "hold set again after failed PUT save").await;
    }
    assert!(puts <= 11, "{puts} PUTs over a simulated 5 minutes");
    lab.a
        .node()
        .state
        .item_store_test_disarm_index_save_failure();
    lab.store.clear_put_script();
    advance_store_clock(&lab.a, 30_000);
    let row = wait_outgoing(
        &lab.a,
        id,
        |row| row.store.is_some_and(|store| store.uploaded),
        "uploaded once saving works after failed PUTs",
    )
    .await;
    assert_eq!(row.recipient, lab.b.id);
    assert_eq!(lab.store.puts(), 12);
    assert_eq!(outgoing_rows(&lab.a).await.len(), 1);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn index_save_failure_holds_delete_requests_thirty_seconds() {
    let lab = fresh_lab(("H3A", "H3B")).await;
    let item = TestItem::new(4_000);
    item.insert(&lab.store);
    let (arrived, release) = lab.b.node().state.item_store_pause_before_delete();
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_incoming(
        &lab.b,
        item.wire,
        |row| row.state == IncomingState::Received,
        "received",
    )
    .await;
    timeout(Duration::from_secs(10), arrived.notified())
        .await
        .unwrap();
    lab.b
        .node()
        .state
        .item_store_test_arm_index_save_failure(200);
    release.notify_one();
    wait_until(|| lab.store.deletes().len() == 1, "first DELETE").await;
    let mut hold = wait_hold(&lab.b).await;
    let mut deletes = 1usize;
    for _ in 0..10 {
        advance_store_clock(&lab.b, 30_000);
        deletes += 1;
        wait_until(
            || lab.store.deletes().len() == deletes,
            "DELETE retry after 30 s",
        )
        .await;
        hold = wait_next_hold(&lab.b, hold, "hold set again after delete save fails").await;
    }
    assert!(
        deletes <= 11,
        "{deletes} DELETEs over a simulated 5 minutes"
    );
    lab.b
        .node()
        .state
        .item_store_test_disarm_index_save_failure();
    advance_store_clock(&lab.b, 30_000);
    wait_store_deletes_empty(&lab.b).await;
    assert_eq!(lab.store.deletes().len(), 12);
    let rows = incoming_rows(&lab.b).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, IncomingState::Received);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn index_save_failure_holds_new_copy_saves_and_then_uploads_once() {
    let lab = fresh_lab(("H4A", "H4B")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(86_400_000);
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    lab.a
        .node()
        .state
        .item_store_test_arm_index_save_failure(200);
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    lab.a.node().state.item_wake();
    let mut hold = wait_hold(&lab.a).await;
    for _ in 0..10 {
        advance_store_clock(&lab.a, 30_000);
        hold = wait_next_hold(&lab.a, hold, "new-copy save retried after 30 s").await;
        assert_eq!(lab.store.puts(), 0, "PUT while saving fails");
    }
    lab.a
        .node()
        .state
        .item_store_test_disarm_index_save_failure();
    advance_store_clock(&lab.a, 30_000);
    wait_outgoing(
        &lab.a,
        id,
        |row| row.store.is_some_and(|store| store.uploaded),
        "uploaded once the new-copy save works",
    )
    .await;
    assert_eq!(lab.store.puts(), 1);
    assert_eq!(outgoing_rows(&lab.a).await.len(), 1);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn index_save_failure_holds_receiver_get_requests_thirty_seconds() {
    let lab = fresh_lab(("H5A", "H5B")).await;
    let item = TestItem::new(4_000);
    item.insert(&lab.store);
    for _ in 0..100 {
        lab.store.push_get(GetAction::Status(500));
    }
    let hold_get = lab.store.hold_next_get();
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_until(|| lab.store.gets() == 1, "first GET held").await;
    lab.b
        .node()
        .state
        .item_store_test_arm_index_save_failure(200);
    hold_get.add_permits(1);
    let mut hold = wait_hold(&lab.b).await;
    assert_eq!(lab.store.gets(), 1);
    for _ in 0..10 {
        advance_store_clock(&lab.b, 30_000);
        hold = wait_next_hold(&lab.b, hold, "receiver save retried after 30 s").await;
        assert_eq!(
            lab.store.gets(),
            1,
            "GET issued while every index save fails"
        );
    }
    assert!(lab.store.gets() <= 11);
    lab.b
        .node()
        .state
        .item_store_test_disarm_index_save_failure();
    lab.store.clear_get_script();
    advance_store_clock(&lab.b, 30_000);
    wait_incoming(
        &lab.b,
        item.wire,
        |row| row.state == IncomingState::Received,
        "received once saving works",
    )
    .await;
    assert_eq!(lab.store.gets(), 2);
    assert_eq!(incoming_rows(&lab.b).await.len(), 1);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn removed_group_member_row_ends_and_its_stored_copy_is_deleted() {
    let store = FakeStore::start().await;
    let (mut a, mut b, mut c) = (Peer::new("H6A"), Peer::new("H6B"), Peer::new("H6C"));
    a.start_direct(&[&b, &c], true).await;
    b.start_direct(&[&a], true).await;
    c.start_direct(&[&a], true).await;
    let group = super::group_messages::group_of(&a, &[&b, &c]).await;
    a.stop().await;
    b.stop().await;
    c.stop().await;
    a.start_custom(vec![b.key, c.key], vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    c.start_custom(vec![a.key], vec![], true).await;
    a.node().state.item_store_use_lab(store.port);
    b.node().state.item_store_use_lab(store.port);
    c.node().state.item_store_use_lab(store.port);
    a.node().state.item_store_set_no_nearby_ms(0);
    let relays = vec![Mock::new().await];
    let (mut sa, mut sb) = services_at(&a, &b, &relays, now, 1);
    let s = settings(&relays, Default::default());
    sa.enable(s.clone()).await.unwrap();
    sb.enable(s).await.unwrap();
    wait_until(
        || a.node().state.internet_group(group, b.id),
        "A group internet way to B",
    )
    .await;
    wait_until(
        || b.node().state.internet_group(group, a.id),
        "B group internet way to A",
    )
    .await;
    let hold_get = store.hold_next_get();
    let response = a
        .node()
        .item_send(
            None,
            Some(group),
            "photo",
            &B64.encode(jpeg(512)),
            &B64.encode(photo_jpeg(3_000)),
            Some(2),
            Some(2),
            None,
            None,
        )
        .await;
    assert!(response.ok, "{:?}", response.error);
    let logical: Uuid = response.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row_b = wait_outgoing_recipient(
        &a,
        logical,
        b.id,
        |row| row.store.is_some_and(|store| store.uploaded),
        "member B uploaded",
    )
    .await;
    let copy = row_b.store.unwrap();
    wait_until(|| store.gets() >= 1, "B GET in flight").await;
    let removed = a
        .node()
        .request(Request::GroupRemove {
            group,
            member: b.id,
        })
        .await;
    assert!(removed.ok, "{:?}", removed.error);
    a.node().state.item_wake();
    let ended = wait_outgoing_recipient(
        &a,
        logical,
        b.id,
        |row| row.state == OutgoingState::Failed(OutgoingFailReason::Refused),
        "removed member row ended",
    )
    .await;
    assert!(ended.store.is_none());
    wait_until(
        || store.object_body(copy.object_id).is_none(),
        "removed member stored copy deleted",
    )
    .await;
    wait_store_deletes_empty(&a).await;
    hold_get.add_permits(1);
    sa.stop().await;
    sb.stop().await;
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn page_arrives_over_the_store_and_a_bad_copy_is_refused_before_the_page_store() {
    let lab = fresh_lab(("PSA", "PSB")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let html = b"<h1>Store page</h1><p>Hello over the internet</p>".to_vec();
    let response = lab
        .a
        .node()
        .request(Request::PagePublish {
            label: "store".into(),
            title: "Store page".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(&html),
            contact: Some(lab.b.id),
            group: None,
            share: None,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    let published = response.result.unwrap();
    let key = published["page_key"].as_str().unwrap().to_owned();
    let logical: Uuid = published["sent"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row = wait_outgoing(
        &lab.a,
        logical,
        |row| row.store.is_some_and(|store| store.uploaded),
        "page uploaded",
    )
    .await;
    let wire = row.wire_item_id;
    let copy = row.store.unwrap();
    wait_offer(&lab.a, 1, "page offer").await;
    let received = wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "page received over the store",
    )
    .await;
    assert!(received.store_received, "row did not record the store path");
    wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Sent,
        "sender page delivered",
    )
    .await;
    let read = lab
        .b
        .node()
        .request(Request::PageRead {
            page_key: key.clone(),
            label: "store".into(),
        })
        .await;
    assert!(read.ok, "{:?}", read.error);
    let read = read.result.unwrap();
    assert_eq!(read["present"], true);
    assert_eq!(read["own"], false);
    assert_eq!(read["title"], "Store page");
    assert_eq!(B64.decode(read["html"].as_str().unwrap()).unwrap(), html);
    let got_json = list_row(&lab.b, lab.a.id, wire).await.unwrap();
    assert_eq!(got_json["over"], "internet");
    assert_eq!(got_json["kind"], "page");
    wait_object_gone(&lab.store, copy.object_id, "page stored copy deleted").await;
    wait_store_deletes_empty(&lab.a).await;
    wait_store_deletes_empty(&lab.b).await;
    lab.stop().await;

    // A copy whose bytes do not match the offer hash is refused with an answer,
    // and the page store never sees it.
    let lab = fresh_lab(("PSC", "PSD")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let hold = lab.store.hold_next_get();
    let html = b"<p>Tampered page</p>".to_vec();
    let response = lab
        .a
        .node()
        .request(Request::PagePublish {
            label: "bad".into(),
            title: "Bad copy".into(),
            name: "Aman".into(),
            end_ms: 0,
            html: B64.encode(&html),
            contact: Some(lab.b.id),
            group: None,
            share: None,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    let published = response.result.unwrap();
    let key = published["page_key"].as_str().unwrap().to_owned();
    let header_bytes = B64.decode(published["header"].as_str().unwrap()).unwrap();
    let logical: Uuid = published["sent"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row = wait_outgoing(
        &lab.a,
        logical,
        |row| row.store.is_some_and(|store| store.uploaded),
        "tampered page uploaded",
    )
    .await;
    let wire = row.wire_item_id;
    let copy = row.store.unwrap();
    let item_key = lab.a.node().state.item_keys.get(&wire).unwrap();
    let offer_hash = row.hash;
    wait_offer(&lab.a, 1, "tampered page offer").await;
    wait_until(|| lab.store.gets() >= 1, "B GET in flight").await;
    // Same sealed length and valid piece tags, but the plaintext differs from the
    // offered hash: the receiver must refuse it before the page store sees it.
    let mut plain = header_bytes;
    let mut changed = html.clone();
    *changed.last_mut().unwrap() ^= 0x01;
    plain.extend_from_slice(&changed);
    assert_eq!(plain.len(), row.total_len as usize);
    let count = plain.len().div_ceil(pathweft_core::ITEM_PIECE_BYTES) as u16;
    assert_eq!(count, row.piece_count);
    let mut body = Vec::new();
    for index in 0..u32::from(count) {
        let start = index as usize * pathweft_core::ITEM_PIECE_BYTES;
        let end = (start + pathweft_core::ITEM_PIECE_BYTES).min(plain.len());
        body.extend_from_slice(
            &pathweft_core::seal_item_piece(
                &item_key,
                &wire,
                index,
                count,
                row.total_len,
                &offer_hash,
                &plain[start..end],
            )
            .unwrap(),
        );
    }
    lab.store
        .insert_object(copy.object_id, copy.delete_token, body);
    hold.add_permits(1);
    let failed = wait_outgoing(
        &lab.a,
        logical,
        |row| row.state == OutgoingState::Failed(OutgoingFailReason::Refused),
        "sender refusal over the internet path",
    )
    .await;
    assert_eq!(failed.wire_item_id, wire);
    let bad_row = wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Failed(crate::items::IncomingFailReason::Broken),
        "bad page row failed",
    )
    .await;
    assert!(bad_row.store.is_none());
    let read = lab
        .b
        .node()
        .request(Request::PageRead {
            page_key: key,
            label: "bad".into(),
        })
        .await;
    assert!(read.ok, "{:?}", read.error);
    let read = read.result.unwrap();
    assert_eq!(read["present"], false, "bad copy reached the page store");
    assert!(
        lab.b
            .events_named("item_received")
            .iter()
            .all(|event| event["details"]["kind"] != "page"),
        "bad copy emitted item_received"
    );
    lab.stop().await;
}

async fn publish_page(peer: &Peer, contact: Option<NodeId>) -> pathweft_core::PageKey {
    let response = peer
        .node()
        .request(Request::PagePublish {
            label: String::new(),
            title: "Mine".into(),
            name: "Studio".into(),
            end_ms: 0,
            html: B64.encode(b"<p>whose page is this</p>"),
            contact,
            group: None,
            share: None,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    let result = response.result.unwrap();
    pathweft_core::PageKey::parse(result["page_key"].as_str().unwrap()).unwrap()
}

async fn wait_claim(at: &Peer, key: &pathweft_core::PageKey, author: NodeId, what: &str) {
    wait_until(
        || at.node().state.pages.claim_state(key) == crate::pages::ClaimState::Contact(author),
        what,
    )
    .await;
}

/// Two phones that only meet over the internet: the page must show its author there too.
#[tokio::test(flavor = "multi_thread")]
async fn page_claim_arrives_over_the_internet_with_the_page_even_when_an_earlier_one_was_lost() {
    let lab = fresh_lab(("PIA", "PIB")).await;
    let state = &lab.a.node().state;
    state.item_store_set_no_nearby_ms(0);
    // As if a claim of this start had been sent and lost: only the offer can bring it now.
    state.pages_rt.lock().unwrap().claims_sent.insert(lab.b.id);
    let key = publish_page(&lab.a, Some(lab.b.id)).await;
    wait_claim(
        &lab.b,
        &key,
        lab.a.id,
        "claim with the page over the internet",
    )
    .await;

    // Passing on a page of somebody else never sends our claim.
    let other = pathweft_core::PageKey::from_signing_key(
        &pathweft_core::SigningKey::from_seed([0x55; 32]).unwrap(),
    );
    let before = state.pages_rt.lock().unwrap().claims_sealed;
    state.send_page_claim_with_offer(lab.b.id, other).await;
    assert_eq!(
        state.pages_rt.lock().unwrap().claims_sealed,
        before,
        "a claim went out for a page that is not ours"
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn page_claim_goes_out_over_the_internet_after_a_contacts_next_message() {
    let lab = fresh_lab(("PNA", "PNB")).await;
    let key = publish_page(&lab.a, None).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        lab.b.node().state.pages.claim_state(&key),
        crate::pages::ClaimState::None,
        "a new key alone sends nothing over the internet"
    );
    let id = queue_text(lab.b.node(), lab.a.id).await;
    wait_claim(&lab.b, &key, lab.a.id, "claim after the contact's message").await;
    wait_until(
        || owner_state(lab.b.node(), id) == "delivered",
        "the message itself",
    )
    .await;
    lab.stop().await;
}
