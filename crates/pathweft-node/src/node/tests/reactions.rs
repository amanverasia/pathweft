//! Step R5: personal reactions. Direct sends (never the outbox), receipts after the extras
//! save, the 5 min / 30 min / 2 h / 6 h resend schedule to 7 days, 30 sends a minute out and
//! 60 an hour in per person, blocked senders dropped, and `chat_extras_changed` instead of
//! any notifying event.
use super::*;
use crate::chat_extras;
use crate::node::tests::group_messages;

const TTL: u64 = 600_000;

fn forget_version(peer: &Peer, contact: NodeId) {
    peer.node().state.groupmsg.set_contact_version(contact, 0);
    let now = outbox::now_ms().unwrap_or(0);
    peer.node().state.features.mark_proof(contact, 0);
    peer.node().state.features.mark_sent(contact, now);
    peer.node().state.features.mark_answer(contact, now);
}

fn teach3(peer: &Peer, contact: NodeId) {
    peer.node().state.features_raise(contact, 3);
}

fn set_debounce(peer: &Peer, ms: u64) {
    peer.node()
        .state
        .reaction_debounce_ms
        .store(ms, Ordering::Relaxed);
}

async fn established_pair() -> (Peer, Peer) {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    let _group = group_messages::group_of(&a, &[&b]).await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    teach3(&a, b.id);
    teach3(&b, a.id);
    set_debounce(&a, 30);
    set_debounce(&b, 30);
    (a, b)
}

async fn queue(peer: &Peer, to: NodeId, text: &str) -> Uuid {
    let response = peer
        .node()
        .request(Request::Queue {
            reply: None,
            to,
            message: text.to_owned(),
            ttl_ms: TTL,
            channel: None,
        })
        .await;
    assert!(response.ok, "queue failed: {:?}", response.error);
    serde_json::from_value(response.result.unwrap()["message_id"].clone()).unwrap()
}

fn page_row(peer: &Peer, contact: NodeId, id: Uuid) -> Option<Value> {
    let page = peer.node().personal_messages(Some(contact), 0).unwrap();
    page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["message_id"] == id.to_string())
        .cloned()
}

