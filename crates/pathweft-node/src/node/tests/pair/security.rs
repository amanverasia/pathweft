//! E-121 security-review regression tests (H1-H7, M1-M8 and D1-D5 gaps).
use super::*;
use pathweft_core::pair::request_tag;

async fn make_finishing_full(
    b: &Peer,
    a_id: &Identity,
    slot: &str,
    seed: u8,
) -> (
    NearbyInvite,
    PairConfirm,
    LinkContext,
    mpsc::Receiver<Queued>,
    [u8; 32],
) {
    let qr = pair(
        b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, slot, seed, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let confirm = open_confirm(a_id, &reply);
    assert_eq!(status(b).await["finishing"].as_array().unwrap().len(), 1);
    (invite, confirm, ctx, rx, binding)
}

pub(super) async fn make_finishing_entry(b: &Peer, a_id: &Identity, slot: &str, seed: u8) {
    let qr = pair(
        b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, slot, seed, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let confirm = open_confirm(a_id, &reply);
    assert!(confirm.b_desc.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_forget_and_block_delete_pair_records_first() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("H1_FORGET_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let _invite = make_finishing(&b, &a_id, "h1-ble1", 31).await;
    assert_eq!(status(&b).await["finishing"].as_array().unwrap().len(), 1);
    let response = b
        .node()
        .request(Request::ContactForget { contact: a_id.id() })
        .await;
    assert!(response.ok, "forget failed: {:?}", response.error);
    let st = status(&b).await;
    assert!(st["finishing"].as_array().unwrap().is_empty());
    // Restart: nothing resurfaces and no contact is re-added.
    b.stop().await;
    start_synthetic_b(&mut b, Vec::new()).await;
    assert_eq!(b.node().state.contact(&a_id.id()), None);
    assert!(status(&b).await["finishing"].as_array().unwrap().is_empty());
    b.stop().await;

    // M3: the block is saved FIRST; a cleanup failure is reported and the block remains.
    // A restart between block save and cleanup must not pin the blocked person from the
    // leftover pair record.
    let a2 = Identity::generate().unwrap();
    let mut b2 = Peer::new("H1_BLOCK_B");
    start_synthetic_b(&mut b2, vec![a2.public_key()]).await;
    let _invite = make_finishing(&b2, &a2, "h1-ble2", 32).await;
    crate::node::pair::fail_next_write(&pair_file(&b2, ".pair-finishing.json"));
    let failed = b2
        .node()
        .request(Request::ContactBlock { contact: a2.id() })
        .await;
    assert!(!failed.ok, "cleanup failure must still be reported");
    let blocks = pair(&b2, Request::ContactBlocks).await;
    assert!(
        blocks["blocked"]
            .as_array()
            .unwrap()
            .contains(&json!(a2.id()))
    );
    // Blocked/forgotten keys are omitted from pair_status even while the leftover file exists on
    // disk, and startup sweep removes the leftover file on restart.
    assert!(
        status(&b2).await["finishing"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(pair_file(&b2, ".pair-finishing.json").exists());
    b2.stop().await;
    start_synthetic_b(&mut b2, Vec::new()).await;
    assert_eq!(b2.node().state.contact(&a2.id()), None);
    assert!(!pair_file(&b2, ".pair-finishing.json").exists());
    // A retry then succeeds and removes the record.
    let ok = b2
        .node()
        .request(Request::ContactBlock { contact: a2.id() })
        .await;
    assert!(ok.ok, "block retry failed: {:?}", ok.error);
    assert!(
        status(&b2).await["finishing"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let blocks = pair(&b2, Request::ContactBlocks).await;
    assert!(
        blocks["blocked"]
            .as_array()
            .unwrap()
            .contains(&json!(a2.id()))
    );
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h2_ack_save_one_sided_and_pair_saved() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("H2_LIFECYCLE_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let state = b.node().state.clone();

    // A finishing record whose ack arrives while unsaved stays until pair_saved.
    let (invite, confirm, ctx, mut rx, binding) =
        make_finishing_full(&b, &a_id, "h2-ble1", 33).await;
    let finishing_file: Value =
        serde_json::from_slice(&std::fs::read(pair_file(&b, ".pair-finishing.json")).unwrap())
            .unwrap();
    let nonce_a: [u8; 16] = hex::decode(finishing_file["entries"][0]["nonce_a"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let ack = PairAck {
        invite_id: invite.invite_id,
        nonce_a,
        nonce_b: confirm.nonce_b,
    };
    let ack_frame = ack
        .seal_frame(invite.identity, &invite.secret, &binding)
        .unwrap();
    deliver_pair(&state, &ctx, &ack_frame, &mut rx, 0).await;
    let st = status(&b).await;
    assert_eq!(st["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(st["finishing"][0]["contact_saved"], false);
    // Unknown and repeated pair_saved are safe.
    let unknown = Identity::generate().unwrap().public_key();
    pair(
        &b,
        Request::PairSaved {
            public_key: unknown,
        },
    )
    .await;
    assert_eq!(status(&b).await["finishing"].as_array().unwrap().len(), 1);
    pair(
        &b,
        Request::PairSaved {
            public_key: a_id.public_key(),
        },
    )
    .await;
    pair(
        &b,
        Request::PairSaved {
            public_key: a_id.public_key(),
        },
    )
    .await;
    assert!(status(&b).await["finishing"].as_array().unwrap().is_empty());

    // Save then ack clears the record; no re-ack or duplicate completion matters.
    let (invite2, confirm2, ctx2, mut rx2, binding2) =
        make_finishing_full(&b, &a_id, "h2-ble2", 34).await;
    pair(
        &b,
        Request::PairSaved {
            public_key: a_id.public_key(),
        },
    )
    .await;
    assert_eq!(status(&b).await["finishing"][0]["contact_saved"], true);
    let file2: Value =
        serde_json::from_slice(&std::fs::read(pair_file(&b, ".pair-finishing.json")).unwrap())
            .unwrap();
    let nonce_a2: [u8; 16] = hex::decode(file2["entries"][0]["nonce_a"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let ack2 = PairAck {
        invite_id: invite2.invite_id,
        nonce_a: nonce_a2,
        nonce_b: confirm2.nonce_b,
    };
    let ack2_frame = ack2
        .seal_frame(invite2.identity, &invite2.secret, &binding2)
        .unwrap();
    deliver_pair(&state, &ctx2, &ack2_frame, &mut rx2, 0).await;
    assert!(status(&b).await["finishing"].as_array().unwrap().is_empty());

    // 24 h without an ack: retries stop and a durable one_sided row remains.
    let a2 = Identity::generate().unwrap();
    let mut b2 = Peer::new("H2_ONESIDED_B");
    start_synthetic_b(&mut b2, vec![a2.public_key()]).await;
    let _invite = make_finishing(&b2, &a2, "h2-ble3", 35).await;
    b2.node().state.pair_pass_time(25 * 3600 * 1000);
    let st = status(&b2).await;
    assert!(st["finishing"].as_array().unwrap().is_empty());
    let onesided = st["one_sided"].as_array().unwrap();
    assert_eq!(onesided.len(), 1);
    assert_eq!(onesided[0]["public_key"], json!(a2.public_key()));
    assert_eq!(onesided[0]["contact"], json!(a2.id()));
    assert!(onesided[0]["since"].as_u64().is_some());
    // Retry tick sends nothing for a one_sided record.
    let state2 = b2.node().state.clone();
    let (ctx3, mut rx3, _h3) = synthetic_link(&state2, "h2-ble4", 36, DiscoveryLinkKind::Ble);
    let _ctx3 = ctx3;
    state2.pair_tick_now().await;
    assert!(rx3.try_recv().is_err());
    // Authenticated new traffic clears the one_sided row.
    let text = a2
        .seal(
            b2.key,
            Payload::Text {
                text: "hello".into(),
                reply: None,
            },
        )
        .unwrap();
    let _ = state2.received(text).await;
    // M6: an unsaved one-sided record stays until pair_saved, never silently deleted.
    let st = status(&b2).await;
    assert_eq!(st["one_sided"].as_array().unwrap().len(), 1);
    assert_eq!(st["one_sided"][0]["contact_saved"], false);
    pair(
        &b2,
        Request::PairSaved {
            public_key: a2.public_key(),
        },
    )
    .await;
    assert!(
        status(&b2).await["one_sided"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    b.stop().await;
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h3_bad_descriptor_is_ignored_and_switch_off_never_imports() {
    // Request carrying garbage descriptor is not dropped: pairing still reaches the challenge.
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("H3_REQ_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, "h3-req-ble", 37, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(
        &a_id,
        &invite,
        nonce(),
        "Maya",
        vec![1, 2, 3, 4, 5],
        &binding,
    );
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let chal = open_challenge(&a_id, &reply);
    let digits = expected_code(&invite, a_id.public_key(), chal.req_hash, chal.nonce_b);
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let decided = pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(true),
            name: None,
        },
    )
    .await;
    assert_eq!(decided["approved"], true);
    assert_eq!(status(&b).await["finishing"].as_array().unwrap().len(), 1);
    b.stop().await;

    // Confirm carrying a valid B descriptor must not import when A's switch is off.
    let mut a = Peer::new("H3_A");
    let a_pk = a.key;
    start_peer_config(&mut a, |config| {
        config.protected_links = true;
        config.discovery = true;
        config.contacts = Vec::new();
        config.links = Vec::new();
        config.nearby = false;
    })
    .await;
    let a_state = a.node().state.clone();
    let a_store = attach_internet_store(&a).await;
    let (a_ctx, mut a_rx, _a_h) = synthetic_link(&a_state, "h3-a-ble", 38, DiscoveryLinkKind::Ble);
    let a_binding = *a_ctx.binding().as_bytes();

    // Synthetic B identity and QR.
    let b_id = Identity::generate().unwrap();
    let b_pk = b_id.public_key();
    let invite_id = [3u8; 32];
    let secret = [7u8; 32];
    let now = now_secs();
    let invite = NearbyInvite {
        identity: b_pk,
        invite_id,
        created: now,
        expires: now + 86_400,
        secret: zeroize::Zeroizing::new(secret),
        name: "Ravi".into(),
    };
    let qr_text = invite.export(&b_id).unwrap().to_string();

    // A valid B descriptor targeting A, produced by a real B store.
    let b_root = a.dir.0.join("h3-b-store");
    let b_store = TransportStore::new(
        &b_root,
        Arc::new(Identity::from_seed(*b_id.seed_bytes()).unwrap()),
    )
    .with_pair_ledger(ledger_path(&b));
    b_store.enroll().await.unwrap();
    b_store.set_offer_policy(OfferPolicy {
        ready: true,
        advertised: vec![RELAY.to_owned()],
        default_allowed: vec![RELAY.to_owned()],
        stopped: Vec::new(),
    });
    let b_desc = b_store
        .pair_descriptor_bytes(a_pk, now)
        .await
        .unwrap()
        .unwrap();
    assert!(!b_desc.is_empty());

    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr_text,
            also_internet: Some(false),
        },
    )
    .await;
    let request_frame = read_frame(&mut a_rx).await;
    let parsed = Pwp1Frame::decode(&request_frame).unwrap();
    let (req, req_hash) = PairRequest::open_frame(&b_id, &parsed).unwrap();
    let (confirm, confirm_inner) =
        PairConfirm::build(&b_id, &a_pk, invite_id, req_hash, nonce(), b_desc).unwrap();
    let confirm_frame = PairConfirm::seal_inner(
        &confirm_inner,
        a_pk,
        &invite_id,
        &secret,
        &req.nonce_a,
        &a_binding,
    )
    .unwrap();
    deliver_pair(&a_state, &a_ctx, &confirm_frame, &mut a_rx, 0).await;
    let st = status(&a).await;
    assert_eq!(
        st["completed"].as_array().unwrap().len(),
        1,
        "bad/ignored descriptor must not fail the pairing"
    );
    assert_eq!(a_state.contact(&b_id.id()), Some(b_pk));
    assert!(
        a_store.snapshot(now).await.unwrap().bindings.is_empty(),
        "switch off must never examine B_desc"
    );
    let _ = confirm;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h4_decline_is_durable_and_applied_on_store_attach() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("H4_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    // Decide without an attached store: decline stays durable.
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, "h4-ble2", 40, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let chal = open_challenge(&a_id, &reply);
    let digits = expected_code(&invite, a_id.public_key(), chal.req_hash, chal.nonce_b);
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    let decline_file = pair_file(&b, ".pair-declines.json");
    assert!(
        decline_file.exists(),
        "decline must be written before pinning"
    );
    let body: Value = serde_json::from_slice(&std::fs::read(&decline_file).unwrap()).unwrap();
    assert!(
        body["entries"]
            .as_array()
            .unwrap()
            .contains(&json!(a_id.public_key()))
    );
    // Restart while still without a store keeps the decline.
    b.stop().await;
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    assert!(decline_file.exists());
    // Attaching the store applies the durable decline without any offer tick.
    let store = attach_internet_store(&b).await;
    wait_for("decline applied", || async {
        store
            .snapshot(now_secs())
            .await
            .unwrap()
            .stopped
            .contains(&a_id.public_key())
    })
    .await;
    wait_for("decline file cleared", || async { !decline_file.exists() }).await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h5_ledger_reregister_refuses_used_and_keeps_active_counters() {
    use crate::node::pair::{LedgerKind, LedgerState, ledger_register_qr, test_ledger_entry};
    let b = Peer::new("H5_LEDGER_B");
    let path = ledger_path(&b);
    let invite_id = [5u8; 32];
    let now = now_secs() * 1000;
    ledger_register_qr(
        &path,
        b.key,
        invite_id,
        LedgerKind::OnScreen,
        now,
        now + 86_400_000,
        now + 120_000,
        now,
        0,
    )
    .unwrap();
    let entry = test_ledger_entry(&path, b.key, invite_id).unwrap();
    assert_eq!(entry.state, LedgerState::Active);
    // Active same kind: counters kept and window extended.
    {
        let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file["entries"][0]["challenged_count"] = json!(2);
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    }
    ledger_register_qr(
        &path,
        b.key,
        invite_id,
        LedgerKind::OnScreen,
        now,
        now + 86_400_000,
        now + 500_000,
        now,
        0,
    )
    .unwrap();
    let entry = test_ledger_entry(&path, b.key, invite_id).unwrap();
    assert_eq!(entry.challenged_count, 2);
    assert_eq!(entry.foreground_until_ms, now + 500_000);
    // Different kind or non-active state is refused.
    assert!(
        ledger_register_qr(
            &path,
            b.key,
            invite_id,
            LedgerKind::OfflineOnly,
            now,
            now + 86_400_000,
            now,
            now,
            0,
        )
        .is_err()
    );
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(file["entries"].as_array().unwrap().len(), 1);
    // Simulate a revoked entry and ensure re-register refuses.
    file["entries"][0]["state"] = json!("revoked");
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    assert!(
        ledger_register_qr(
            &path,
            b.key,
            invite_id,
            LedgerKind::OnScreen,
            now,
            now + 86_400_000,
            now + 120_000,
            now,
            0,
        )
        .is_err()
    );
    // Simulate a consumed entry directly and ensure re-register refuses.
    file["entries"][0]["state"] = json!("consumed");
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    assert!(
        ledger_register_qr(
            &path,
            b.key,
            invite_id,
            LedgerKind::OnScreen,
            now,
            now + 86_400_000,
            now + 120_000,
            now,
            0,
        )
        .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h6_scan_keeps_challenged_and_enforces_capacity() {
    let (mut a, mut b) = (Peer::new("H6_A"), Peer::new("H6_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let pending_path = pair_file(&a, ".pair-pending.json");
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let id = qr["invite_id"].as_str().unwrap().to_owned();
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("A challenged entry", || async {
        let Ok(bytes) = std::fs::read(&pending_path) else {
            return false;
        };
        let Ok(file) = serde_json::from_slice::<Value>(&bytes) else {
            return false;
        };
        file["entries"].as_array().is_some_and(|rows| {
            rows.len() == 1
                && rows
                    .iter()
                    .any(|row| row["invite_id"] == json!(id) && row["state"] == json!("challenged"))
        })
    })
    .await;
    // Fill the eight scan slots with challenged entries for eight different people.
    let mut file: Value = serde_json::from_slice(&std::fs::read(&pending_path).unwrap()).unwrap();
    let base = file["entries"][0].clone();
    let entries: Vec<Value> = (0..8)
        .map(|index| {
            let mut entry = base.clone();
            entry["b_pk"] = json!(Identity::generate().unwrap().public_key());
            entry["invite_id"] = json!(hex::encode([index as u8 + 1; 32]));
            entry
        })
        .collect();
    file["entries"] = json!(entries);
    std::fs::write(&pending_path, serde_json::to_vec(&file).unwrap()).unwrap();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let error = pair_err(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    assert!(error.contains("too_many_pairings"), "{error}");
    // Two scans started at once keep the file valid and never exceed the cap.
    let mut a2 = Peer::new("H6_A2");
    let mut b2 = Peer::new("H6_B2");
    start_pair_peer(&mut a2, &b2, Vec::new()).await;
    start_pair_peer(&mut b2, &a2, Vec::new()).await;
    let qr1 = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let t1 = qr1["text"].as_str().unwrap().to_owned();
    let qr2 = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let t2 = qr2["text"].as_str().unwrap().to_owned();
    let f1 = a2.node().request(Request::PairScan {
        source: PairSource::Camera,
        text: t1,
        also_internet: Some(false),
    });
    let f2 = a2.node().request(Request::PairScan {
        source: PairSource::Camera,
        text: t2,
        also_internet: Some(false),
    });
    let (r1, r2) = tokio::join!(f1, f2);
    assert!(r1.ok || r2.ok, "at least one scan must succeed");
    let file: Value =
        serde_json::from_slice(&std::fs::read(pair_file(&a2, ".pair-pending.json")).unwrap())
            .unwrap();
    assert!(file["entries"].as_array().unwrap().len() <= 8);
    a.stop().await;
    b.stop().await;
    a2.stop().await;
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h7_internet_only_pin_gets_challenge_not_repair() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("H7_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    b.node()
        .state
        .internet_only
        .lock()
        .unwrap()
        .insert(a_id.id());
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, "h7-ble", 41, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    assert_eq!(
        Pwp1Frame::decode(&reply).unwrap().kind,
        PairFrameKind::Challenge,
        "a temporary internet-only pin is not a repair"
    );
    let st = status(&b).await;
    assert!(st["incoming"].is_object());
    assert!(st["finishing"].as_array().unwrap().is_empty());
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m1_rotation_and_pin_failures_leave_consistent_state() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("M1_ROT_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state, "m1-ble1", 42, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let chal = open_challenge(&a_id, &reply);
    let digits = expected_code(&invite, a_id.public_key(), chal.req_hash, chal.nonce_b);
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    state.pair_fail_next_qr_rotate();
    let decided = pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits: digits.clone(),
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert_eq!(decided["approved"], true);
    let st = status(&b).await;
    assert!(st["qr"].is_null());
    assert_eq!(st["refresh"], true);
    assert_eq!(st["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(state.contact(&a_id.id()), Some(a_id.public_key()));
    b.stop().await;

    // Pin failure removes Finishing and clears the decline; nothing stays pinned.
    let a2 = Identity::generate().unwrap();
    let mut b2 = Peer::new("M1_PIN_B");
    start_synthetic_b(&mut b2, Vec::new()).await;
    let state2 = b2.node().state.clone();
    let qr = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state2, "m1-ble2", 43, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a2, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state2, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let chal = open_challenge(&a2, &reply);
    let digits = expected_code(&invite, a2.public_key(), chal.req_hash, chal.nonce_b);
    let sid = status(&b2).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    state2.pair_fail_next_pin();
    let err = pair_err(
        &b2,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert!(err.contains("pin"), "{err}");
    assert!(
        status(&b2).await["finishing"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(state2.contact(&a2.id()), None);
    assert!(!pair_file(&b2, ".pair-declines.json").exists());
    assert!(rx.try_recv().is_err());
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m1_repair_ledger_failure_keeps_old_qr() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("M1_REP_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state, "m1-rep-ble", 44, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    crate::node::pair::fail_next_write(&ledger_path(&b));
    deliver_pair(&state, &ctx, &frame, &mut rx, 0).await;
    let st = status(&b).await;
    assert!(st["finishing"].as_array().unwrap().is_empty());
    assert_eq!(st["qr"]["invite_id"], qr["invite_id"]);
    assert_eq!(
        crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, invite.invite_id)
            .unwrap()
            .state,
        crate::node::pair::LedgerState::Active
    );
    assert!(rx.try_recv().is_err());
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_clock_jump_restarts_timers_without_purge() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("M2_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let _invite = make_finishing(&b, &a_id, "m2-ble1", 45).await;
    // Forward wall-clock jump only: clock-jump mark restarts the 24 h timer.
    b.node().state.pair_set_wall_skew(3 * 3600 * 1000);
    let st = status(&b).await;
    assert_eq!(st["finishing"].as_array().unwrap().len(), 1);
    assert!(st["one_sided"].as_array().unwrap().is_empty());
    b.stop().await;

    // Untrusted wall clock -> trusted clock must restart timers, never purge.
    let a2 = Identity::generate().unwrap();
    let mut b2 = Peer::new("M2_B2");
    start_synthetic_b(&mut b2, vec![a2.public_key()]).await;
    b2.node().state.pair_set_wall_skew(-2_000_000_000_000);
    let _invite = make_finishing(&b2, &a2, "m2-ble2", 46).await;
    assert_eq!(status(&b2).await["finishing"].as_array().unwrap().len(), 1);
    b2.node().state.pair_set_wall_skew(0);
    let st = status(&b2).await;
    assert_eq!(st["finishing"].as_array().unwrap().len(), 1);
    assert!(st["one_sided"].as_array().unwrap().is_empty());
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m3_internet_consume_retry_and_pre_revoke_approval() {
    use crate::node::pair::{
        LedgerKind, LedgerState, ledger_consume_for_internet, ledger_register_qr,
        ledger_screen_closed, test_ledger_entry,
    };
    let b = Peer::new("M3_B");
    let path = ledger_path(&b);
    let now = now_secs() * 1000;
    let invite_id = [9u8; 32];
    ledger_register_qr(
        &path,
        b.key,
        invite_id,
        LedgerKind::OnScreen,
        now,
        now + 86_400_000,
        now + 120_000,
        now,
        0,
    )
    .unwrap();
    let closed = now + 130_000;
    ledger_screen_closed(&path, b.key, invite_id, Some(closed), 0).unwrap();
    let revoke_at = closed + 15 * 60 * 1000;
    let received_before = revoke_at - 1000;
    let after_revoke = revoke_at + 1000;
    // Same request retry succeeds; different request after consume is refused.
    ledger_consume_for_internet(
        &path,
        b.key,
        invite_id,
        "req-1",
        received_before,
        revoke_at + 5,
        0,
    )
    .unwrap();
    ledger_consume_for_internet(
        &path,
        b.key,
        invite_id,
        "req-1",
        received_before,
        after_revoke,
        0,
    )
    .unwrap();
    assert!(
        ledger_consume_for_internet(
            &path,
            b.key,
            invite_id,
            "req-2",
            received_before,
            after_revoke,
            0,
        )
        .is_err()
    );
    let entry = test_ledger_entry(&path, b.key, invite_id).unwrap();
    assert_eq!(entry.state, LedgerState::Consumed);
    assert_eq!(entry.consumed_by.as_deref(), Some("req-1"));

    // A request received before the relay revoke can still be approved after it.
    let invite2 = [10u8; 32];
    ledger_register_qr(
        &path,
        b.key,
        invite2,
        LedgerKind::OnScreen,
        now,
        now + 86_400_000,
        now + 120_000,
        now,
        0,
    )
    .unwrap();
    ledger_screen_closed(&path, b.key, invite2, Some(closed), 0).unwrap();
    ledger_consume_for_internet(
        &path,
        b.key,
        invite2,
        "req-early",
        received_before,
        after_revoke + 60_000,
        0,
    )
    .unwrap();
    // Received after the relay revoke is refused.
    let invite3 = [11u8; 32];
    ledger_register_qr(
        &path,
        b.key,
        invite3,
        LedgerKind::OnScreen,
        now,
        now + 86_400_000,
        now + 120_000,
        now,
        0,
    )
    .unwrap();
    ledger_screen_closed(&path, b.key, invite3, Some(closed), 0).unwrap();
    assert!(
        ledger_consume_for_internet(
            &path,
            b.key,
            invite3,
            "req-late",
            revoke_at + 1000,
            revoke_at + 2000,
            0,
        )
        .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m4_block_stops_decide_confirm_and_retries() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("M4_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, "m4-ble1", 47, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let chal = open_challenge(&a_id, &reply);
    let digits = expected_code(&invite, a_id.public_key(), chal.req_hash, chal.nonce_b);
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let blocked = b
        .node()
        .request(Request::ContactBlock { contact: a_id.id() })
        .await;
    assert!(blocked.ok);
    let err = pair_err(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert!(err.contains("blocked"), "{err}");
    assert_eq!(state.contact(&a_id.id()), None);
    assert!(status(&b).await["incoming"].is_null());
    b.stop().await;

    // Block arriving after A scanned stops confirmation and retries on A.
    let (mut a, mut b2) = (Peer::new("M4_A"), Peer::new("M4_B2"));
    start_pair_peer(&mut a, &b2, Vec::new()).await;
    start_pair_peer(&mut b2, &a, Vec::new()).await;
    let qr = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("B2 incoming", || async {
        status(&b2).await["incoming"].is_object()
    })
    .await;
    let st = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let digits = st["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    let blocked_a = a
        .node()
        .request(Request::ContactBlock { contact: b2.id })
        .await;
    assert!(blocked_a.ok);
    let sid = status(&b2).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pair(
        &b2,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    sleep(Duration::from_millis(150)).await;
    assert_eq!(a.node().state.contact(&b2.id), None);
    assert!(status(&a).await["completed"].as_array().unwrap().is_empty());
    // Retry tick after block sends nothing.
    a.node().state.pair_pass_time(11_000);
    a.node().state.pair_tick_now().await;
    assert_eq!(a.node().state.contact(&b2.id), None);
    a.stop().await;
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m5_repair_capacity_never_evicts_another_person() {
    let mut b = Peer::new("M5_B");
    let pinned = Identity::generate().unwrap();
    let other_ids: Vec<Identity> = (0..8).map(|_| Identity::generate().unwrap()).collect();
    let mut contacts = vec![pinned.public_key()];
    contacts.extend(other_ids.iter().map(Identity::public_key));
    start_synthetic_b(&mut b, contacts).await;
    let mut others = Vec::new();
    for (i, a) in other_ids.iter().enumerate() {
        make_finishing_entry(&b, a, &format!("m5-ble-{i}"), 60 + i as u8).await;
        others.push(a.public_key());
    }
    let st = status(&b).await;
    assert_eq!(st["finishing"].as_array().unwrap().len(), 8);
    // Repair from the pinned contact cannot add a ninth or evict anyone.
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, "m5-repair-ble", 80, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&pinned, &invite, nonce(), "Maya", Vec::new(), &binding);
    deliver_pair(&state, &ctx, &frame, &mut rx, 0).await;
    let st = status(&b).await;
    let rows = st["finishing"].as_array().unwrap();
    assert_eq!(rows.len(), 8);
    for pk in others {
        assert!(
            rows.iter().any(|row| row["public_key"] == json!(pk)),
            "another person's finishing record was evicted"
        );
    }
    assert!(
        !rows
            .iter()
            .any(|row| row["public_key"] == json!(pinned.public_key()))
    );
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_replayed_plain_packets_do_not_clear_finishing() {
    let a_id = Identity::generate().unwrap();
    let a_pk = a_id.public_key();
    let mut b = Peer::new("M6_B");
    start_peer_config(&mut b, |config| {
        config.protected_links = true;
        config.discovery = true;
        config.contacts = vec![a_pk];
        config.links = Vec::new();
        config.nearby = false;
        config.forward_secrecy = true;
    })
    .await;
    let state = b.node().state.clone();
    let text = a_id
        .seal(
            b.key,
            Payload::Text {
                text: "hello".into(),
                reply: None,
            },
        )
        .unwrap();
    let text_replay = text.clone();
    // First delivery is new real traffic and completes Finishing.
    let _invite = make_finishing(&b, &a_id, "m6-ble1", 48).await;
    pair(&b, Request::PairSaved { public_key: a_pk }).await;
    let _ = state.received(text).await;
    assert!(status(&b).await["finishing"].as_array().unwrap().is_empty());
    // Replaying the same packet must not clear a fresh Finishing record.
    let _invite = make_finishing(&b, &a_id, "m6-ble2", 49).await;
    pair(&b, Request::PairSaved { public_key: a_pk }).await;
    let _ = state.received(text_replay).await;
    assert_eq!(
        status(&b).await["finishing"].as_array().unwrap().len(),
        1,
        "replayed text cleared Finishing"
    );
    b.stop().await;

    // Same for a replayed Hello packet.
    let mut b2 = Peer::new("M6_B2");
    start_peer_config(&mut b2, |config| {
        config.protected_links = true;
        config.discovery = true;
        config.contacts = vec![a_pk];
        config.links = Vec::new();
        config.nearby = false;
        config.forward_secrecy = true;
    })
    .await;
    let state2 = b2.node().state.clone();
    let hello = a_id
        .seal(
            b2.key,
            Payload::Hello {
                id: 1,
                hk_public: [7; 32],
            },
        )
        .unwrap();
    let hello_replay = hello.clone();
    let _invite = make_finishing(&b2, &a_id, "m6-ble3", 50).await;
    pair(&b2, Request::PairSaved { public_key: a_pk }).await;
    let _ = state2.received(hello).await;
    assert!(
        status(&b2).await["finishing"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let _invite = make_finishing(&b2, &a_id, "m6-ble4", 51).await;
    pair(&b2, Request::PairSaved { public_key: a_pk }).await;
    let _ = state2.received(hello_replay).await;
    assert_eq!(
        status(&b2).await["finishing"].as_array().unwrap().len(),
        1,
        "replayed Hello cleared Finishing"
    );
    b2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_cancel_requires_exactly_one_target() {
    let mut b = Peer::new("M7_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let qr_id = qr["invite_id"].as_str().unwrap().to_owned();
    for req in [
        Request::PairCancel {
            session_id: None,
            invite_id: None,
            qr: false,
        },
        Request::PairCancel {
            session_id: Some("s".into()),
            invite_id: Some("i".into()),
            qr: false,
        },
        Request::PairCancel {
            session_id: Some("s".into()),
            invite_id: None,
            qr: true,
        },
    ] {
        let err = pair_err(&b, req).await;
        assert!(err.contains("bad_payload"), "{err}");
    }
    // invite_id only cancels a scan; it never closes the on-screen QR.
    let out = pair(
        &b,
        Request::PairCancel {
            session_id: None,
            invite_id: Some(qr_id.clone()),
            qr: false,
        },
    )
    .await;
    assert!(out["cancelled"].is_null());
    assert_eq!(status(&b).await["qr"]["invite_id"], json!(qr_id));
    // qr:true closes the screen QR and starts the relay revoke clock.
    let out = pair(
        &b,
        Request::PairCancel {
            session_id: None,
            invite_id: None,
            qr: true,
        },
    )
    .await;
    assert_eq!(out["cancelled"], "qr_closed");
    let st = status(&b).await;
    assert_eq!(st["qr"]["foreground"], false);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m8_worker_retries_without_tight_loop_and_stops_cleanly() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("M8_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state, "m8-ble", 52, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let _reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    state.pair_start_worker_for_test(20);
    // Pass the 10 s retry interval: worker sends exactly one retry, not one per 20 ms tick.
    state.pair_pass_time(11_000);
    let _retry = timeout(Duration::from_secs(3), read_frame(&mut rx))
        .await
        .expect("worker did not send a retry");
    sleep(Duration::from_millis(250)).await;
    assert!(
        rx.try_recv().is_err(),
        "worker resent before the retry interval"
    );
    b.stop().await;
    // Worker exits on shutdown without panicking.
    sleep(Duration::from_millis(100)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_events_redact_codes_and_text_and_rotate_events() {
    let mut b = Peer::new("EVENTS_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let text = qr["text"].as_str().unwrap().to_owned();
    let invite = parse_qr(&text);
    let (ctx, mut rx, _h) = synthetic_link(&state, "ev-ble", 53, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let a1 = Identity::generate().unwrap();
    let a2 = Identity::generate().unwrap();
    let (_, _, frame1) = make_request(&a1, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply1 = deliver_pair(&state, &ctx, &frame1, &mut rx, 1)
        .await
        .remove(0);
    open_challenge(&a1, &reply1);
    // Locked session digits must not appear in any event.
    let request_event = b.events_named("pair_request_received").remove(0);
    assert!(request_event["details"]["match_code"].is_null());
    assert!(!request_event.to_string().contains(&text));
    // Collision event contains only the two invite ids.
    let (_, _, frame2) = make_request(&a2, &invite, nonce(), "Eve", Vec::new(), &binding);
    deliver_pair(&state, &ctx, &frame2, &mut rx, 0).await;
    let collision = b.events_named("pair_two_phones_collision").remove(0);
    let keys: Vec<&String> = collision["details"].as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 2, "unexpected collision fields: {keys:?}");
    assert!(collision["details"]["invite_id"].is_string());
    assert!(collision["details"]["new_invite_id"].is_string());
    assert!(!collision.to_string().contains(&text));

    // Fourth request on a fresh QR rotates and emits pair_code_rotated without secrets.
    let qr2 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite2 = parse_qr(qr2["text"].as_str().unwrap());
    let (ctx2, mut rx2, _h2) = synthetic_link(&state, "ev-ble2", 54, DiscoveryLinkKind::Ble);
    let binding2 = *ctx2.binding().as_bytes();
    for attempt in 0..4 {
        let (_, _, frame) = make_request(&a2, &invite2, nonce(), "Maya", Vec::new(), &binding2);
        let replies = if attempt < 3 { 1 } else { 0 };
        let out = deliver_pair(&state, &ctx2, &frame, &mut rx2, replies).await;
        if attempt < 3 {
            open_challenge(&a2, &out[0]);
        }
    }
    let rotated = b.events_named("pair_code_rotated").remove(0);
    assert_eq!(rotated["details"]["reason"], "attempts");
    assert!(rotated["details"]["invite_id"].is_string());
    assert!(rotated["details"]["new_invite_id"].is_string());
    assert!(
        !rotated
            .to_string()
            .contains(&qr2["text"].as_str().unwrap().to_owned())
    );
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_tag_binding_paste_qr_visible_digits_and_parallel_decide() {
    // Request signed for link X but tagged for link Y is dropped silently.
    let mut b = Peer::new("LOW_TAG_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state, "tag-ble", 55, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let a_id = Identity::generate().unwrap();
    let (_, _, mut frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let wrong = [9u8; 32];
    let tag = request_tag(&invite.invite_id, &invite.secret, &wrong).unwrap();
    frame[6..14].copy_from_slice(&tag);
    deliver_pair(&state, &ctx, &frame, &mut rx, 0).await;
    let st = status(&b).await;
    assert!(
        st["incoming"].is_null(),
        "cross-link tagged request accepted"
    );
    assert_eq!(st["invalid_dropped"], 0);
    b.stop().await;

    // D1 paste: nearby invite -> scan_in_person; internet invite -> classified only.
    let (mut a, mut b2) = (Peer::new("LOW_PASTE_A"), Peer::new("LOW_PASTE_B"));
    start_pair_peer(&mut a, &b2, Vec::new()).await;
    start_pair_peer(&mut b2, &a, Vec::new()).await;
    let qr = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let err = pair_err(
        &a,
        Request::PairScan {
            source: PairSource::Paste,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    assert!(err.contains("scan_in_person"), "{err}");
    assert!(status(&a).await["outgoing"].is_null());
    let store = attach_internet_store(&b2).await;
    let created = store
        .invite_create(vec![RELAY.to_owned()], 3600, now_secs())
        .await
        .unwrap();
    let pasted = pair(
        &a,
        Request::PairScan {
            source: PairSource::Paste,
            text: created.text.to_string(),
            also_internet: Some(false),
        },
    )
    .await;
    assert_eq!(pasted["kind"], "internet_invite");
    assert!(status(&a).await["outgoing"].is_null());
    assert!(b2.events_named("pair_request_received").is_empty());
    a.stop().await;
    b2.stop().await;

    // qr_visible:false never extends the foreground window; digits hide after 120 s.
    let (mut a2, mut b3) = (Peer::new("LOW_VIS_A"), Peer::new("LOW_VIS_B"));
    start_pair_peer(&mut a2, &b3, Vec::new()).await;
    start_pair_peer(&mut b3, &a2, Vec::new()).await;
    let qr = pair(
        &b3,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    b3.node().state.pair_pass_time(121_000);
    let st = pair(&b3, Request::PairStatus { qr_visible: false }).await;
    assert_eq!(st["qr"]["foreground"], false);
    assert_eq!(st["qr"]["accepting"], true);
    // A scans and waits for challenge; digits hide after 120 s without dropping the session.
    pair(
        &a2,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    let st = wait_status_state(&a2, "state", "outgoing", "challenged").await;
    let digits = st["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    let challenge_event = a2.events_named("pair_challenge_ready").remove(0);
    assert!(challenge_event["details"]["match_code"].is_null());
    assert!(!challenge_event.to_string().contains(&digits));
    let sid = status(&b3).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    a2.node().state.pair_pass_time(121_000);
    let hidden = status(&a2).await;
    assert_eq!(hidden["outgoing"]["state"], "challenged");
    assert_eq!(hidden["outgoing"]["digits_visible"], false);
    assert!(hidden["outgoing"]["match_code"].is_null());
    // Late confirm still completes with the digits B saw.
    pair(
        &b3,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    wait_for("late confirm completes", || async {
        status(&a2).await["completed"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    })
    .await;

    // Parallel pair_decide: exactly one approval wins.
    let a_id = Identity::generate().unwrap();
    let mut b4 = Peer::new("LOW_PAR_B");
    start_synthetic_b(&mut b4, Vec::new()).await;
    let state4 = b4.node().state.clone();
    let qr = pair(
        &b4,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state4, "par-ble", 56, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state4, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let chal = open_challenge(&a_id, &reply);
    let digits = expected_code(&invite, a_id.public_key(), chal.req_hash, chal.nonce_b);
    let sid = status(&b4).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let req1 = b4.node().request(Request::PairDecide {
        session_id: sid.clone(),
        digits: digits.clone(),
        also_internet: Some(true),
        name: None,
    });
    let req2 = b4.node().request(Request::PairDecide {
        session_id: sid,
        digits,
        also_internet: Some(true),
        name: None,
    });
    let (r1, r2) = tokio::join!(req1, req2);
    assert_eq!(usize::from(r1.ok) + usize::from(r2.ok), 1);
    assert_eq!(status(&b4).await["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(state4.contact(&a_id.id()), Some(a_id.public_key()));
    a2.stop().await;
    b3.stop().await;
    b4.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_collision_ledger_failure_closes_prompt() {
    let mut b = Peer::new("COLLFAIL_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state, "coll-ble", 57, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let a1 = Identity::generate().unwrap();
    let a2 = Identity::generate().unwrap();
    let (_, _, frame1) = make_request(&a1, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame1, &mut rx, 1)
        .await
        .remove(0);
    let _ = open_challenge(&a1, &reply);
    assert!(status(&b).await["incoming"].is_object());
    let (_, _, frame2) = make_request(&a2, &invite, nonce(), "Eve", Vec::new(), &binding);
    crate::node::pair::fail_next_write(&ledger_path(&b));
    deliver_pair(&state, &ctx, &frame2, &mut rx, 0).await;
    assert!(status(&b).await["incoming"].is_null());
    assert!(b.events_named("pair_two_phones_collision").is_empty());
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n5_on_link_check_rejects_unrelated_private_addresses() {
    assert!(State::pair_on_link_ip_for_test(std::net::IpAddr::V4(
        std::net::Ipv4Addr::new(169, 254, 1, 1)
    )));
    assert!(!State::pair_on_link_ip_for_test(std::net::IpAddr::V4(
        std::net::Ipv4Addr::new(8, 8, 8, 8)
    )));
    assert!(!State::pair_on_link_ip_for_test(std::net::IpAddr::V4(
        std::net::Ipv4Addr::new(172, 31, 254, 254)
    )));
    assert!(State::pair_on_link_ip_for_test(std::net::IpAddr::V6(
        "fe80::1".parse().unwrap()
    )));
    assert!(!State::pair_on_link_ip_for_test(std::net::IpAddr::V6(
        "2001:4860:4860::8888".parse().unwrap()
    )));
}
