//! Receiving side of photos over the internet (E-134): loopback fake store,
//! internet chat harness and direct item store checks. Never a real server.
#![allow(dead_code)]
use super::items_store_common::*;
use super::*;
use crate::items::{AcceptOutcome, IncomingFailReason, IncomingRow, IncomingState};
use crate::node::items::item_now_ms;
use pathweft_core::{ItemKind, ItemRefuseReason, ItemWantStatus};
use std::time::Duration;
use tokio::sync::Semaphore;

type AnswerTuple = (
    Uuid,
    NodeId,
    Option<NodeId>,
    ItemWantStatus,
    Option<ItemRefuseReason>,
    bool,
);

fn answers(peer: &Peer) -> Vec<AnswerTuple> {
    peer.node().state.item_store_in_answers()
}

fn count_answer(
    peer: &Peer,
    id: Uuid,
    status: ItemWantStatus,
    reason: Option<ItemRefuseReason>,
) -> usize {
    answers(peer)
        .into_iter()
        .filter(|a| a.0 == id && a.3 == status && a.4 == reason)
        .count()
}

async fn wait_answer(
    peer: &Peer,
    id: Uuid,
    status: ItemWantStatus,
    reason: Option<ItemRefuseReason>,
) {
    timeout(Duration::from_secs(20), async {
        loop {
            if count_answer(peer, id, status, reason) > 0 {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("answer {status:?}/{reason:?} never arrived"));
}

async fn accept_row(peer: &Peer, item: &TestItem, sender: NodeId) -> IncomingRow {
    let outcome = peer
        .node()
        .state
        .items
        .accept_incoming_async(item.accept_incoming(sender, None))
        .await
        .unwrap();
    assert!(
        matches!(outcome, AcceptOutcome::Accepted { .. }),
        "{outcome:?}"
    );
    peer.node().state.item_wake();
    find_incoming(peer, item.wire).await.unwrap()
}

async fn wait_received(peer: &Peer, item: &TestItem) -> IncomingRow {
    wait_incoming(
        peer,
        item.wire,
        |row| row.state == IncomingState::Received,
        "item received",
    )
    .await
}

fn advance(peer: &Peer, ms: u64) {
    peer.node().state.item_store_in_advance_test_clock(ms);
}

async fn advance_items_clock(peer: &Peer, ms: u64) {
    let items = Arc::clone(&peer.node().state.items);
    tokio::task::spawn_blocking(move || items.advance_clock_for_test(ms))
        .await
        .unwrap();
}

async fn wait_store_attempts(peer: &Peer, item: &TestItem, attempts: u8) -> IncomingRow {
    wait_incoming(
        peer,
        item.wire,
        |row| {
            row.store
                .is_some_and(|s| s.attempts == attempts && s.next_ms > 0)
        },
        "store transient failure scheduled",
    )
    .await
}

async fn wait_bad_try(peer: &Peer, item: &TestItem, bad_tries: u8) -> IncomingRow {
    wait_incoming(
        peer,
        item.wire,
        |row| {
            row.store
                .is_some_and(|s| s.bad_tries == bad_tries && s.next_ms > 0)
        },
        "store bad retry scheduled",
    )
    .await
}

async fn wait_no_store(peer: &Peer, item: &TestItem) -> IncomingRow {
    wait_incoming(
        peer,
        item.wire,
        |row| row.store.is_none(),
        "store place dropped",
    )
    .await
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

#[tokio::test(flavor = "multi_thread")]
async fn normal_fetch_with_restart_in_the_middle() {
    let mut lab = lab(("RIA", "RIB")).await;
    let item = TestItem::new(9_000);
    item.insert(&lab.store);
    let hold = lab.store.hold_next_get();
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_until(|| lab.store.gets() == 1, "first GET request").await;

    // Crash and restart the receiver while the first GET is still held.
    restart_receiver(&mut lab).await;
    hold.add_permits(1);

    advance(&lab.b, 60_000);
    lab.b.node().state.item_wake();
    let row = wait_received(&lab.b, &item).await;
    assert!(row.store.is_none());
    wait_answer(&lab.b, item.wire, ItemWantStatus::Done, None).await;
    assert_eq!(read_all(&lab.b, item.wire, "data").await, item.plain[512..]);
    wait_store_empty(&lab.store, "store empty after done").await;
    assert_eq!(lab.store.deletes(), vec![item.object_id]);
    assert!(lab.store.gets() >= 1);

    // A second tick/restart does not fetch a received item again.
    let gets = lab.store.gets();
    restart_receiver(&mut lab).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(lab.store.gets(), gets);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nearby_pieces_then_store_fetches_only_the_missing_ranges() {
    let mut lab = lab(("PRA", "PRB")).await;
    let item = TestItem::new(12_000); // 5 pieces
    assert_eq!(item.piece_count, 5);
    item.insert(&lab.store);
    // Keep the store receiver off until the nearby pieces are in, so the ranges are
    // determined by the received state and not by which task runs first.
    lab.sa.stop().await;
    lab.sb.stop().await;
    accept_row(&lab.b, &item, lab.a.id).await;

    // Pieces 0 and 2 arrive nearby; the store fills 1 and 3..5 with the right ranges.
    deliver_piece_nearby(&lab.a, &lab.b, &item, 0).await;
    deliver_piece_nearby(&lab.a, &lab.b, &item, 2).await;
    let (sa, sb) = start_internet(&lab.a, &lab.b, &lab.relays).await;
    lab.sa = sa;
    lab.sb = sb;
    lab.b.node().state.item_store_in_note_policy_changed();
    wait_until(|| lab.store.gets() >= 1, "store range GET").await;
    wait_received(&lab.b, &item).await;
    let ranges = lab.store.get_ranges();
    let expected = vec![
        (Some((3_088, 6_175)), item.object_id),
        (Some((9_264, item.body.len() as u64 - 1)), item.object_id),
    ];
    assert_eq!(ranges, expected, "range alignment to 3,088-byte pieces");
    assert_eq!(read_all(&lab.b, item.wire, "data").await, item.plain[512..]);
    wait_store_empty(&lab.store, "store empty").await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nearby_first_wins_and_store_is_not_fetched() {
    let mut lab = lab(("NFA", "NFB")).await;
    let item = TestItem::new(9_000);
    item.insert(&lab.store);
    // Start with internet off so the row can be set up with nearby pieces first.
    lab.sb.stop().await;
    accept_row(&lab.b, &item, lab.a.id).await;
    deliver_piece_nearby(&lab.a, &lab.b, &item, 0).await;
    set_nearby(&lab.b, &lab.a, true).await;
    wait_async(
        || async { lab.b.node().state.item_live(lab.a.id, None) },
        "nearby route live",
    )
    .await;
    let mut back = crate::internet::service::chat_relay::settings(&lab.relays, Default::default());
    back.generation = 2;
    lab.sb.enable(back).await.unwrap();
    lab.b.node().state.item_wake();
    sleep(Duration::from_millis(500)).await;
    assert_eq!(lab.store.gets(), 0, "store fetched while nearby was coming");

    // The rest arrives nearby: completes with no store GET at all.
    for index in 1..u32::from(item.piece_count) {
        deliver_piece_nearby(&lab.a, &lab.b, &item, index).await;
    }
    wait_received(&lab.b, &item).await;
    assert_eq!(lab.store.gets(), 0);
    assert_eq!(read_all(&lab.b, item.wire, "data").await, item.plain[512..]);
    wait_store_empty(&lab.store, "nearby completion still deletes the copy").await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nearby_appearing_during_a_fetch_does_not_abort_it() {
    let lab = lab(("NDA", "NDB")).await;
    let item = TestItem::new(9_000);
    item.insert(&lab.store);
    let hold = lab.store.hold_next_get();
    accept_row(&lab.b, &item, lab.a.id).await;
    wait_until(|| lab.store.gets() == 1, "GET request started").await;
    // Nearby route appears and one piece comes nearby; the running fetch finishes.
    deliver_piece_nearby(&lab.a, &lab.b, &item, 0).await;
    set_nearby(&lab.b, &lab.a, true).await;
    hold.add_permits(1);
    wait_received(&lab.b, &item).await;
    assert_eq!(lab.store.gets(), 1);
    assert_eq!(read_all(&lab.b, item.wire, "data").await, item.plain[512..]);
    wait_store_empty(&lab.store, "store empty").await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn item_stored_once_and_done_then_delete() {
    let lab = lab(("OSA", "OSB")).await;
    let item = TestItem::new(6_000);
    item.insert(&lab.store);
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    let row = wait_received(&lab.b, &item).await;
    assert!(row.store.is_none());
    wait_answer(&lab.b, item.wire, ItemWantStatus::Done, None).await;
    assert_eq!(
        count_answer(&lab.b, item.wire, ItemWantStatus::Done, None),
        1
    );
    let listed = list_row(&lab.b, lab.a.id, item.wire).await.unwrap();
    assert_eq!(listed["state"], "received");
    assert!(listed.get("store").is_none());
    assert_eq!(read_all(&lab.b, item.wire, "data").await, item.plain[512..]);
    wait_store_empty(&lab.store, "store empty").await;
    wait_store_deletes_empty(&lab.b).await;
    assert_eq!(lab.store.deletes(), vec![item.object_id]);
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        count_answer(&lab.b, item.wire, ItemWantStatus::Done, None),
        1
    );
    assert_eq!(lab.store.gets(), 1);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_failing_is_retried() {
    let lab = lab(("DFA", "DFB")).await;
    let item = TestItem::new(4_000);
    item.insert(&lab.store);
    lab.store.push_delete(DeleteAction::BadServer);
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_received(&lab.b, &item).await;
    wait_answer(&lab.b, item.wire, ItemWantStatus::Done, None).await;
    // First DELETE failed and is rescheduled in the durable pending-delete queue.
    wait_async(
        || async {
            lab.b
                .node()
                .state
                .items_snapshot()
                .await
                .unwrap()
                .store_deletes
                .iter()
                .any(|d| d.object_id == item.object_id && d.attempts == 1 && d.next_ms > 0)
        },
        "delete failure queued for retry",
    )
    .await;
    assert!(lab.store.object_body(item.object_id).is_some());
    advance(&lab.b, 60_000);
    wait_store_empty(&lab.store, "retried delete removes the object").await;
    wait_store_deletes_empty(&lab.b).await;
    assert_eq!(lab.store.deletes().len(), 2);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_between_saving_and_deleting_retries_after_restart() {
    let mut lab = lab(("CBA", "CBB")).await;
    let item = TestItem::new(4_000);
    item.insert(&lab.store);
    let hold = lab.store.hold_next_delete();
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_received(&lab.b, &item).await;
    wait_until(|| lab.store.deletes().len() == 1, "DELETE in flight").await;
    // Crash with the received row saved and the pending delete still on disk.
    restart_receiver(&mut lab).await;
    hold.add_permits(1);
    wait_store_empty(&lab.store, "pending delete resumed after restart").await;
    wait_store_deletes_empty(&lab.b).await;
    let row = find_incoming(&lab.b, item.wire).await.unwrap();
    assert_eq!(row.state, IncomingState::Received);
    assert_eq!(read_all(&lab.b, item.wire, "data").await, item.plain[512..]);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn not_found_one_retry_then_gone_new_place_and_limit_four() {
    let lab = lab(("GNA", "GNB")).await;
    let mut item = TestItem::new(4_000);
    let wire = item.wire;
    // Nothing at the store: 404 once, retried after 60 s, then refused gone.
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_bad_try(&lab.b, &item, 1).await;
    assert_eq!(
        count_answer(
            &lab.b,
            wire,
            ItemWantStatus::Refused,
            Some(ItemRefuseReason::Gone)
        ),
        0
    );
    assert_eq!(lab.store.gets(), 1);
    advance(&lab.b, 60_000);
    wait_incoming(
        &lab.b,
        wire,
        |row| row.store.is_none(),
        "first place dropped after two 404s",
    )
    .await;
    wait_answer(
        &lab.b,
        wire,
        ItemWantStatus::Refused,
        Some(ItemRefuseReason::Gone),
    )
    .await;
    assert_eq!(lab.store.gets(), 2);

    // A new place (second of four) succeeds and deletes the new object.
    item.object_id = [0x21; 16];
    item.delete_token = [0x22; 16];
    item.insert(&lab.store);
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_incoming(
        &lab.b,
        wire,
        |row| row.state == IncomingState::Received,
        "new place completes",
    )
    .await;
    wait_store_empty(&lab.store, "new place deleted").await;

    // Places are capped at four: use up the rest on missing objects.
    // A fresh item makes the count deterministic: place 1 (initial), 2, 3, 4.
    let capped = TestItem::new(4_000);
    let capped_wire = capped.wire;
    send_offer_internet(&lab.a, &lab.b, capped.inner_offer(Some(capped.place()))).await;
    wait_bad_try(&lab.b, &capped, 1).await;
    advance(&lab.b, 60_000);
    wait_no_store(&lab.b, &capped).await;
    for place_number in 2..=4u8 {
        let mut next = capped.clone_places();
        next.object_id = [0x30 + place_number; 16];
        next.delete_token = [0x40 + place_number; 16];
        send_offer_internet(&lab.a, &lab.b, next.inner_offer(Some(next.place()))).await;
        wait_incoming(
            &lab.b,
            capped_wire,
            |row| row.store_places == place_number,
            "new place accepted",
        )
        .await;
        wait_bad_try(&lab.b, &next, 1).await;
        advance(&lab.b, 60_000);
        wait_no_store(&lab.b, &next).await;
    }
    let before = find_incoming(&lab.b, capped_wire).await.unwrap();
    assert_eq!(before.store_places, 4);
    let mut fifth = capped.clone_places();
    fifth.object_id = [0x55; 16];
    fifth.delete_token = [0x56; 16];
    send_offer_internet(&lab.a, &lab.b, fifth.inner_offer(Some(fifth.place()))).await;
    sleep(Duration::from_millis(500)).await;
    let after = find_incoming(&lab.b, capped_wire).await.unwrap();
    assert!(after.store.is_none());
    assert_eq!(after.store_places, 4, "fifth place refused");
    assert_eq!(lab.store.gets_for(fifth.object_id), 0);
    lab.stop().await;
}

trait ClonePlaces {
    fn clone_places(&self) -> TestItem;
}

impl ClonePlaces for TestItem {
    fn clone_places(&self) -> TestItem {
        self.with_places(self.object_id, self.delete_token)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_bytes_tampered_piece_and_wrong_hash_retry_once_then_gone() {
    let lab = lab(("WBA", "WBB")).await;
    // Tampered object bytes: one retry, pieces cleared, then gone + delete.
    let tampered = TestItem::new(6_000);
    tampered.insert(&lab.store);
    lab.store
        .insert_object(tampered.object_id, tampered.delete_token, {
            let mut body = tampered.body.clone();
            body[100] ^= 0xFF;
            body
        });
    send_offer_internet(&lab.a, &lab.b, tampered.inner_offer(Some(tampered.place()))).await;
    let row = wait_bad_try(&lab.b, &tampered, 1).await;
    assert!(row.received.is_empty(), "tampered copy pieces were kept");
    assert_eq!(lab.store.gets(), 1);
    advance(&lab.b, 60_000);
    wait_no_store(&lab.b, &tampered).await;
    wait_answer(
        &lab.b,
        tampered.wire,
        ItemWantStatus::Refused,
        Some(ItemRefuseReason::Gone),
    )
    .await;
    assert_eq!(lab.store.gets(), 2);
    wait_store_empty(&lab.store, "tampered copy deleted").await;

    // Wrong whole-item hash: tags and pieces open, hash fails, all pieces
    // are thrown away before the second fetch, then refused gone.
    let wrong_hash = [3u8; 32];
    let wrong = TestItem::with_hash(4_000, Some(wrong_hash));
    wrong.insert(&lab.store);
    send_offer_internet(&lab.a, &lab.b, wrong.inner_offer(Some(wrong.place()))).await;
    let row = wait_bad_try(&lab.b, &wrong, 1).await;
    assert!(row.received.is_empty(), "wrong-hash pieces were kept");
    assert!(row.state.is_incomplete());
    assert_eq!(lab.store.gets(), 3);
    advance(&lab.b, 60_000);
    wait_no_store(&lab.b, &wrong).await;
    wait_answer(
        &lab.b,
        wrong.wire,
        ItemWantStatus::Refused,
        Some(ItemRefuseReason::Gone),
    )
    .await;
    assert_eq!(lab.store.gets(), 4);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tampered_short_and_long_pieces_never_mark_received() {
    let lab = lab(("TSA", "TSB")).await;
    let item = TestItem::new(8_000);
    accept_row(&lab.b, &item, lab.a.id).await;
    let good = item.pieces[0].clone();
    let state = &lab.b.node().state;
    let mut tampered = good.clone();
    tampered[20] ^= 1;
    for (name, bytes) in [
        ("tampered", tampered),
        ("too short", good[..good.len() - 1].to_vec()),
        ("too long", [good.as_slice(), &[0u8]].concat()),
    ] {
        let result = state
            .items
            .write_piece_store_async(item.wire, item.object_id, 0, bytes)
            .await;
        assert!(result.is_err(), "{name} piece was accepted");
        let row = find_incoming(&lab.b, item.wire).await.unwrap();
        assert!(row.received.is_empty(), "{name} piece marked received");
    }
    let row = state
        .items
        .write_piece_store_async(item.wire, item.object_id, 0, good)
        .await;
    assert!(row.is_ok());
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_server_fault_once_then_recovers() {
    let lab = lab(("SFA", "SFB")).await;
    let faults = [
        GetAction::Status(500),
        GetAction::Status(416),
        GetAction::Status(429),
        GetAction::ShortBody,
        GetAction::LongBody,
        GetAction::WrongRange,
        GetAction::BadContentRange,
    ];
    for action in faults {
        let item = TestItem::new(4_000);
        item.insert(&lab.store);
        lab.store.push_get(action);
        send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
        let row = wait_store_attempts(&lab.b, &item, 1).await;
        assert!(row.store.is_some(), "{action:?} dropped the place");
        assert!(lab.store.gets() > 0);
        advance(&lab.b, 30_000);
        wait_incoming(
            &lab.b,
            item.wire,
            |row| row.state == IncomingState::Received,
            "recovers after server fault",
        )
        .await;
        wait_store_empty(&lab.store, "faulted item deleted").await;
    }

    // Offline (connection refused): one transient failure, then recovers.
    let closed = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let item = TestItem::new(4_000);
    item.insert(&lab.store);
    lab.b.node().state.item_store_use_lab(closed);
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_store_attempts(&lab.b, &item, 1).await;
    lab.b.node().state.item_store_use_lab(lab.store.port);
    advance(&lab.b, 30_000);
    wait_incoming(
        &lab.b,
        item.wire,
        |row| row.state == IncomingState::Received,
        "recovers after offline",
    )
    .await;
    wait_store_empty(&lab.store, "offline item deleted").await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn internet_off_and_roaming_mid_fetch_resume() {
    let mut lab = lab(("ROA", "ROB")).await;
    let item = TestItem::new(6_000);
    item.insert(&lab.store);
    let hold = lab.store.hold_next_get();
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_until(|| lab.store.gets() == 1, "GET started").await;
    // Internet off: the running GET is refused as not allowed, no attempt counted.
    lab.sb.stop().await;
    wait_incoming(
        &lab.b,
        item.wire,
        |row| row.store.is_some_and(|s| !s.downloading && s.next_ms > 0),
        "fetch stopped when internet went off",
    )
    .await;
    let row = find_incoming(&lab.b, item.wire).await.unwrap();
    assert_eq!(row.store.unwrap().attempts, 0);
    sleep(Duration::from_millis(300)).await;
    assert_eq!(lab.store.gets(), 1);
    // Back on with a new generation/network policy (roaming): resumes after the minute.
    let mut new_settings =
        crate::internet::service::chat_relay::settings(&lab.relays, Default::default());
    new_settings.generation = 2;
    lab.sb.enable(new_settings).await.unwrap();
    lab.b.node().state.item_wake();
    advance(&lab.b, 60_000);
    hold.add_permits(1);
    wait_incoming(
        &lab.b,
        item.wire,
        |row| row.state == IncomingState::Received,
        "resumed after internet came back",
    )
    .await;
    wait_store_empty(&lab.store, "store empty").await;
    // Repeated Status reads do not bring a retry forward.
    let gets_before = lab.store.gets();
    for _ in 0..20 {
        let _ = lab.b.node().request(Request::Status).await;
    }
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        count_answer(&lab.b, item.wire, ItemWantStatus::Done, None),
        1
    );
    assert_eq!(lab.store.gets(), gets_before);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn internet_offer_gate_refuses_stranger_blocked_voice_no_store_expired_too_large() {
    let lab = lab(("OIA", "OIB")).await;
    let item = TestItem::new(4_000);

    // Stranger (not a pinned contact).
    let stranger = Peer::new("STR");
    let stranger_id = stranger.id;
    let stranger_key = stranger.key;
    receive_offer_over_internet(
        &lab.b,
        stranger_key,
        stranger_id,
        item.offer_msg(Some(item.place())),
        None,
    )
    .await;
    // Blocked contact.
    let block = lab
        .b
        .node()
        .request(Request::ContactBlock { contact: lab.a.id })
        .await;
    assert!(block.ok, "{:?}", block.error);
    receive_offer_over_internet(
        &lab.b,
        lab.a.key,
        lab.a.id,
        item.offer_msg(Some(item.place())),
        None,
    )
    .await;
    // Unblock again for the remaining gate cases.
    let unblock = lab
        .b
        .node()
        .request(Request::ContactUnblock { contact: lab.a.id })
        .await;
    assert!(unblock.ok, "{:?}", unblock.error);

    // Voice over the internet is refused quietly.
    let mut voice = item.offer_msg(Some(item.place()));
    voice.kind = ItemKind::Voice;
    voice.photo = None;
    voice.voice = Some(pathweft_core::VoiceMeta { waveform_len: 64 });
    voice.duration_ms = Some(5_000);
    voice.codec = Some(pathweft_core::ItemCodec::AacLcMp4);
    receive_offer_over_internet(&lab.b, lab.a.key, lab.a.id, voice, None).await;
    // Photo without a store place is refused over the internet.
    receive_offer_over_internet(&lab.b, lab.a.key, lab.a.id, item.offer_msg(None), None).await;
    // Expired offer.
    let mut expired = item.offer_msg(Some(item.place()));
    expired.expiry_ms = item_now_ms() - 60_000;
    receive_offer_over_internet(&lab.b, lab.a.key, lab.a.id, expired, None).await;
    // Too large offer (over the item size cap).
    let mut too_large = item.offer_msg(Some(item.place()));
    too_large.total_len = pathweft_core::MAX_PHOTO_ITEM_BYTES + 1;
    receive_offer_over_internet(&lab.b, lab.a.key, lab.a.id, too_large, None).await;
    sleep(Duration::from_millis(500)).await;
    assert!(
        incoming_rows(&lab.b).await.is_empty(),
        "a refused offer wrote a row"
    );
    assert_eq!(
        answers(&lab.b)
            .iter()
            .filter(|a| a.0 == item.wire && a.3 == ItemWantStatus::Done)
            .count(),
        0
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replayed_old_offer_answers_done_at_most_once_in_ten_minutes() {
    let lab = lab(("RPA", "RPB")).await;
    let item = TestItem::new(4_000);
    item.insert(&lab.store);
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_received(&lab.b, &item).await;
    wait_store_empty(&lab.store, "store empty").await;
    let deleted = lab
        .b
        .node()
        .request(Request::ItemDelete { id: item.wire })
        .await;
    assert!(deleted.ok, "{:?}", deleted.error);
    assert!(find_incoming(&lab.b, item.wire).await.is_none());

    let before = count_answer(&lab.b, item.wire, ItemWantStatus::Done, None);
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    timeout(Duration::from_secs(10), async {
        loop {
            if count_answer(&lab.b, item.wire, ItemWantStatus::Done, None) > before {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("first replay answered done");
    let after_first = count_answer(&lab.b, item.wire, ItemWantStatus::Done, None);
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(
        count_answer(&lab.b, item.wire, ItemWantStatus::Done, None),
        after_first,
        "second replay within ten minutes answered again"
    );
    advance(&lab.b, 600_001);
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    timeout(Duration::from_secs(10), async {
        loop {
            if count_answer(&lab.b, item.wire, ItemWantStatus::Done, None) > after_first {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("replay after ten minutes answered done");
    assert!(find_incoming(&lab.b, item.wire).await.is_none());
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_hundred_offers_from_one_contact_stay_bounded() {
    let lab = lab(("HOA", "HOB")).await;
    let item = TestItem::new(4_000);
    let state = &lab.b.node().state;
    for _ in 0..100 {
        let next = TestItem::new(4_000);
        // Use the item's own wire id but drop it: same sender, many different items.
        let mut offer = next.offer_msg(Some(next.place()));
        offer.expiry_ms = item_now_ms() + 86_400_000;
        receive_offer_over_internet(&lab.b, lab.a.key, lab.a.id, offer, None).await;
    }
    // Also the original item is bounded by the same limits.
    receive_offer_over_internet(
        &lab.b,
        lab.a.key,
        lab.a.id,
        item.offer_msg(Some(item.place())),
        None,
    )
    .await;
    sleep(Duration::from_millis(500)).await;
    let rows = incoming_rows(&lab.b).await;
    assert!(rows.len() <= 6, "100 offers wrote {} rows", rows.len());
    assert!(rows.iter().filter(|r| r.state.is_incomplete()).count() <= 2);
    // The ratchet and node still answer ordinary messages.
    let start = std::time::Instant::now();
    let id = queue_text(lab.a.node(), lab.b.id).await;
    wait_until(
        || owner_state(lab.a.node(), id) == "delivered",
        "text after offer flood",
    )
    .await;
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(state.item_store_in_answers().len(), answers(&lab.b).len());
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_removal_delete_block_contact_chat_cancel_and_delete_object() {
    let mut lab = lab(("RMA", "RMB")).await;

    // Each case starts a held GET and then removes the item's chat side on the receiver.
    async fn held_item(lab: &Lab, len: usize) -> (TestItem, Arc<Semaphore>) {
        let item = TestItem::new(len);
        item.insert(&lab.store);
        let hold = lab.store.hold_next_get();
        let gets_before = lab.store.gets();
        send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
        wait_until(|| lab.store.gets() > gets_before, "held GET").await;
        (item, hold)
    }

    // 1. Item delete.
    let (item, hold) = held_item(&lab, 4_000).await;
    let deleted = lab
        .b
        .node()
        .request(Request::ItemDelete { id: item.wire })
        .await;
    assert!(deleted.ok, "{:?}", deleted.error);
    hold.add_permits(1);
    wait_until(
        || !lab.b.node().state.store_slot.busy(),
        "slot free after item delete",
    )
    .await;
    wait_until(
        || lab.store.object_body(item.object_id).is_none(),
        "object deleted after item delete",
    )
    .await;
    assert!(find_incoming(&lab.b, item.wire).await.is_none());

    // 2. Block removes the row, cancels the fetch and deletes the object.
    let (item, hold) = held_item(&lab, 4_000).await;
    let blocked = lab
        .b
        .node()
        .request(Request::ContactBlock { contact: lab.a.id })
        .await;
    assert!(blocked.ok, "{:?}", blocked.error);
    hold.add_permits(1);
    wait_until(
        || lab.store.object_body(item.object_id).is_none(),
        "object deleted after block",
    )
    .await;
    assert!(find_incoming(&lab.b, item.wire).await.is_none());
    let unblocked = lab
        .b
        .node()
        .request(Request::ContactUnblock { contact: lab.a.id })
        .await;
    assert!(unblocked.ok, "{:?}", unblocked.error);

    // 3. Contact removal.
    let (item, hold) = held_item(&lab, 4_000).await;
    let forgotten = lab
        .b
        .node()
        .request(Request::ContactForget { contact: lab.a.id })
        .await;
    assert!(forgotten.ok, "{:?}", forgotten.error);
    hold.add_permits(1);
    wait_until(
        || lab.store.object_body(item.object_id).is_none(),
        "object deleted after contact removal",
    )
    .await;
    assert!(find_incoming(&lab.b, item.wire).await.is_none());
    // Add the contact back for the chat case.
    let added = lab
        .b
        .node()
        .request(Request::AddContact {
            public_key: lab.a.key,
        })
        .await;
    assert!(added.ok, "{:?}", added.error);

    // 4. Personal chat deletion.
    let (item, hold) = held_item(&lab, 4_000).await;
    lab.b.node().forget_personal_messages(lab.a.id).unwrap();
    hold.add_permits(1);
    wait_until(
        || lab.store.object_body(item.object_id).is_none(),
        "object deleted after chat deletion",
    )
    .await;
    assert!(find_incoming(&lab.b, item.wire).await.is_none());

    // 5. Group removal is checked separately with a real group.
    lab.sa.stop().await;
    lab.sb.stop().await;
    lab.a.stop().await;
    lab.b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fetching_task_panic_releases_busy_and_the_slot() {
    let lab = lab(("PNA", "PNB")).await;
    let item = TestItem::new(4_000);
    item.insert(&lab.store);
    let state = &lab.b.node().state;
    lab.b.node().state.item_store_in_panic_next_fetch();
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    // Wait for the offer row, then for the simulated panic and the guard cleanup.
    wait_incoming(&lab.b, item.wire, |_| true, "offer row").await;
    wait_until(
        || state.item_store_in_panic_triggered(),
        "simulated fetch panic started",
    )
    .await;
    wait_until(
        || state.item_store_in_active().is_none() && !state.store_slot.busy(),
        "guard cleared busy/active and slot after panic",
    )
    .await;
    // The next tick fetches normally.
    state.item_wake();
    wait_received(&lab.b, &item).await;
    wait_store_empty(&lab.store, "store empty").await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_ticks_wait_for_a_wake_without_policy_or_work() {
    let mut lab = lab(("IDA", "IDB")).await;
    let state = &lab.b.node().state;
    let ticks = || state.items_rt.lock().unwrap().ticks;
    sleep(Duration::from_millis(500)).await;
    let before = ticks();
    let window = Duration::from_millis(600);
    sleep(window).await;
    assert_eq!(ticks(), before, "idle store receiver ticks");

    // With a stored row but no policy, the receiver still asks for no periodic tick.
    let item = TestItem::new(4_000);
    item.insert(&lab.store);
    lab.sb.stop().await;
    let outcome = state
        .items
        .accept_incoming_async(item.accept_incoming(lab.a.id, None))
        .await
        .unwrap();
    assert!(matches!(outcome, AcceptOutcome::Accepted { .. }));
    state.item_wake();
    // The new row is paused once (two row changes, the second after the emit
    // gap of items_changed); let both settle before checking the idle wait.
    sleep(Duration::from_millis(1_100)).await;
    let before = ticks();
    sleep(window).await;
    assert_eq!(ticks(), before, "ticks without an internet policy");
    assert!(
        state.items_rt.lock().unwrap().asked_wait.is_none(),
        "periodic tick asked for without policy"
    );

    // With policy and nothing to do, the receiver waits for a wake too.
    let (sa, sb) = start_internet(&lab.a, &lab.b, &lab.relays).await;
    lab.sa = sa;
    lab.sb = sb;
    wait_received(&lab.b, &item).await;
    wait_store_empty(&lab.store, "store empty").await;
    wait_store_deletes_empty(&lab.b).await;
    let deleted = lab
        .b
        .node()
        .request(Request::ItemDelete { id: item.wire })
        .await;
    assert!(deleted.ok, "{:?}", deleted.error);
    sleep(Duration::from_millis(600)).await;
    let before = ticks();
    sleep(window).await;
    assert_eq!(ticks(), before, "ticks with nothing to do");
    assert!(
        state.items_rt.lock().unwrap().asked_wait.is_none(),
        "periodic tick asked for with nothing to do"
    );
    lab.stop().await;
}

async fn group_setup(
    names: (&str, &str),
    version: u64,
) -> (
    Peer,
    Peer,
    FakeStore,
    Vec<crate::internet::service::chat_relay::Mock>,
    crate::internet::service::InternetService,
    crate::internet::service::InternetService,
    NodeId,
) {
    let store = FakeStore::start().await;
    let (mut a, mut b) = (Peer::new(names.0), Peer::new(names.1));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    let group = super::group_messages::group_of(&a, &[&b]).await;
    // Drop the nearby routes so only the store path is available for the group item.
    set_nearby(&a, &b, false).await;
    set_nearby(&b, &a, false).await;
    a.node().state.item_store_use_lab(store.port);
    b.node().state.item_store_use_lab(store.port);
    let relays = vec![crate::internet::service::chat_relay::Mock::new().await];
    let (sa, sb) = enable_internet_version(&a, &b, &relays, 1, version).await;
    (a, b, store, relays, sa, sb, group)
}

#[tokio::test(flavor = "multi_thread")]
async fn group_offer_accepted_with_internet_way_and_refused_without() {
    // With group internet allowed (version 1 static routes): accepted.
    let (mut a, mut b, store, _relays, mut sa, mut sb, group) =
        group_setup(("GWA", "GWB"), 1).await;
    let item = TestItem::new(4_000);
    item.insert(&store);
    let mut msg = item.offer_msg(Some(item.place()));
    msg.group_id = Some(group);
    {
        let state = &b.node().state;
        internet::as_internet(state.item_offer_received(a.key, a.id, None, msg)).await;
    }
    let row = wait_incoming(&b, item.wire, |_| true, "group offer row").await;
    assert_eq!(row.group_id, Some(group));
    wait_incoming(
        &b,
        item.wire,
        |row| row.state == IncomingState::Received,
        "group item fetched",
    )
    .await;
    wait_store_empty(&store, "group store empty").await;
    sa.stop().await;
    sb.stop().await;
    a.stop().await;
    b.stop().await;

    // Without an internet way for groups (version 2 routes): ignored, no row.
    let (mut a2, mut b2, store2, _relays2, mut sa2, mut sb2, group2) =
        group_setup(("GXA", "GXB"), 2).await;
    let item2 = TestItem::new(4_000);
    item2.insert(&store2);
    let mut msg2 = item2.offer_msg(Some(item2.place()));
    msg2.group_id = Some(group2);
    {
        let state = &b2.node().state;
        internet::as_internet(state.item_offer_received(a2.key, a2.id, None, msg2)).await;
    }
    sleep(Duration::from_millis(500)).await;
    assert!(
        incoming_rows(&b2).await.is_empty(),
        "group offer without internet way wrote a row"
    );
    assert_eq!(store2.gets(), 0);
    sa2.stop().await;
    sb2.stop().await;
    a2.stop().await;
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn group_removal_during_fetch_cancels_and_deletes() {
    let (mut a, mut b, store, _relays, mut sa, mut sb, group) =
        group_setup(("GRA", "GRB"), 1).await;
    let item = TestItem::new(4_000);
    item.insert(&store);
    let hold = store.hold_next_get();
    let outcome = b
        .node()
        .state
        .items
        .accept_incoming_async(item.accept_incoming(a.id, Some(group)))
        .await
        .unwrap();
    assert!(
        matches!(outcome, AcceptOutcome::Accepted { .. }),
        "{outcome:?}"
    );
    b.node().state.item_wake();
    wait_until(|| store.gets() == 1, "group held GET").await;
    let forgot = b.node().request(Request::GroupForget { group }).await;
    assert!(forgot.ok, "{:?}", forgot.error);
    hold.add_permits(1);
    wait_until(
        || store.object_body(item.object_id).is_none(),
        "group object deleted after group removal",
    )
    .await;
    assert!(find_incoming(&b, item.wire).await.is_none());
    sa.stop().await;
    sb.stop().await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn older_failing_item_does_not_hold_up_a_newer_due_one() {
    let lab = lab(("ODA", "ODB")).await;
    let older = TestItem::new(4_000);
    let newer = TestItem::new(4_000);
    newer.insert(&lab.store);
    // Older row fails 404 once and is backed off; it is older by created_ms.
    let mut req = older.accept_incoming(lab.a.id, None);
    req.created_ms = item_now_ms() - 10_000;
    let outcome = lab
        .b
        .node()
        .state
        .items
        .accept_incoming_async(req)
        .await
        .unwrap();
    assert!(matches!(outcome, AcceptOutcome::Accepted { .. }));
    lab.b.node().state.item_wake();
    wait_bad_try(&lab.b, &older, 1).await;
    // Newer row is due now and completes without waiting for the older backoff.
    let outcome = lab
        .b
        .node()
        .state
        .items
        .accept_incoming_async(newer.accept_incoming(lab.a.id, None))
        .await
        .unwrap();
    assert!(matches!(outcome, AcceptOutcome::Accepted { .. }));
    lab.b.node().state.item_wake();
    wait_incoming(
        &lab.b,
        newer.wire,
        |row| row.state == IncomingState::Received,
        "newer item received",
    )
    .await;
    let old_row = find_incoming(&lab.b, older.wire).await.unwrap();
    assert!(old_row.store.is_some());
    assert_eq!(old_row.store.unwrap().bad_tries, 1);
    wait_store_empty(&lab.store, "newer item deleted").await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn status_reads_do_not_defeat_backoff_and_early_tries_are_capped() {
    let lab = lab(("BKA", "BKB")).await;
    let item = TestItem::new(4_000);
    item.insert(&lab.store);
    // Five server faults drive the transient ladder to the 6 h wait.
    for _ in 0..6 {
        lab.store.push_get(GetAction::Status(500));
    }
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_store_attempts(&lab.b, &item, 1).await;
    assert_eq!(lab.store.gets(), 1);
    // Polling Status like the app does never brings the retry forward.
    for _ in 0..20 {
        let _ = lab.b.node().request(Request::Status).await;
    }
    sleep(Duration::from_millis(300)).await;
    assert_eq!(lab.store.gets(), 1, "Status read brought a retry forward");
    // Climb the ladder with real time advances to attempts 4 (6 h wait).
    for (attempts, wait_ms) in [(2u8, 30_000u64), (3, 120_000), (4, 600_000)] {
        advance(&lab.b, wait_ms);
        wait_store_attempts(&lab.b, &item, attempts).await;
    }
    assert_eq!(lab.store.gets(), 4);
    // One real policy change brings one early try forward after a minute.
    let state = &lab.b.node().state;
    state.item_store_in_note_policy_changed();
    for _ in 0..20 {
        let _ = lab.b.node().request(Request::Status).await;
    }
    advance(&lab.b, 60_000);
    wait_store_attempts(&lab.b, &item, 5).await;
    assert_eq!(lab.store.gets(), 5);
    // At most three early tries per hour and item.
    for expected_gets in [6usize, 7] {
        state.item_store_in_note_policy_changed();
        advance(&lab.b, 60_000);
        wait_until(|| lab.store.gets() == expected_gets, "early retry try").await;
    }
    // Fourth early trigger within the hour is ignored.
    state.item_store_in_note_policy_changed();
    advance(&lab.b, 60_000);
    sleep(Duration::from_millis(400)).await;
    assert_eq!(
        lab.store.gets(),
        7,
        "more than three early tries in an hour"
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_403_is_retried_on_the_normal_ladder() {
    let lab = lab(("D4A", "D4B")).await;
    let item = TestItem::new(4_000);
    item.insert(&lab.store);
    lab.store.push_delete(DeleteAction::WrongToken);
    send_offer_internet(&lab.a, &lab.b, item.inner_offer(Some(item.place()))).await;
    wait_received(&lab.b, &item).await;
    wait_answer(&lab.b, item.wire, ItemWantStatus::Done, None).await;
    wait_async(
        || async {
            lab.b
                .node()
                .state
                .items_snapshot()
                .await
                .unwrap()
                .store_deletes
                .iter()
                .any(|d| d.object_id == item.object_id && d.attempts == 1 && d.next_ms > 0)
        },
        "403 delete queued on the retry ladder",
    )
    .await;
    assert!(lab.store.object_body(item.object_id).is_some());
    advance(&lab.b, 60_000);
    wait_store_empty(&lab.store, "retried delete removes the object").await;
    wait_store_deletes_empty(&lab.b).await;
    assert_eq!(lab.store.deletes().len(), 2);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stalled_rows_keep_their_copy_and_a_reoffered_one_fetches_the_same_copy() {
    let lab = lab(("S2A", "S2B")).await;
    let one = TestItem::new(4_000);
    let two = TestItem::new(4_000);
    let three = TestItem::new(4_000);
    for item in [&one, &two, &three] {
        item.insert(&lab.store);
    }
    lab.store.push_get(GetAction::Status(500));
    send_offer_internet(&lab.a, &lab.b, one.inner_offer(Some(one.place()))).await;
    wait_store_attempts(&lab.b, &one, 1).await;
    advance_items_clock(&lab.b, 1_000).await;
    lab.store.push_get(GetAction::Status(500));
    send_offer_internet(&lab.a, &lab.b, two.inner_offer(Some(two.place()))).await;
    wait_store_attempts(&lab.b, &two, 1).await;
    // Let the quiet-row eviction consider these rows old enough.
    advance_items_clock(&lab.b, 10 * 60_000 + 1_000).await;
    lab.store.push_get(GetAction::Status(500));
    send_offer_internet(&lab.a, &lab.b, three.inner_offer(Some(three.place()))).await;
    let stalled = wait_incoming(
        &lab.b,
        one.wire,
        |row| row.state == IncomingState::Failed(IncomingFailReason::Stalled),
        "photo 1 stalled",
    )
    .await;
    assert!(stalled.store.is_none());
    wait_store_attempts(&lab.b, &three, 1).await;
    assert!(
        lab.store.deletes().is_empty(),
        "stalled rows queued a store delete: {:?}",
        lab.store.deletes()
    );
    assert!(lab.store.object_body(one.object_id).is_some());
    let puts_before = lab.store.puts();
    send_offer_internet(&lab.a, &lab.b, one.inner_offer(Some(one.place()))).await;
    let received = wait_received(&lab.b, &one).await;
    assert!(
        received.store_received,
        "photo 1 did not arrive from the store"
    );
    assert_eq!(
        lab.store.gets_for(one.object_id),
        2,
        "the same stored copy was fetched again after the failed first GET"
    );
    assert_eq!(lab.store.puts(), puts_before, "no second upload");
    assert_eq!(read_all(&lab.b, one.wire, "data").await, one.plain[512..]);
    wait_until(
        || lab.store.deletes().contains(&one.object_id),
        "copy deleted after it was received",
    )
    .await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_copies_from_one_sender_make_it_nearby_only_after_eight_in_a_day() {
    let lab = lab(("B3A", "B3B")).await;
    let bad_item = || {
        let item = TestItem::with_hash(4_000, Some([3u8; 32]));
        item.insert(&lab.store);
        item
    };
    let drop_row = |item: &TestItem| {
        let node = lab.b.node();
        let id = item.wire;
        async move {
            let response = node.request(Request::ItemDelete { id }).await;
            assert!(response.ok, "{:?}", response.error);
        }
    };
    for _ in 0..7 {
        let bad = bad_item();
        send_offer_internet(&lab.a, &lab.b, bad.inner_offer(Some(bad.place()))).await;
        wait_bad_try(&lab.b, &bad, 1).await;
        drop_row(&bad).await;
    }
    // Seven bad copies do not block the store yet.
    let good = TestItem::new(4_000);
    good.insert(&lab.store);
    send_offer_internet(&lab.a, &lab.b, good.inner_offer(Some(good.place()))).await;
    let row = wait_received(&lab.b, &good).await;
    assert!(row.store_received);
    assert!(lab.store.gets_for(good.object_id) >= 1);
    drop_row(&good).await;
    // The eighth bad copy within 24 h bans stored copies from this sender.
    let eighth = bad_item();
    send_offer_internet(&lab.a, &lab.b, eighth.inner_offer(Some(eighth.place()))).await;
    wait_bad_try(&lab.b, &eighth, 1).await;
    drop_row(&eighth).await;
    let nearby_only = TestItem::new(4_000);
    nearby_only.insert(&lab.store);
    send_offer_internet(
        &lab.a,
        &lab.b,
        nearby_only.inner_offer(Some(nearby_only.place())),
    )
    .await;
    let row = wait_incoming(
        &lab.b,
        nearby_only.wire,
        |row| row.store.is_none(),
        "banned sender offered nearby only",
    )
    .await;
    assert!(row.store.is_none());
    for index in 0..u32::from(nearby_only.piece_count) {
        deliver_piece_nearby(&lab.a, &lab.b, &nearby_only, index).await;
    }
    let row = wait_received(&lab.b, &nearby_only).await;
    assert!(!row.store_received);
    assert_eq!(lab.store.gets_for(nearby_only.object_id), 0);
    assert_eq!(
        read_all(&lab.b, nearby_only.wire, "data").await,
        nearby_only.plain[512..]
    );
    // Once the 24 h window is over, stored copies from this sender work again.
    advance(&lab.b, 24 * 60 * 60 * 1000 + 1);
    let later = TestItem::new(4_000);
    later.insert(&lab.store);
    send_offer_internet(&lab.a, &lab.b, later.inner_offer(Some(later.place()))).await;
    let row = wait_received(&lab.b, &later).await;
    assert!(row.store_received);
    assert!(lab.store.gets_for(later.object_id) >= 1);
    lab.stop().await;
}