async fn wait_row(peer: &Peer, contact: NodeId, id: Uuid) -> Value {
    let mut found = None;
    let _ = timeout(Duration::from_secs(20), async {
        loop {
            if let Some(row) = page_row(peer, contact, id) {
                found = Some(row);
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    found.unwrap_or_else(|| panic!("message {id} never arrived"))
}

async fn wait_until(mut check: impl FnMut() -> bool, what: &str) {
    let done = timeout(Duration::from_secs(20), async {
        while !check() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(done.is_ok(), "timed out waiting for {what}");
}

fn pending_count(peer: &Peer, contact: NodeId) -> usize {
    peer.node()
        .state
        .chat_extras
        .pending(chat_extras::ChatId::personal(contact))
        .len()
}

/// Seal one raw reaction from `from` to `to` and hand it straight to `to`'s receive path.
async fn raw_reaction(
    from: &Peer,
    to: &Peer,
    reaction_id: Uuid,
    target: Uuid,
    mine: bool,
    emoji: u8,
    n: u32,
) {
    let inner = Inner::Reaction {
        id: reaction_id,
        to: target,
        mine,
        emoji,
        n,
    };
    let plaintext = inner.to_bytes().unwrap();
    let sessions = from.node().state.sessions.as_ref().unwrap();
    let sealed = {
        let guard = sessions.lock(to.id).await.unwrap();
        sessions.encrypt_locked(&guard, &plaintext).unwrap()
    };
    let packet = from
        .node()
        .state
        .identity
        .seal(to.key, Payload::secure(&sealed.header, &sealed.ciphertext))
        .unwrap();
    to.node().state.received_on(packet, None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reaction_round_trip_removal_and_own_message() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "react to me").await;
    wait_row(&b, a.id, text_id).await;
    let texts_before = a.events_named("text_received").len();
    let answer = b
        .node()
        .reaction_set(a.id, text_id, false, 2)
        .await
        .unwrap();
    assert_eq!(answer["emoji"], 2);
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row["reactions"]["peer"] == 2),
        "A to show B's reaction",
    )
    .await;
    wait_until(
        || pending_count(&b, a.id) == 0,
        "B's pending to clear on the receipt",
    )
    .await;
    let at_b = page_row(&b, a.id, text_id).unwrap();
    assert_eq!(at_b["reactions"]["own"], 2);
    assert_eq!(at_b["reactions"]["own_waiting"], false);
    // The arrival rang nothing and moved nothing: only chat_extras_changed was emitted.
    assert!(
        a.events_named("chat_extras_changed")
            .iter()
            .any(|event| event["details"]["contact"] == b.id.to_string())
    );
    assert_eq!(
        a.events_named("text_received").len(),
        texts_before,
        "a reaction is not a message arrival"
    );
    // Removal (emoji 0) clears it on both sides.
    b.node()
        .reaction_set(a.id, text_id, false, 0)
        .await
        .unwrap();
    wait_until(|| pending_count(&b, a.id) == 0, "removal to confirm").await;
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row.get("reactions").is_none()),
        "A to drop the removed reaction",
    )
    .await;
    // A reaction to one's own delivered text reaches the other phone.
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row.get("confirmed_ms").is_some()),
        "A's text to be confirmed",
    )
    .await;
    a.node().reaction_set(b.id, text_id, true, 4).await.unwrap();
    wait_until(
        || page_row(&b, a.id, text_id).is_some_and(|row| row["reactions"]["peer"] == 4),
        "B to show A's reaction to its own text",
    )
    .await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reaction_errors_name_the_reason() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "errors").await;
    wait_row(&b, a.id, text_id).await;
    let err = |result: Result<Value>| result.unwrap_err().to_string();
    // Unknown peer (no saved version 3).
    forget_version(&b, a.id);
    assert!(
        err(b.node().reaction_set(a.id, text_id, false, 1).await).starts_with("reaction_old_app")
    );
    // Version 2 saved with a fresh proof is still old.
    b.node().state.groupmsg.raise_contact_version(a.id, 2);
    b.node().state.features_note_proof(a.id);
    assert!(
        err(b.node().reaction_set(a.id, text_id, false, 1).await).starts_with("reaction_old_app")
    );
    teach3(&b, a.id);
    // Emoji out of range and a message this phone does not hold.
    assert!(err(b.node().reaction_set(a.id, text_id, false, 7).await).starts_with("invalid emoji"));
    assert!(
        err(b.node().reaction_set(a.id, Uuid::new_v4(), false, 1).await)
            .starts_with("message_gone")
    );
    // An own text without a receipt yet cannot be reacted to.
    a.stop().await;
    let waiting = queue(&b, a.id, "not delivered yet").await;
    assert!(
        err(b.node().reaction_set(a.id, waiting, true, 1).await)
            .starts_with("reaction_not_delivered")
    );
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn latest_n_wins_and_a_late_older_change_cannot_undo_it() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "ordering").await;
    wait_row(&b, a.id, text_id).await;
    raw_reaction(&b, &a, Uuid::new_v4(), text_id, false, 1, 2).await;
    raw_reaction(&b, &a, Uuid::new_v4(), text_id, false, 3, 1).await;
    assert_eq!(page_row(&a, b.id, text_id).unwrap()["reactions"]["peer"], 1);
    raw_reaction(&b, &a, Uuid::new_v4(), text_id, false, 3, 3).await;
    assert_eq!(page_row(&a, b.id, text_id).unwrap()["reactions"]["peer"], 3);
    // A resend of the same change (new reaction id, same n) is taken again without change.
    raw_reaction(&b, &a, Uuid::new_v4(), text_id, false, 3, 3).await;
    assert_eq!(page_row(&a, b.id, text_id).unwrap()["reactions"]["peer"], 3);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sixty_first_reaction_in_an_hour_is_dropped_without_a_receipt() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "flood target").await;
    wait_row(&b, a.id, text_id).await;
    for n in 1..=60 {
        raw_reaction(&b, &a, Uuid::new_v4(), text_id, false, 1, n).await;
    }
    let admitted = page_row(&a, b.id, text_id).unwrap()["reactions"]["peer"].clone();
    raw_reaction(&b, &a, Uuid::new_v4(), text_id, false, 5, 61).await;
    assert_eq!(
        page_row(&a, b.id, text_id).unwrap()["reactions"]["peer"],
        admitted,
        "the 61st changed nothing"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_senders_reaction_is_dropped() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "blocked reaction").await;
    wait_row(&b, a.id, text_id).await;
    let blocked = a
        .node()
        .request(Request::ContactBlock { contact: b.id })
        .await;
    assert!(blocked.ok, "{:?}", blocked.error);
    raw_reaction(&b, &a, Uuid::new_v4(), text_id, false, 2, 1).await;
    // A blocked contact's rows do not read back at all; the extras store is the evidence.
    assert!(
        a.node()
            .state
            .chat_extras
            .reaction_of(
                chat_extras::ChatId::personal(b.id),
                chat_extras::TargetId::personal(text_id),
                b.id,
            )
            .is_none()
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn debounce_sends_only_the_latest_change() {
    let (mut a, mut b) = established_pair().await;
    set_debounce(&b, 120);
    let text_id = queue(&a, b.id, "debounce").await;
    wait_row(&b, a.id, text_id).await;
    b.node()
        .reaction_set(a.id, text_id, false, 1)
        .await
        .unwrap();
    b.node()
        .reaction_set(a.id, text_id, false, 6)
        .await
        .unwrap();
    // Wait for the arrival first: pending == 0 is also true before the debounce flushes.
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row["reactions"]["peer"] == 6),
        "the one flushed change to land",
    )
    .await;
    wait_until(
        || pending_count(&b, a.id) == 0,
        "the one flushed change to confirm",
    )
    .await;
    let row = b
        .node()
        .state
        .chat_extras
        .reaction_of(
            chat_extras::ChatId::personal(a.id),
            chat_extras::TargetId::personal(text_id),
            b.id,
        )
        .unwrap();
    // Review L1: the first counter value follows the unix seconds (never restarts at 1
    // after a reset), and a second change in the same second still beats it.
    let seconds = (outbox::now_ms().unwrap_or(0) / 1000) as u32;
    assert_eq!(row.emoji, 6, "one send, latest emoji");
    assert!(
        row.n >= seconds.saturating_sub(5) && row.n <= seconds + 5,
        "first n follows the seconds: {} (now {seconds})",
        row.n
    );
    assert_eq!(page_row(&a, b.id, text_id).unwrap()["reactions"]["peer"], 6);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unconfirmed_reaction_survives_a_restart_and_resends() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "restart resend").await;
    wait_row(&b, a.id, text_id).await;
    a.stop().await;
    b.node()
        .reaction_set(a.id, text_id, false, 2)
        .await
        .unwrap();
    wait_until(
        || pending_count(&b, a.id) == 1,
        "B to hold the unconfirmed reaction",
    )
    .await;
    assert_eq!(
        page_row(&b, a.id, text_id).unwrap()["reactions"]["own_waiting"],
        true
    );
    b.stop().await;
    group_messages::start_secure(&mut b, &[&a]).await;
    set_debounce(&b, 30);
    assert_eq!(pending_count(&b, a.id), 1, "the pending send was saved");
    group_messages::start_secure(&mut a, &[&b]).await;
    // A is back, but only the tick resends; the schedule alone would wait minutes.
    b.node().reactions_tick().await.unwrap();
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row["reactions"]["peer"] == 2),
        "A to apply the resent reaction after both restarts",
    )
    .await;
    wait_until(
        || pending_count(&b, a.id) == 0,
        "the receipt to clear the pending send",
    )
    .await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_limit_thirty_a_minute_postpones_the_rest() {
    let (mut a, mut b) = established_pair().await;
    set_debounce(&b, 10);
    let mut ids = Vec::new();
    for n in 0..31 {
        let id = queue(&a, b.id, &format!("flood {n}")).await;
        wait_row(&b, a.id, id).await;
        ids.push(id);
    }
    let applied = |peer: &Peer| {
        ids.iter()
            .filter(|id| {
                page_row(peer, b.id, **id).is_some_and(|row| row.get("reactions").is_some())
            })
            .count()
    };
    // The first thirty in batches of ten, each confirmed before the next. A chat keeps at most
    // 24 unconfirmed sends, so thirty-one at once would drop the oldest rows before they were
    // sent, and the one the limit holds back could be among them.
    for (batch, chunk) in ids[..30].chunks(10).enumerate() {
        for id in chunk {
            b.node().reaction_set(a.id, *id, false, 1).await.unwrap();
        }
        wait_until(
            || applied(&a) == (batch + 1) * 10 && pending_count(&b, a.id) == 0,
            "a batch of reactions to land and be confirmed",
        )
        .await;
    }
    // The 31st is over the limit: it is sealed by nobody and waits as pending at B.
    b.node()
        .reaction_set(a.id, ids[30], false, 1)
        .await
        .unwrap();
    wait_until(
        || pending_count(&b, a.id) == 1,
        "the 31st change to wait as pending",
    )
    .await;
    // Long enough for its first send to have gone, had the limit let it.
    sleep(Duration::from_millis(1_300)).await;
    assert_eq!(applied(&a), 30);
    assert_eq!(pending_count(&b, a.id), 1);
    // Once the minute's window is cleared in test time and the postponement has come due,
    // the tick sends the rest.
    b.node().state.reaction_out_times.lock().unwrap().clear();
    sleep(Duration::from_millis(1_200)).await;
    b.node().reactions_tick().await.unwrap();
    wait_until(|| applied(&a) == 31, "the postponed reaction to land").await;
    wait_until(|| pending_count(&b, a.id) == 0, "all confirmations to land").await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_the_chat_deletes_its_reactions() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "delete me").await;
    wait_row(&b, a.id, text_id).await;
    b.node()
        .reaction_set(a.id, text_id, false, 3)
        .await
        .unwrap();
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row["reactions"]["peer"] == 3),
        "the reaction to land",
    )
    .await;
    a.node().forget_personal_messages(b.id).unwrap();
    let data = a
        .node()
        .state
        .chat_extras
        .data(chat_extras::ChatId::personal(b.id));
    assert!(data.reactions.is_empty() && data.pending.is_empty() && data.links.is_empty());
    a.stop().await;
    b.stop().await;
}

