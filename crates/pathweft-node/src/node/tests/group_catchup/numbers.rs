//! D-43/D-50: number reports are not message recovery.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use pathweft_core::NumberProof;

async fn wait_until_for(what: &str, peer: &Peer, limit: Duration, mut done: impl FnMut() -> bool) {
    timeout(limit, async {
        while !done() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never saw {what}: {}", peer.name, peer.node().status()));
}

/// Forgetting a group refuses after ~200 ms if another operation transiently holds the group lock
/// (by design, e.g. under heavy disk writing). Retry that expected transient refusal cleanly while
/// still failing immediately on any other error (E-124).
async fn forget_group(peer: &Peer, group: NodeId) {
    const BUSY: &str = "an operation on this group is running; ask again when it has finished";
    timeout(Duration::from_secs(10), async {
        loop {
            let response = peer.node().request(Request::GroupForget { group }).await;
            if response.ok {
                return;
            }
            if response.error.as_deref() == Some(BUSY) {
                sleep(Duration::from_millis(25)).await;
                continue;
            }
            panic!(
                "{} GroupForget failed unexpectedly: {:?}",
                peer.name, response.error
            );
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{} GroupForget stayed busy for 10s: {}",
            peer.name,
            peer.node().status()
        )
    });
}

fn prepare(peers: &[&Peer]) {
    speed_up(peers);
    for peer in peers {
        let state = &peer.node().state;
        state.catchup_set_answer_wait_test(Duration::from_secs(45));
        state.catchup_set_lane_timing_test(Duration::ZERO, Duration::ZERO);
    }
}

fn requests(peer: &Peer, group: NodeId) -> Vec<Uuid> {
    peer.node()
        .state
        .catchup_sent_payloads()
        .into_iter()
        .filter_map(|frame| match frame {
            Payload::GroupMsgHave(GroupMsgHave::Number { id, group_id }) if group_id == group => {
                Some(id)
            }
            _ => None,
        })
        .collect()
}

async fn rejoin(admin: &Peer, returning: &Peer, group: NodeId) {
    let state = &returning.node().state;
    state.quiet_catchup_for_test();
    request(
        admin,
        Request::GroupRemove {
            group,
            member: returning.id,
        },
    )
    .await;
    request(
        admin,
        Request::GroupAdd {
            group,
            contact: returning.id,
            label: String::new(),
        },
    )
    .await;
    import(admin, returning, group).await;
    assert!(state.groups.unchecked_rejoin(group, returning.id).is_some());
    state.catchup_clear_sent_payloads();
}

async fn import(admin: &Peer, returning: &Peer, group: NodeId) {
    for events in log_events(admin, group).await.chunks(3) {
        request(
            returning,
            Request::GroupIngest {
                group,
                contact: admin.id,
                events: events.to_vec(),
            },
        )
        .await;
    }
    wait_same_log(returning, admin, group).await;
}

fn text(group: NodeId) -> Request {
    Request::GroupMessageSend {
        group,
        text: "after".into(),
        lifetime_ms: None,
        hops: None,
    }
}

async fn waiting(peer: &Peer, group: NodeId, in_flight: bool) {
    for command in [
        text(group),
        Request::GroupMessageRetract {
            group,
            target: hex::encode([1; 32]),
            lifetime_ms: None,
            hops: None,
        },
    ] {
        let response = timeout(Duration::from_millis(50), peer.node().request(command)).await;
        if in_flight {
            assert!(response.is_err(), "a live check should hold the send");
            continue;
        }
        let response = response.unwrap();
        assert_eq!(
            response.error.as_deref(),
            Some(crate::groups::admission::NUMBER_WAIT)
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn readmission_starts_without_send_and_first_send_waits_for_the_saved_answer() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    assert_eq!(request(&b, text(group)).await["seq"], 1);
    assert!(requests(&b, group).is_empty());
    a.node().state.catchup_hold_replies_test(true);
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    import(&a, &b, group).await;
    wait_until("automatic number request", &b, || {
        !requests(&b, group).is_empty()
    })
    .await;
    assert_eq!(
        request(&b, Request::GroupReach { group }).await["checking_numbers"],
        true
    );
    let send = request(&b, text(group));
    tokio::pin!(send);
    assert!(
        timeout(Duration::from_millis(100), &mut send)
            .await
            .is_err()
    );
    a.node().state.catchup_hold_replies_test(false);
    // The collection has a real 45 s deadline. No manual expiry here.
    assert_eq!(
        timeout(Duration::from_secs(5), send).await.unwrap()["seq"],
        2
    );
}

/// Android serializes JNI calls behind one bridge, so no host call may hold it for the
/// collection: the built-in chat is told to wait and poll, another app is refused at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_callers_never_wait_for_a_live_number_check() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    assert_eq!(request(&b, text(group)).await["seq"], 1);
    a.node().state.catchup_hold_replies_test(true);
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    import(&a, &b, group).await;
    wait_until("automatic number request", &b, || {
        !requests(&b, group).is_empty()
    })
    .await;
    let channel: AppChannel = "test.groups".parse().unwrap();
    let post = || AppOperation::GroupSend {
        group,
        text: "from a host".into(),
        lifetime_ms: None,
        hops: None,
    };
    let app = timeout(
        Duration::from_secs(2),
        b.node()
            .request_for_app_grant(channel.clone(), &[], true, post()),
    )
    .await
    .expect("another app must not wait for the check");
    assert_eq!(
        app.error.as_deref(),
        Some(crate::groups::admission::NUMBER_WAIT)
    );
    let own = timeout(
        Duration::from_secs(2),
        b.node()
            .request_for_own_chat(channel.clone(), &[], true, post()),
    )
    .await
    .expect("the built-in chat must not wait for the check");
    assert!(own.ok, "{:?}", own.error);
    let result = own.result.unwrap();
    assert_eq!(result["queued"], false);
    assert_eq!(result["deferred"], "checking_numbers");
    assert!(messages(&b, group).await.len() <= 1);
    a.node().state.catchup_hold_replies_test(false);
    timeout(Duration::from_secs(5), async {
        while request(&b, Request::GroupReach { group })
            .await
            .get("checking_numbers")
            .is_some()
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let sent = b
        .node()
        .request_for_own_chat(channel, &[], true, post())
        .await;
    let result = sent.result.unwrap();
    assert_eq!(result["queued"], true);
    assert_eq!(result["seq"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_store_still_waits_for_a_silent_supplier() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    let group = group_of(&a, &[&b, &c]).await;
    prepare(&[&a, &b, &c]);
    assert_eq!(request(&b, text(group)).await["seq"], 1);
    for peer in [&a, &c] {
        peer.node().state.catchup_hold_replies_test(true);
    }
    rejoin(&a, &b, group).await;
    wait_same_log(&c, &a, group).await;
    let state = &b.node().state;
    state.resume_catchup_for_test();
    wait_until("both dispatched", &b, || requests(&b, group).len() == 2).await;
    a.node().state.catchup_hold_replies_test(false);
    wait_until("one answer", &b, || {
        state.number_report_test(group).is_some()
    })
    .await;
    let send = request(&b, text(group));
    tokio::pin!(send);
    assert!(
        timeout(Duration::from_millis(300), &mut send)
            .await
            .is_err()
    );
    // Losing the silent member's route cannot turn silence into an answer.
    request(&b, Request::ContactBlock { contact: c.id }).await;
    assert!(
        timeout(Duration::from_millis(300), &mut send)
            .await
            .is_err()
    );
    state.expire_numbers_test(group);
    assert_eq!(
        timeout(Duration::from_secs(5), send).await.unwrap()["seq"],
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn witnessed_forget_note_allows_early_completion_without_the_store() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    assert_eq!(request(&b, text(group)).await["seq"], 1);
    forget_group(&b, group).await;
    rejoin(&a, &b, group).await;
    b.node().state.resume_catchup_for_test();
    assert_eq!(
        timeout(Duration::from_secs(5), request(&b, text(group)))
            .await
            .unwrap()["seq"],
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_reservation_or_forget_note_keeps_the_full_recovery_window() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    forget_group(&b, group).await;
    rejoin(&a, &b, group).await;
    let state = &b.node().state;
    assert!(state.groups.admission.message_note(group).is_none());
    state.resume_catchup_for_test();
    wait_until("only peer answered empty", &b, || {
        state.number_report_test(group) == Some(0)
    })
    .await;
    let send = request(&b, text(group));
    tokio::pin!(send);
    assert!(
        timeout(Duration::from_millis(300), &mut send)
            .await
            .is_err()
    );
    state.expire_numbers_test(group);
    assert_eq!(
        timeout(Duration::from_secs(5), send).await.unwrap()["seq"],
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_resumes_an_owed_check_without_a_send() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    // A matching pair of files after restart might be an old snapshot.
    assert_eq!(request(&b, text(group)).await["seq"], 1);
    rejoin(&a, &b, group).await;
    b.stop().await;
    start(&mut b, &[&a]).await;
    prepare(&[&a, &b]);
    wait_until("number request on restart", &b, || {
        !requests(&b, group).is_empty()
    })
    .await;
    wait_until("reply after restart", &b, || {
        b.node().state.number_report_test(group).is_some()
    })
    .await;
    waiting(&b, group, true).await;
    b.node().state.expire_numbers_test(group);
    assert_eq!(request(&b, text(group)).await["seq"], 2);
}

async fn finish(peer: &Peer, group: NodeId, floor: u64) {
    let state = &peer.node().state;
    wait_until("verified number", peer, || {
        state.number_report_test(group) == Some(floor)
    })
    .await;
    waiting(peer, group, true).await;
    state.expire_numbers_test(group);
    wait_until("durable number check", peer, || {
        state.groups.unchecked_rejoin(group, peer.id).is_none()
    })
    .await;
}

fn note(peer: &Peer, group: NodeId) -> Option<Value> {
    let data: Value = serde_json::from_slice(
        &std::fs::read(peer.dir.0.join("control.sock.groupstate.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(data["version"], storage::version::ADMISSION);
    data["message_notes"]
        .as_array()?
        .iter()
        .find(|row| row["group"] == json!(group))
        .cloned()
}

async fn keep_old_proof(author: &Peer, supplier: &Peer, group: NodeId, seq: u64) {
    let state = &author.node().state;
    let own = state
        .groups
        .message_own_items_after(Arc::clone(&state.identity), group, 0)
        .await
        .unwrap();
    let old = GroupMessage::decode(&own[0].wire, *group.as_bytes()).unwrap();
    let message = GroupMessage::sign(
        &state.identity,
        *group.as_bytes(),
        seq,
        &[],
        &old.signed().header().log_tips,
        [9; 16],
        "old",
    )
    .unwrap();
    let other = &supplier.node().state;
    other
        .groups
        .message_seed_catchup_test(
            Arc::clone(&other.identity),
            group,
            vec![SyncInput::Message(message.wire().to_vec())],
        )
        .await
        .unwrap();
    assert!(
        other
            .groups
            .message_catchup_number(Arc::clone(&other.identity), group, author.id)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_later_high_report_beats_empty_and_survives_restart_before_and_after_reservation() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    let group = group_of(&a, &[&b, &c]).await;
    prepare(&[&a, &b, &c]);
    for peer in [&a, &b, &c] {
        peer.node().state.catchup_block_walks_for_test(true);
    }
    // First admission is never gated. Save locally without live delivery.
    seed_messages(&b, group, &["before".into()]).await;
    assert!(requests(&b, group).is_empty());
    keep_old_proof(&b, &a, group, 91).await;
    forget_group(&b, group).await;
    a.node().state.catchup_hold_replies_test(true);
    rejoin(&a, &b, group).await;
    wait_same_log(&c, &a, group).await;
    let state = &b.node().state;
    state.resume_catchup_for_test();
    wait_until("empty answer from C and both requests", &b, || {
        state.number_report_test(group) == Some(0) && requests(&b, group).len() == 2
    })
    .await;
    waiting(&b, group, true).await;
    assert!(messages(&b, group).await.is_empty());
    assert!(note(&b, group).unwrap().get("number_check").is_none());
    a.node().state.catchup_hold_replies_test(false);
    finish(&b, group, 91).await;
    let saved = note(&b, group).unwrap();
    assert_eq!(saved["last_seq"], 1);
    assert_eq!(saved["number_check"]["report_floor"], 91);
    assert!(messages(&b, group).await.is_empty());
    b.stop().await;
    start(&mut b, &[&a, &c]).await;
    let state = &b.node().state;
    let error = state
        .groups
        .interrupt_after_number_test(Arc::clone(&state.identity), group)
        .await
        .expect_err("injected crash");
    assert_eq!(error.to_string(), "injected crash after seq");
    assert!(messages(&b, group).await.is_empty());
    b.stop().await;
    start(&mut b, &[&a, &c]).await;
    assert_eq!(request(&b, text(group)).await["seq"], 93);
    assert!(requests(&b, group).is_empty());
    forget_group(&b, group).await;
    let forgotten = note(&b, group).unwrap();
    assert_eq!(forgotten["last_seq"], 93);
    assert!(forgotten.get("number_check").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forgetting_and_importing_identical_history_discards_the_open_round() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    a.node().state.catchup_hold_replies_test(true);
    rejoin(&a, &b, group).await;
    let state = &b.node().state;
    state.catchup_block_walks_for_test(true);
    let old = state.groups.unchecked_rejoin(group, b.id).unwrap();
    state.resume_catchup_for_test();
    wait_until("initial request", &b, || !requests(&b, group).is_empty()).await;
    let stale = requests(&b, group)[0];
    state.quiet_catchup_for_test();
    forget_group(&b, group).await;
    import(&a, &b, group).await;
    assert!(
        state
            .groups
            .complete_number_check(group, b.id, old, 88)
            .await
            .is_err()
    );
    state.catchup_set_answer_wait_test(Duration::from_secs(1));
    state.resume_catchup_for_test();
    wait_until("fresh request after re-import", &b, || {
        requests(&b, group).len() == 2
    })
    .await;
    reply(&a, &b, group, stale, None).await;
    assert_eq!(state.number_report_test(group), None);
    waiting(&b, group, true).await;
    a.node().state.catchup_hold_replies_test(false);
    // Exercise the worker's actual deadline, without expiring the round by hand.
    wait_until("new marker after deadline", &b, || {
        state.groups.unchecked_rejoin(group, b.id).is_none()
    })
    .await;
    assert_eq!(note(&b, group).unwrap()["number_check"]["report_floor"], 0);
    assert_eq!(request(&b, text(group)).await["seq"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_only_peer_needs_a_live_scope_before_it_can_answer() {
    let mut t = super::super::scoped_group::trio(true).await;
    let group = t.group;
    t.b.stop().await;
    t.c.stop().await;
    start_with_sessions(&mut t.b, &[&t.a], true, true).await;
    start_with_sessions(&mut t.c, &[&t.a], true, true).await;
    prepare(&[&t.b, &t.c]);
    rejoin(&t.a, &t.c, group).await;
    import(&t.a, &t.b, group).await;
    // There are no configured contact routes to A and B is group-only.
    request(&t.c, Request::ContactBlock { contact: t.b.id }).await;
    assert!(!route(&t.c, &t.b, group).await.ok);
    t.c.node().state.resume_catchup_for_test();
    waiting(&t.c, group, false).await;
    assert!(requests(&t.c, group).is_empty());
    request(&t.c, Request::ContactUnblock { contact: t.b.id }).await;
    assert!(route(&t.b, &t.c, group).await.ok);
    assert!(route(&t.c, &t.b, group).await.ok);
    finish(&t.c, group, 0).await;
    assert_eq!(requests(&t.c, group).len(), 1);
    assert_eq!(request(&t.c, text(group)).await["seq"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn empty_secure_report_without_a_note_releases_a_walk_then_only_this_admission() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    // E-124: give the walk-resume check headroom under heavy disk writing while keeping the
    // wait strictly below the 60 s answer deadline so real hangs and missed deadlines still fail.
    for peer in [&a, &b] {
        peer.node()
            .state
            .catchup_set_answer_wait_test(Duration::from_secs(60));
    }
    a.node().state.catchup_hold_replies_test(true);
    rejoin(&a, &b, group).await;
    let state = &b.node().state;
    state.resume_catchup_for_test();
    wait_until("a waiting walk alongside its number request", &b, || {
        state.catchup_has_walk(group) && requests(&b, group).len() == 1
    })
    .await;
    assert_eq!(state.catchup_awaiting_id_test(group), None);
    waiting(&b, group, true).await;
    a.node().state.catchup_hold_replies_test(false);
    wait_until_for(
        "walk resumed before the deadline",
        &b,
        Duration::from_secs(35),
        || {
            state.catchup_stats().have_pages_received > 0
                && state.number_report_test(group) == Some(0)
        },
    )
    .await;
    finish(&b, group, 0).await;
    let first = note(&b, group).unwrap();
    assert_eq!(first["last_seq"], 0);
    assert_eq!(first["number_check"]["report_floor"], 0);
    b.stop().await;
    start_secure(&mut b, &[&a]).await;
    prepare(&[&a, &b]);
    assert_eq!(request(&b, text(group)).await["seq"], 1);
    rejoin(&a, &b, group).await;
    waiting(&b, group, true).await;
    forget_group(&b, group).await;
    assert!(note(&b, group).unwrap().get("number_check").is_none());
}

async fn reply(from: &Peer, to: &Peer, group: NodeId, id: Uuid, proof: Option<NumberProof>) {
    let payload = Payload::GroupMsgHave(GroupMsgHave::NumberReply {
        id,
        group_id: group,
        proof: Required(proof),
    });
    let mut packet = from.node().state.identity.seal(to.key, payload).unwrap();
    packet.remaining_hops = 0;
    let link = proved_link(group, from.id, from.key, 211);
    to.node()
        .state
        .received_on(packet, Some(&link))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lone_peer_cannot_unlock_with_invalid_unbound_or_late_reports() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    a.node().state.catchup_hold_replies_test(true);
    rejoin(&a, &b, group).await;
    let state = &b.node().state;
    state.catchup_block_walks_for_test(true);
    state.resume_catchup_for_test();
    let sign = |by: &Peer, group: NodeId, seq| {
        Retract::sign(
            &by.node().state.identity,
            *group.as_bytes(),
            seq,
            &[],
            &[[3; 8]],
            [4; 32],
        )
        .unwrap()
        .wire()
        .to_vec()
    };
    let valid = sign(&b, group, 55);
    let mut bad_signature = valid.clone();
    *bad_signature.last_mut().unwrap() ^= 1;
    // Wrong group and header kind are rejected by the core codec before seal.
    for proof in [
        NumberProof::Retract {
            wire: URL_SAFE_NO_PAD.encode(sign(&b, a.id, 61)),
        },
        NumberProof::Stub {
            wire: URL_SAFE_NO_PAD.encode(&valid),
        },
    ] {
        assert!(
            GroupMsgHave::NumberReply {
                id: Uuid::new_v4(),
                group_id: group,
                proof: Required(Some(proof)),
            }
            .validate()
            .is_err()
        );
    }
    for (i, bytes) in [
        bad_signature,
        sign(&a, group, 60),
        sign(&b, group, u64::MAX),
    ]
    .into_iter()
    .enumerate()
    {
        if i > 0 {
            state.catchup_reset_test(group);
        }
        wait_until("fresh number request", &b, || requests(&b, group).len() > i).await;
        let id = requests(&b, group)[i];
        reply(&a, &b, group, Uuid::new_v4(), None).await;
        let wire = URL_SAFE_NO_PAD.encode(bytes);
        let proof = NumberProof::Retract { wire };
        reply(&a, &b, group, id, Some(proof)).await;
        assert_eq!(state.number_report_test(group), None);
        assert_eq!(state.catchup_stats().malformed, 1);
    }
    let stale = *requests(&b, group).last().unwrap();
    state.expire_numbers_test(group);
    reply(&a, &b, group, stale, None).await;
    waiting(&b, group, false).await;
    assert_eq!(state.number_report_test(group), None);
    wait_until("new collection after failed cooldown", &b, || {
        requests(&b, group).len() == 4
    })
    .await;
    let id = requests(&b, group)[3];
    reply(
        &a,
        &b,
        group,
        id,
        Some(NumberProof::Retract {
            wire: URL_SAFE_NO_PAD.encode(valid),
        }),
    )
    .await;
    finish(&b, group, 55).await;
    assert_eq!(request(&b, text(group)).await["seq"], 56);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pinned_member_blocking_the_requester_answers_empty_despite_holding_proof() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    seed_messages(&b, group, &["before".into()]).await;
    keep_old_proof(&b, &a, group, 80).await;
    rejoin(&a, &b, group).await;
    request(&a, Request::ContactBlock { contact: b.id }).await;
    b.node().state.resume_catchup_for_test();
    finish(&b, group, 0).await;
    assert_eq!(request(&b, text(group)).await["seq"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_outbox_seeds_only_the_local_note_and_repairs_the_interrupted_send() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    let ids = seed_messages(&b, group, &["forgotten".into(), "orphan".into()]).await;
    b.node()
        .state
        .groups
        .admission
        .note_message_number(group, 1)
        .unwrap();
    keep_old_proof(&b, &a, group, 97).await;
    rejoin(&a, &b, group).await;
    b.node().state.resume_catchup_for_test();
    finish(&b, group, 97).await;
    b.stop().await;
    start(&mut b, &[&a]).await;
    assert_eq!(request(&b, text(group)).await["seq"], 98);
    let rows = outbox(&b, group).await;
    let records = rows["records"].as_array().unwrap();
    assert_eq!(records.len(), 2, "{rows}");
    assert!(
        records
            .iter()
            .any(|row| row["message_id"] == hex::encode(ids[1]))
    );
    assert!(
        !records
            .iter()
            .any(|row| row["message_id"] == hex::encode(ids[0]))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn desktop_send_finishes_early_after_the_last_answer() {
    use crate::node::tests::group_status::{
        posts::post,
        reads::{grant, read},
    };

    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    b.start_direct_with(&[&a], false, true).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    let (_, pass) = grant(&b, "test.groups", a.id).await;
    let first = read(&b, post(&pass, group, "before")).await;
    assert_eq!(first["seq"], 1);
    a.node().state.catchup_hold_replies_test(true);
    rejoin(&a, &b, group).await;
    let state = &b.node().state;
    state.resume_catchup_for_test();
    wait_until("number request", &b, || !requests(&b, group).is_empty()).await;

    let send = read(&b, post(&pass, group, "after"));
    tokio::pin!(send);
    assert!(
        timeout(Duration::from_millis(100), &mut send)
            .await
            .is_err()
    );
    a.node().state.catchup_hold_replies_test(false);
    let sent = timeout(Duration::from_secs(5), send).await.unwrap();
    assert_eq!(sent["queued"], true);
    assert_eq!(sent["seq"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn desktop_number_wait_holds_send_and_retract_until_saved() {
    use crate::node::tests::group_status::{
        posts::{post, retract},
        reads::{grant, read},
    };

    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    b.start_direct_with(&[&a], false, true).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    let (_, pass) = grant(&b, "test.groups", a.id).await;
    let first = read(&b, post(&pass, group, "before")).await;
    assert_eq!(first["seq"], 1);
    // A signed report above this process's record requires the full window.
    keep_old_proof(&b, &a, group, 8).await;
    a.node().state.catchup_hold_replies_test(true);
    rejoin(&a, &b, group).await;
    let state = &b.node().state;
    state.resume_catchup_for_test();
    wait_until("number request", &b, || !requests(&b, group).is_empty()).await;

    let send = read(&b, post(&pass, group, "after"));
    let undo = read(&b, retract(&pass, group, first["msg_id"].as_str().unwrap()));
    tokio::pin!(send, undo);
    for call in [&mut send, &mut undo] {
        assert!(timeout(Duration::from_millis(100), call).await.is_err());
    }
    a.node().state.catchup_hold_replies_test(false);
    wait_until("number answer", &b, || {
        state.number_report_test(group) == Some(8)
    })
    .await;
    assert!(
        timeout(Duration::from_millis(200), &mut send)
            .await
            .is_err()
    );
    state.expire_numbers_test(group);
    let (sent, undone) = timeout(Duration::from_secs(5), async { tokio::join!(send, undo) })
        .await
        .unwrap();
    assert_eq!(sent["queued"], true);
    assert_eq!(undone["queued"], true);
    let mut seqs = [
        sent["seq"].as_u64().unwrap(),
        undone["seq"].as_u64().unwrap(),
    ];
    seqs.sort();
    assert_eq!(seqs, [9, 10]);
}

async fn paused_rejoin() -> (Peer, Peer, NodeId) {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    // No earlier commit, so even an immediate answer needs the full window.
    rejoin(&a, &b, group).await;
    (a, b, group)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn number_wait_follows_late_dispatch_deadline() {
    let (_a, b, group) = paused_rejoin().await;
    let state = &b.node().state;
    let window = Duration::from_secs(2);
    state.catchup_set_answer_wait_test(window);
    let send = request(&b, text(group));
    tokio::pin!(send);
    // Dispatch three seconds late. Even with the two-second save allowance,
    // a wait measured from the send would end a second before collection.
    assert!(timeout(Duration::from_secs(3), &mut send).await.is_err());
    assert!(requests(&b, group).is_empty());
    state.resume_catchup_for_test();
    assert_eq!(
        timeout(Duration::from_secs(5), send).await.unwrap()["seq"],
        1
    );
    assert!(!requests(&b, group).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn number_wait_caps_a_send_without_dispatch() {
    let (_a, b, group) = paused_rejoin().await;
    let state = &b.node().state;
    let cap = Duration::from_millis(500);
    state.catchup_set_number_wait_cap_test(cap);
    let began = tokio::time::Instant::now();
    let response = timeout(Duration::from_secs(2), b.node().request(text(group)))
        .await
        .unwrap();
    assert!(began.elapsed() >= cap);
    assert_eq!(
        response.error.as_deref(),
        Some(crate::groups::admission::NUMBER_WAIT)
    );
    assert!(requests(&b, group).is_empty());
    assert!(state.checking_numbers(group));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn number_wait_limits_save_time_after_late_dispatch() {
    let (_a, b, group) = paused_rejoin().await;
    let state = &b.node().state;
    let window = Duration::from_secs(2);
    state.catchup_set_answer_wait_test(window);
    let send = b.node().request(text(group));
    tokio::pin!(send);
    assert!(timeout(Duration::from_secs(1), &mut send).await.is_err());
    assert!(requests(&b, group).is_empty());
    let resumed = tokio::time::Instant::now();
    state.resume_catchup_for_test();
    wait_until("number answer", &b, || {
        state.number_report_test(group).is_some()
    })
    .await;
    // Keep the answer in memory. The waiter must notice the new deadline
    // and stop after its save allowance even though the check stays live.
    state.quiet_catchup_for_test();
    let response = timeout(Duration::from_secs(6), send).await.unwrap();
    assert!(resumed.elapsed() >= window + Duration::from_secs(2));
    assert_eq!(
        response.error.as_deref(),
        Some(crate::groups::admission::NUMBER_WAIT)
    );
    assert!(state.checking_numbers(group));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_early_save_keeps_the_send_locked() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    prepare(&[&a, &b]);
    assert_eq!(request(&b, text(group)).await["seq"], 1);
    rejoin(&a, &b, group).await;
    let file = b.dir.0.join("control.sock.groupstate.json");
    std::fs::rename(&file, file.with_extension("backup")).unwrap();
    std::fs::create_dir(&file).unwrap();
    let state = &b.node().state;
    state.resume_catchup_for_test();
    wait_until("failed early save", &b, || {
        state.number_report_test(group).is_some() && !state.checking_numbers(group)
    })
    .await;
    assert!(state.groups.unchecked_rejoin(group, b.id).is_some());
    waiting(&b, group, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dispatched_retries_and_late_higher_answers_prevent_early_save() {
    let (a, b, group) = paused_rejoin().await;
    b.node().state.check_number_transitions_test(group, a.id);
}