/// Review M3: a resend must check the gate before sealing. With the proof gone (the peer may
/// have gone back to an older app), the pending row stays pending and nothing is sent; when
/// the proof returns, the same row goes out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reaction_resend_checks_the_gate_and_waits() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "gate me").await;
    wait_row(&b, a.id, text_id).await;
    a.stop().await;
    // B records the change; with A away the first send cannot land, so the row stays pending.
    b.node()
        .reaction_set(a.id, text_id, false, 2)
        .await
        .unwrap();
    wait_until(|| pending_count(&b, a.id) == 1, "the pending row to exist").await;
    sleep(Duration::from_millis(200)).await;
    // The proof goes stale at B: the gate closes.
    b.node().state.features.mark_proof(a.id, 0);
    group_messages::start_secure(&mut a, &[&b]).await;
    assert_eq!(
        b.node().reactions_tick().await.unwrap(),
        0,
        "nothing is sealed while the gate is closed"
    );
    sleep(Duration::from_millis(300)).await;
    assert!(
        page_row(&a, b.id, text_id).is_none_or(|row| row.get("reactions").is_none()),
        "A got nothing while the gate was closed"
    );
    assert_eq!(pending_count(&b, a.id), 1, "the row stayed pending");
    // The proof returns (a fresh probe or Features would do this in use): the resend goes out.
    b.node()
        .state
        .features
        .mark_proof(a.id, outbox::now_ms().unwrap_or(0));
    let mut sent = 0;
    for _ in 0..40 {
        sent = b.node().reactions_tick().await.unwrap();
        if sent > 0 {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(sent, 1, "the pending row went out once the gate reopened");
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row["reactions"]["peer"] == 2),
        "A to show the reaction",
    )
    .await;
    a.stop().await;
    b.stop().await;
}

/// Review L1: after the sender's extras file is reset, the next change still beats the
/// receiver's stored counter (n follows the unix seconds, never restarts at 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reaction_counter_survives_an_extras_reset() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "counter me").await;
    wait_row(&b, a.id, text_id).await;
    b.node()
        .reaction_set(a.id, text_id, false, 2)
        .await
        .unwrap();
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row["reactions"]["peer"] == 2),
        "A to show the first reaction",
    )
    .await;
    wait_until(
        || pending_count(&b, a.id) == 0,
        "the first change to confirm",
    )
    .await;
    // B's extras for this chat are wiped (a reset file): its own counter memory is gone.
    b.node()
        .state
        .chat_extras
        .forget_blocking(chat_extras::ChatId::personal(a.id))
        .unwrap();
    // A reset in use takes longer than a second; cross the second boundary so the new
    // seconds-based counter is strictly past the stored one.
    sleep(Duration::from_millis(1_100)).await;
    b.node()
        .reaction_set(a.id, text_id, false, 3)
        .await
        .unwrap();
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row["reactions"]["peer"] == 3),
        "A to show the post-reset reaction (its counter must beat the stored one)",
    )
    .await;
    a.stop().await;
    b.stop().await;
}

/// Review L1: confirmation follows what was kept. The same change again (equal n, equal
/// emoji) is confirmed; an equal n with a different emoji (a fork) is not, so the sender is
/// never told a change is shown that is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reaction_confirm_rule_for_duplicates_and_forks() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "fork me").await;
    wait_row(&b, a.id, text_id).await;
    let ignored_for = |id: Uuid| {
        b.events_named("ignored_receipt")
            .iter()
            .filter(|event| event["details"]["message_id"] == json!(id))
            .count()
    };
    // First delivery at n=5 applies (and confirms; the receipt reaches B, which has no pending
    // row for a raw id, so it shows as an ignored receipt at B).
    let first = Uuid::new_v4();
    raw_reaction(&b, &a, first, text_id, false, 2, 5).await;
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row["reactions"]["peer"] == 2),
        "A to show the raw reaction",
    )
    .await;
    wait_until(|| ignored_for(first) >= 1, "the first receipt back at B").await;
    // The same change again: confirmed again.
    let dupe = Uuid::new_v4();
    raw_reaction(&b, &a, dupe, text_id, false, 2, 5).await;
    wait_until(|| ignored_for(dupe) >= 1, "the duplicate to be confirmed").await;
    // A fork: same n, different emoji. Not applied, and NOT confirmed.
    let fork = Uuid::new_v4();
    raw_reaction(&b, &a, fork, text_id, false, 3, 5).await;
    sleep(Duration::from_millis(400)).await;
    assert_eq!(ignored_for(fork), 0, "the fork was not confirmed");
    assert_eq!(
        page_row(&a, b.id, text_id).unwrap()["reactions"]["peer"],
        2,
        "the kept reaction is unchanged"
    );
    a.stop().await;
    b.stop().await;
}

/// One's own change shows at once as waiting, before the two seconds of rest are over; one that
/// is then dropped because the gate closed goes back, and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn own_change_shows_at_once_and_a_dropped_one_is_announced() {
    let (mut a, mut b) = established_pair().await;
    let text_id = queue(&a, b.id, "react to me").await;
    wait_until(
        || page_row(&a, b.id, text_id).is_some_and(|row| row.get("confirmed_ms").is_some()),
        "A's text to be confirmed",
    )
    .await;
    // With B gone nothing proves the version again once the gate is closed below.
    b.stop().await;
    set_debounce(&a, 400);
    a.node().reaction_set(b.id, text_id, true, 4).await.unwrap();
    let row = page_row(&a, b.id, text_id).unwrap();
    assert_eq!(
        (&row["reactions"]["own"], &row["reactions"]["own_waiting"]),
        (&json!(4), &json!(true)),
        "shown at once"
    );
    // The gate closes before the rest is over.
    a.node().state.groupmsg.set_contact_version(b.id, 2);
    wait_until(
        || {
            a.events_named("chat_extras_changed")
                .iter()
                .any(|event| event["details"]["reaction_dropped"] == true)
        },
        "the drop to be announced",
    )
    .await;
    assert!(
        page_row(&a, b.id, text_id)
            .unwrap()
            .get("reactions")
            .is_none(),
        "back as it was"
    );
    a.stop().await;
}

/// E-117: over the internet only (no local route, no shared group, no group support bit),
/// `Features` teaches both sides version 3 and reactions arrive and confirm over the
/// simulated relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internet_only_features_and_reactions_arrive() {
    use crate::internet::service::chat_relay::{Mock, settings};
    use crate::node::tests::internet_chat::{now, services_at};

    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_custom(vec![b.key], vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    set_debounce(&a, 30);
    set_debounce(&b, 30);

    let relays = [Mock::new().await];
    let (mut sa, mut sb) = services_at(&a, &b, &relays, now, 2);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();

    // Exchange hellos over the internet first so texts seal on the forward-secrecy session.
    wait_until(
        || {
            a.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
                && b.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
        },
        "hellos over internet",
    )
    .await;

    // Establish forward-secrecy sessions over the internet only (one text each way).
    let text_ab = queue(&a, b.id, "hello over internet").await;
    wait_row(&b, a.id, text_ab).await;
    wait_until(
        || page_row(&a, b.id, text_ab).is_some_and(|row| row.get("confirmed_ms").is_some()),
        "A's text to confirm over internet",
    )
    .await;
    let text_ba = queue(&b, a.id, "hi back over internet").await;
    wait_row(&a, b.id, text_ba).await;
    wait_until(
        || page_row(&b, a.id, text_ba).is_some_and(|row| row.get("confirmed_ms").is_some()),
        "B's text to confirm over internet",
    )
    .await;

    // Both sides learn version 3 via `Features` over the simulated relay.
    let learned = timeout(Duration::from_secs(12), async {
        while !a.node().state.peer_takes_new_forms(b.id)
            || !b.node().state.peer_takes_new_forms(a.id)
        {
            let _ = a.node().features_tick().await;
            let _ = b.node().features_tick().await;
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        learned.is_ok(),
        "both peers should learn version 3 over internet (a={}, b={})",
        a.node().state.peer_version(b.id),
        b.node().state.peer_version(a.id)
    );

    // B reacts to A's text over the internet only; A shows it and B's pending row confirms.
    b.node()
        .reaction_set(a.id, text_ab, false, 2)
        .await
        .unwrap();
    wait_until(
        || page_row(&a, b.id, text_ab).is_some_and(|row| row["reactions"]["peer"] == 2),
        "A to show B's reaction over internet",
    )
    .await;
    wait_until(
        || pending_count(&b, a.id) == 0,
        "B's reaction to confirm over internet",
    )
    .await;

    // Removal (emoji 0) also travels and confirms over the internet.
    b.node()
        .reaction_set(a.id, text_ab, false, 0)
        .await
        .unwrap();
    wait_until(
        || page_row(&a, b.id, text_ab).is_some_and(|row| row.get("reactions").is_none()),
        "A to clear B's removed reaction over internet",
    )
    .await;
    wait_until(
        || pending_count(&b, a.id) == 0,
        "B's reaction removal to confirm over internet",
    )
    .await;

    sa.stop().await;
    sb.stop().await;
    a.stop().await;
    b.stop().await;
}

/// E-117: no reaction or `Features` leaves over the internet after blocking the contact or
/// with internet chat turned off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internet_direct_sends_stop_after_block_or_internet_off() {
    use crate::internet::service::chat_relay::{Mock, settings};
    use crate::node::tests::internet_chat::{now, services_at};

    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_custom(vec![b.key], vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    set_debounce(&a, 30);
    set_debounce(&b, 30);

    let relays = [Mock::new().await];
    let (mut sa, mut sb) = services_at(&a, &b, &relays, now, 2);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();

    wait_until(
        || {
            a.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
                && b.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
        },
        "hellos over internet",
    )
    .await;

    let text_ab = queue(&a, b.id, "setup").await;
    wait_row(&b, a.id, text_ab).await;
    wait_until(
        || page_row(&a, b.id, text_ab).is_some_and(|row| row.get("confirmed_ms").is_some()),
        "setup text confirmed",
    )
    .await;
    let text_ba = queue(&b, a.id, "setup back").await;
    wait_row(&a, b.id, text_ba).await;
    wait_until(
        || page_row(&b, a.id, text_ba).is_some_and(|row| row.get("confirmed_ms").is_some()),
        "setup back confirmed",
    )
    .await;
    teach3(&a, b.id);
    teach3(&b, a.id);

    // 1. Internet chat off: neither Features nor a reaction queues or leaves.
    sa.stop().await;
    let events_off = relays[0].events.lock().unwrap().len();
    forget_version(&a, b.id);
    a.node().state.features.mark_answered(b.id);
    assert_eq!(a.node().features_tick().await.unwrap(), 0);
    teach3(&a, b.id);
    a.node().reaction_set(b.id, text_ab, true, 3).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    assert!(a.node().state.internet_sends(now()).is_empty());
    assert_eq!(
        relays[0].events.lock().unwrap().len(),
        events_off,
        "nothing written to relay while internet chat is off"
    );

    // 2. Direct guard rejects after internet off and after block; group summary guard stays intact.
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    let dummy = a
        .node()
        .state
        .identity
        .seal(
            b.key,
            Payload::Text {
                reply: None,
                text: "x".into(),
            },
        )
        .unwrap();
    let direct_send = crate::node::internet::InternetSend {
        packet: dummy.clone(),
        group: None,
        request: None,
        expires: now().saturating_add(60),
    };
    let fake_summary = crate::node::internet::InternetSend {
        packet: dummy,
        group: Some(b.id),
        request: None,
        expires: now().saturating_add(60),
    };
    assert!(
        a.node().state.internet_send_due(&direct_send),
        "direct send is due while contact is pinned, unblocked and internet chat is active"
    );
    assert!(
        !a.node().state.internet_send_due(&fake_summary),
        "group summary guard still rejects a non-group id"
    );

    let blocked = a
        .node()
        .request(Request::ContactBlock { contact: b.id })
        .await;
    assert!(blocked.ok, "{:?}", blocked.error);
    assert!(
        !a.node().state.internet_send_due(&direct_send),
        "direct send guard rejects after block"
    );
    let events_blocked = relays[0].events.lock().unwrap().len();
    assert_eq!(a.node().features_tick().await.unwrap(), 0);
    assert_eq!(a.node().reactions_tick().await.unwrap(), 0);
    sa.sync().await.unwrap();
    assert_eq!(
        relays[0].events.lock().unwrap().len(),
        events_blocked,
        "blocked contact gets no Features or reaction over the relay"
    );

    // Unblock, then turn internet chat off: direct guard rejects again.
    let unblocked = a
        .node()
        .request(Request::ContactUnblock { contact: b.id })
        .await;
    assert!(unblocked.ok, "{:?}", unblocked.error);
    assert!(a.node().state.internet_send_due(&direct_send));
    sa.stop().await;
    assert!(
        !a.node().state.internet_send_due(&direct_send),
        "direct send guard rejects when internet chat is off"
    );

    sb.stop().await;
    a.stop().await;
    b.stop().await;
}
