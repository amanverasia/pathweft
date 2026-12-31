//! E-121 security review round 2 regression tests (M1-M7, LOW a-f).
use super::far::{deliver_control, far_peers, prepare_approval};
use super::security::make_finishing_entry;
use super::*;

fn set_policy_stopped(store: &TransportStore, pin: PublicKey) {
    let mut policy = store.offer_policy();
    policy.stopped = vec![pin];
    store.set_offer_policy(policy);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn medium1_newest_open_scan_is_outgoing() {
    let (mut a, mut b) = (Peer::new("M1_A"), Peer::new("M1_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let qr1 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let id1 = qr1["invite_id"].as_str().unwrap().to_owned();
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr1["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("first challenged", || async {
        let st = status(&a).await;
        st["outgoing"]["state"] == "challenged" && st["outgoing"]["invite_id"] == json!(id1)
    })
    .await;
    let qr2 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let id2 = qr2["invite_id"].as_str().unwrap().to_owned();
    assert_ne!(id1, id2);
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr2["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    // pair_status.outgoing must show the newest open scan, not the older still-valid one.
    wait_for("second is outgoing", || async {
        let st = status(&a).await;
        st["outgoing"]["invite_id"] == json!(id2)
            && st["outgoing"]["state"] == "challenged"
            && st["outgoing"]["match_code"].is_string()
    })
    .await;
    let st = status(&a).await;
    assert_eq!(st["outgoing"]["invite_id"], json!(id2));
    // Both remain valid in the pending file (H6).
    let file: Value =
        serde_json::from_slice(&std::fs::read(pair_file(&a, ".pair-pending.json")).unwrap())
            .unwrap();
    let rows = file["entries"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .any(|r| r["invite_id"] == json!(id1) && r["state"] == "challenged")
    );
    assert!(
        rows.iter()
            .any(|r| r["invite_id"] == json!(id2) && r["state"] == "challenged")
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn medium2_remote_share_keeps_onscreen_and_replacement_starts_relay_clock() {
    let (mut m, mut r, ms, rs) = far_peers(("M2F_M", "M2F_R")).await;
    let now = now_secs();
    let created = ms
        .invite_create(vec![RELAY.to_owned()], 3600, now)
        .await
        .unwrap();
    let qr = pair(
        &m,
        Request::PairQrCreate {
            internet_invite: Some(created.text.to_string()),
        },
    )
    .await;
    assert_eq!(qr["kind"], "on_screen");
    let intro = rs
        .invite_accept(&created.text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;

    // Opening a share link must not touch the active on-screen entry.
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    assert_eq!(link["kind"], "remote_only");
    let entry = crate::node::pair::test_ledger_entry(&ledger_path(&m), m.key, created.id).unwrap();
    assert_eq!(entry.state, crate::node::pair::LedgerState::Active);
    assert_eq!(entry.relay_revoke_at_ms, 0);
    let st = status(&m).await;
    assert_eq!(st["qr"]["accepting"], true);
    // Scans still reach the challenge...
    let (_inet, secret) =
        pathweft_core::pair::import_internet_invite_without_clock(created.text.as_str()).unwrap();
    let invite = NearbyInvite {
        identity: m.key,
        invite_id: created.id,
        created: now,
        expires: now + 3600,
        secret,
        name: "Ravi".into(),
    };
    let a_id = Identity::generate().unwrap();
    let state = m.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&state, "m2f-ble", 1, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a_id, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    assert_eq!(
        Pwp1Frame::decode(&reply).unwrap().kind,
        PairFrameKind::Challenge
    );
    // ...and an internet request already received through the code can still be approved.
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    assert_eq!(approval.body.encode().split('.').next(), Some("pwa1"));
    m.stop().await;
    r.stop().await;

    // Replacing an on-screen internet code sets the old entry's relay clock to now and keeps
    // an already-received request approvable.
    let (mut m2, mut r2, ms2, rs2) = far_peers(("M2R_M", "M2R_R")).await;
    let now2 = now_secs();
    let old = ms2
        .invite_create(vec![RELAY.to_owned()], 3600, now2)
        .await
        .unwrap();
    let _qr = pair(
        &m2,
        Request::PairQrCreate {
            internet_invite: Some(old.text.to_string()),
        },
    )
    .await;
    let intro2 = rs2
        .invite_accept(&old.text, m2.key, vec![RELAY.to_owned()], now2)
        .await
        .unwrap();
    deliver_control(&ms2, &intro2, now2).await;
    let req2 = ms2.requests(now2).await.unwrap().remove(0);
    let new = ms2
        .invite_create(vec![RELAY.to_owned()], 3600, now2)
        .await
        .unwrap();
    let _qr2 = pair(
        &m2,
        Request::PairQrCreate {
            internet_invite: Some(new.text.to_string()),
        },
    )
    .await;
    let entry = crate::node::pair::test_ledger_entry(&ledger_path(&m2), m2.key, old.id).unwrap();
    assert_eq!(entry.state, crate::node::pair::LedgerState::Revoked);
    assert!(
        entry.relay_revoke_at_ms > 0,
        "replacement must start relay clock now"
    );
    // Tick closes the old inbox while the received request remains approvable.
    m2.node().state.pair_tick_now().await;
    let snap = ms2.snapshot(now2).await.unwrap();
    assert!(snap.invitations.iter().all(|i| i.key != old.inbox));
    assert_eq!(ms2.requests(now2).await.unwrap().len(), 1);
    ms2.request_approve(req2.id, now2).await.unwrap();
    m2.stop().await;
    r2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn medium3_unreadable_pair_file_block_first_and_delete_no_resurrection() {
    // Block: unreadable pair file must not stop the block itself from being saved.
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("M3_BLK_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let _invite = make_finishing(&b, &a_id, "m3-ble1", 110).await;
    std::fs::write(pair_file(&b, ".pair-finishing.json"), b"not json").unwrap();
    let failed = b
        .node()
        .request(Request::ContactBlock { contact: a_id.id() })
        .await;
    assert!(!failed.ok, "unreadable pair state must report an error");
    let blocks = pair(&b, Request::ContactBlocks).await;
    assert!(
        blocks["blocked"]
            .as_array()
            .unwrap()
            .contains(&json!(a_id.id())),
        "block must be saved first"
    );
    // Restart with empty config: nothing pinned from the leftover/corrupt record.
    b.stop().await;
    start_synthetic_b(&mut b, Vec::new()).await;
    assert_eq!(b.node().state.contact(&a_id.id()), None);
    b.stop().await;

    // Delete: every cleanup step is tried; leftover record never brings the contact back.
    let a2 = Identity::generate().unwrap();
    let mut b2 = Peer::new("M3_DEL_B");
    start_synthetic_b(&mut b2, vec![a2.public_key()]).await;
    let _invite = make_finishing(&b2, &a2, "m3-ble2", 111).await;
    let queued = b2
        .node()
        .request(Request::Queue {
            to: a2.id(),
            message: "waiting".into(),
            ttl_ms: 300_000,
            channel: None,
            reply: None,
        })
        .await;
    assert!(queued.ok, "queue failed: {:?}", queued.error);
    crate::node::pair::fail_next_write(&pair_file(&b2, ".pair-finishing.json"));
    let failed = b2
        .node()
        .request(Request::ContactForget { contact: a2.id() })
        .await;
    assert!(!failed.ok, "pair file failure must be reported");
    assert!(
        !b2.events_named("contact_outbox_cancelled").is_empty(),
        "outbox cleanup must still run after pair cleanup fails"
    );
    assert!(pair_file(&b2, ".pair-forgotten.json").exists());
    // The leftover valid Finishing record must not pin the deleted person after restart.
    b2.stop().await;
    start_synthetic_b(&mut b2, Vec::new()).await;
    assert_eq!(b2.node().state.contact(&a2.id()), None);
    b2.stop().await;

    // Internet store failure: block/delete still save the blocking/marker and report error.
    let (mut m, mut r, ms, _rs) = far_peers(("M3S_M", "M3S_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &_rs, now).await;
    deliver_control(&_rs, &approval, now).await;
    pair(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    // Corrupt Maya's internet store then block Ravi.
    let mid = storage::load_identity(&m.dir.0.join("identity.json")).unwrap();
    let auth = m
        .dir
        .0
        .join("pair-internet")
        .join(hex::encode(mid.id().as_bytes()))
        .join("authorization");
    std::fs::write(&auth, b"not json").unwrap();
    let blocked = m
        .node()
        .request(Request::ContactBlock { contact: r.id })
        .await;
    assert!(!blocked.ok);
    let blocks = pair(&m, Request::ContactBlocks).await;
    assert!(blocks["blocked"].as_array().unwrap().contains(&json!(r.id)));
    m.stop().await;
    start_synthetic_b(&mut m, Vec::new()).await;
    assert_eq!(m.node().state.contact(&r.id), None);
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn medium4_explicit_on_clears_setup_stop_and_decline() {
    let (mut a, mut b) = (Peer::new("M4A_A"), Peer::new("M4A_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let a_store = attach_internet_store(&a).await;
    let b_store = attach_internet_store(&b).await;
    // Seed the old stops/declines on both sides for exactly this key.
    a_store.pair_decline_internet(b.key).await.unwrap();
    b_store.pair_decline_internet(a.key).await.unwrap();
    set_policy_stopped(&a_store, b.key);
    set_policy_stopped(&b_store, a.key);
    a.node().state.pair_seed_decline_for_test(b.key).unwrap();
    b.node().state.pair_seed_decline_for_test(a.key).unwrap();
    assert!(pair_file(&a, ".pair-declines.json").exists());
    assert!(pair_file(&b, ".pair-declines.json").exists());

    let qr = pair(
        &b,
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
            also_internet: Some(true),
        },
    )
    .await;
    wait_for("B incoming", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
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
    assert_eq!(decided["also_internet"], true);
    wait_for("both bindings active", || async {
        a_store.snapshot(now_secs()).await.unwrap().bindings.len() == 1
            && b_store.snapshot(now_secs()).await.unwrap().bindings.len() == 1
    })
    .await;
    assert!(!pair_file(&a, ".pair-declines.json").exists());
    assert!(!pair_file(&b, ".pair-declines.json").exists());
    assert!(a_store.offer_policy().stopped.is_empty());
    assert!(b_store.offer_policy().stopped.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn medium5_decline_first_rollback_and_startup_restore() {
    // Normal Finishing record with also_internet=false; simulate crash before decline write by
    // removing the decline file; startup restores it from the Finishing record.
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("M5_B");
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
    let (ctx, mut rx, _h) = synthetic_link(&state, "m5-ble1", 112, DiscoveryLinkKind::Ble);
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
    let declines = pair_file(&b, ".pair-declines.json");
    assert!(declines.exists());
    std::fs::remove_file(&declines).unwrap();
    b.stop().await;
    start_synthetic_b(&mut b, Vec::new()).await;
    let body: Value = serde_json::from_slice(&std::fs::read(&declines).unwrap()).unwrap();
    assert!(
        body["entries"]
            .as_array()
            .unwrap()
            .contains(&json!(a_id.public_key()))
    );
    b.stop().await;

    // Repair Finishing records leave internet settings unchanged at startup.
    let a2 = Identity::generate().unwrap();
    let mut b2 = Peer::new("M5_REP_B");
    start_synthetic_b(&mut b2, vec![a2.public_key()]).await;
    let _invite = make_finishing(&b2, &a2, "m5-ble2", 113).await;
    let declines2 = pair_file(&b2, ".pair-declines.json");
    assert!(!declines2.exists());
    b2.stop().await;
    start_synthetic_b(&mut b2, Vec::new()).await;
    assert!(!declines2.exists());
    b2.stop().await;

    // Finishing write failure after the decline write takes the decline back.
    let a3 = Identity::generate().unwrap();
    let mut b3 = Peer::new("M5_FAIL_B");
    start_synthetic_b(&mut b3, Vec::new()).await;
    let state3 = b3.node().state.clone();
    let qr = pair(
        &b3,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state3, "m5-ble3", 114, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a3, &invite, nonce(), "Maya", Vec::new(), &binding);
    let reply = deliver_pair(&state3, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let chal = open_challenge(&a3, &reply);
    let digits = expected_code(&invite, a3.public_key(), chal.req_hash, chal.nonce_b);
    let sid = status(&b3).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    crate::node::pair::fail_next_write(&pair_file(&b3, ".pair-finishing.json"));
    assert!(
        !b3.node()
            .request(Request::PairDecide {
                session_id: sid,
                digits,
                also_internet: Some(false),
                name: None,
            })
            .await
            .ok
    );
    assert!(!pair_file(&b3, ".pair-declines.json").exists());
    assert!(
        status(&b3).await["finishing"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(state3.contact(&a3.id()), None);
    b3.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn medium6_one_sided_saved_before_traffic_clears() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("M6_SAVED_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let _invite = make_finishing(&b, &a_id, "m6s-ble1", 115).await;
    pair(
        &b,
        Request::PairSaved {
            public_key: a_id.public_key(),
        },
    )
    .await;
    b.node().state.pair_pass_time(25 * 3600 * 1000);
    let st = status(&b).await;
    assert_eq!(st["one_sided"].as_array().unwrap().len(), 1);
    assert_eq!(st["one_sided"][0]["contact_saved"], true);
    let text = a_id
        .seal(
            b.key,
            Payload::Text {
                sent_at_ms: 0,
                text: "hello".into(),
                reply: None,
            },
        )
        .unwrap();
    let _ = b.node().state.received(text).await;
    assert!(status(&b).await["one_sided"].as_array().unwrap().is_empty());
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn medium7_far_completed_rows_both_sides_and_extra_row_no_contact() {
    let (mut m, mut r, ms, rs) = far_peers(("M7_M", "M7_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    // Maya has a durable completed row with contact_saved=false after her approval.
    let mst = status(&m).await;
    let m_done = mst["completed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["public_key"] == json!(r.key))
        .cloned()
        .expect("Maya far-apart completed row");
    assert_eq!(m_done["state"], "completed");
    assert_eq!(m_done["contact_saved"], false);
    assert_eq!(m_done["also_internet"], true);
    assert_eq!(m_done["match_code"], Value::Null);
    assert_eq!(m_done["digits_visible"], false);
    assert_eq!(m_done["code"].as_str().unwrap().replace(' ', "").len(), 30);
    assert!(m_done["invite_id"].as_str().is_some());
    assert_eq!(m_done["contact"], json!(r.id));

    // Ravi finishes: durable completed row appears, contact_saved=false until pair_saved.
    deliver_control(&rs, &approval, now).await;
    assert!(status(&r).await["completed"].as_array().unwrap().is_empty());
    pair(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    let rst = status(&r).await;
    let r_done = rst["completed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["public_key"] == json!(m.key))
        .cloned()
        .expect("Ravi far-apart completed row");
    assert_eq!(r_done["state"], "completed");
    assert_eq!(r_done["contact_saved"], false);
    assert_eq!(r_done["contact"], json!(m.id));
    assert_eq!(r_done["code"].as_str().unwrap().replace(' ', "").len(), 30);

    // Restart Ravi with empty config and the same store: row survives, saved false.
    let rid = Arc::new(storage::load_identity(&r.dir.0.join("identity.json")).unwrap());
    r.stop().await;
    start_synthetic_b(&mut r, Vec::new()).await;
    let fresh_r =
        TransportStore::new(&r.dir.0.join("pair-internet"), rid).with_pair_ledger(ledger_path(&r));
    r.node().state.attach_internet(fresh_r);
    let rst = status(&r).await;
    assert!(
        rst["completed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["public_key"] == json!(m.key) && row["contact_saved"] == false)
    );
    pair(&r, Request::PairSaved { public_key: m.key }).await;
    pair(&r, Request::PairSaved { public_key: m.key }).await;
    assert!(
        status(&r).await["completed"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["public_key"] != json!(m.key))
    );
    pair(&r, Request::AddContact { public_key: m.key }).await;
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));

    // Maya's row also survives restart until pair_saved.
    let mid = Arc::new(storage::load_identity(&m.dir.0.join("identity.json")).unwrap());
    m.stop().await;
    start_synthetic_b(&mut m, Vec::new()).await;
    let fresh_m =
        TransportStore::new(&m.dir.0.join("pair-internet"), mid).with_pair_ledger(ledger_path(&m));
    m.node().state.attach_internet(fresh_m);
    assert!(
        status(&m).await["completed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["public_key"] == json!(r.key) && row["contact_saved"] == false)
    );
    pair(&m, Request::PairSaved { public_key: r.key }).await;
    assert!(
        status(&m).await["completed"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["public_key"] != json!(r.key))
    );

    // An extra row whose contact was never applied must not make a contact on restart AND must
    // not be shown in pair_status.completed (checked against the internet store).
    let ghost = Identity::generate().unwrap();
    let mut g = Peer::new("M7_GHOST");
    start_synthetic_b(&mut g, Vec::new()).await;
    g.node()
        .state
        .pair_internet_completed_started(ghost.public_key(), [77u8; 32], "Ghost", now)
        .unwrap();
    g.stop().await;
    start_synthetic_b(&mut g, Vec::new()).await;
    assert_eq!(g.node().state.contact(&ghost.id()), None);
    let gst = status(&g).await;
    assert!(
        gst["completed"].as_array().unwrap().is_empty(),
        "unconfirmed far_completed row must never be shown to the app"
    );
    pair(
        &g,
        Request::PairSaved {
            public_key: ghost.public_key(),
        },
    )
    .await;
    assert!(status(&g).await["completed"].as_array().unwrap().is_empty());
    assert_eq!(g.node().state.contact(&ghost.id()), None);
    g.stop().await;
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_a_repair_keeps_unsaved_finishing_restorable() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("LA_B");
    start_synthetic_b(&mut b, Vec::new()).await;
    let state = b.node().state.clone();
    // Normal (non-repair) Finishing, unsaved.
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&state, "la-ble1", 120, DiscoveryLinkKind::Ble);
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
    // Repair scan from the same saved contact replaces it; the unsaved record must stay
    // restorable across a restart.
    let qr2 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite2 = parse_qr(qr2["text"].as_str().unwrap());
    let (ctx2, mut rx2, _h2) = synthetic_link(&state, "la-ble2", 121, DiscoveryLinkKind::Ble);
    let binding2 = *ctx2.binding().as_bytes();
    let (_, _, frame2) = make_request(&a_id, &invite2, nonce(), "Maya", Vec::new(), &binding2);
    let reply2 = deliver_pair(&state, &ctx2, &frame2, &mut rx2, 1)
        .await
        .remove(0);
    assert_eq!(
        Pwp1Frame::decode(&reply2).unwrap().kind,
        PairFrameKind::Confirm
    );
    b.stop().await;
    start_synthetic_b(&mut b, Vec::new()).await;
    assert_eq!(
        b.node().state.contact(&a_id.id()),
        Some(a_id.public_key()),
        "unsaved Finishing must still restore its contact after repair"
    );
    let st = status(&b).await;
    assert_eq!(st["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(st["finishing"][0]["contact_saved"], false);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_b_repair_without_switch_preserves_internet() {
    let (mut a, mut b) = (Peer::new("LB_A"), Peer::new("LB_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let a_store = attach_internet_store(&a).await;
    let b_store = attach_internet_store(&b).await;
    // Initial pairing with internet on.
    let qr = pair(
        &b,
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
            also_internet: Some(true),
        },
    )
    .await;
    wait_for("B incoming", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(true),
            name: None,
        },
    )
    .await;
    wait_for("both bindings active", || async {
        a_store.snapshot(now_secs()).await.unwrap().bindings.len() == 1
            && b_store.snapshot(now_secs()).await.unwrap().bindings.len() == 1
    })
    .await;

    // Repair/re-scan of the saved contact with the switch not shown (None) leaves internet on.
    let qr2 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr2["text"].as_str().unwrap().to_owned(),
            also_internet: None,
        },
    )
    .await;
    wait_for("repair completes without revoke", || async {
        let st = status(&a).await;
        st["completed"]
            .as_array()
            .is_some_and(|rows| rows.len() == 2)
    })
    .await;
    assert_eq!(
        a_store.snapshot(now_secs()).await.unwrap().bindings.len(),
        1
    );
    assert_eq!(
        b_store.snapshot(now_secs()).await.unwrap().bindings.len(),
        1
    );
    assert!(!pair_file(&a, ".pair-declines.json").exists());

    // Explicit off on a saved-contact repair is respected and revokes the internet binding.
    let qr3 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr3["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("explicit off revokes A binding", || async {
        a_store
            .snapshot(now_secs())
            .await
            .unwrap()
            .bindings
            .is_empty()
    })
    .await;
    assert!(
        a_store
            .snapshot(now_secs())
            .await
            .unwrap()
            .stopped
            .contains(&b.key)
    );
    // B was never shown the switch on its repair path, so its side is unchanged.
    assert_eq!(
        b_store.snapshot(now_secs()).await.unwrap().bindings.len(),
        1
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_c_saved_a_completed_reacks_late_retry() {
    let (mut a, mut b) = (Peer::new("LC_A"), Peer::new("LC_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let qr = pair(
        &b,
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
    wait_for("B incoming", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Drop A's PairAck send to simulate the last ack being lost.
    a.node().state.pair_drop_next_send();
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
    wait_for("A completed", || async {
        status(&a).await["completed"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1)
    })
    .await;
    // B saved before the ack arrived, so a Finishing row remains waiting for the retry.
    pair(&b, Request::PairSaved { public_key: a.key }).await;
    sleep(Duration::from_millis(100)).await;
    let bst = status(&b).await;
    assert_eq!(bst["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(bst["finishing"][0]["contact_saved"], true);
    // A saves: the record is hidden from pair_status but kept for answering the late retry.
    pair(&a, Request::PairSaved { public_key: b.key }).await;
    assert!(status(&a).await["completed"].as_array().unwrap().is_empty());
    let file: Value =
        serde_json::from_slice(&std::fs::read(pair_file(&a, ".pair-pending.json")).unwrap())
            .unwrap();
    assert!(
        file["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["state"] == "completed" && entry["contact_saved"] == true)
    );
    // B retries PairConfirm; A must re-ack from the saved record and clear B's Finishing.
    b.node().state.pair_pass_time(11_000);
    b.node().state.pair_tick_now().await;
    wait_for("B Finishing cleared by re-ack", || async {
        status(&b).await["finishing"].as_array().unwrap().is_empty()
    })
    .await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_d_one_sided_not_counted_against_limit() {
    let identities: Vec<Identity> = (0..9).map(|_| Identity::generate().unwrap()).collect();
    let contacts: Vec<PublicKey> = identities.iter().map(Identity::public_key).collect();
    let mut b = Peer::new("LD_B");
    start_synthetic_b(&mut b, contacts).await;
    // One one-sided row (25 h without ack).
    make_finishing_entry(&b, &identities[0], "ld-ble0", 130).await;
    b.node().state.pair_pass_time(25 * 3600 * 1000);
    assert_eq!(status(&b).await["one_sided"].as_array().unwrap().len(), 1);
    // Seven active Finishing records are allowed...
    for (i, a) in identities.iter().enumerate().take(8).skip(1) {
        make_finishing_entry(&b, a, &format!("ld-ble{i}"), 130 + i as u8).await;
    }
    assert_eq!(status(&b).await["finishing"].as_array().unwrap().len(), 7);
    // ...and the 8th active one is allowed too because one_sided has its own bound.
    make_finishing_entry(&b, &identities[8], "ld-ble8", 140).await;
    let st = status(&b).await;
    assert_eq!(st["finishing"].as_array().unwrap().len(), 8);
    assert_eq!(st["one_sided"].as_array().unwrap().len(), 1);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_e_used_marks_survive_clock_jump_and_caps() {
    use crate::node::pair::{
        LedgerKind, ledger_consume_for_internet, ledger_entry, ledger_register_qr,
    };
    // Clock jump: a used mark is not purged before its own expiry on a non-jumped clock; after
    // a forward jump it is kept rather than purged.
    let b = Peer::new("LE_JUMP");
    let path = ledger_path(&b);
    let now = 1_900_000_000_000u64;
    let used = [21u8; 32];
    ledger_register_qr(
        &path,
        b.key,
        used,
        LedgerKind::OnScreen,
        now,
        now + 60_000,
        now + 120_000,
        now,
        0,
    )
    .unwrap();
    ledger_consume_for_internet(&path, b.key, used, "req", now, now, 0).unwrap();
    // Jump forward one hour (> MAX_CLOCK_JUMP_MS and > expiry), signalled by jump_mark.
    let jumped = now + 3_600_000;
    ledger_register_qr(
        &path,
        b.key,
        [22u8; 32],
        LedgerKind::RemoteOnly,
        jumped,
        jumped + 86_400_000,
        0,
        jumped,
        jumped,
    )
    .unwrap();
    assert!(
        ledger_entry(&path, b.key, used, jumped + 1, jumped)
            .unwrap()
            .is_some(),
        "used mark purged by clock jump"
    );

    // Normal (non-jumped) clock: kept before expiry, purged only at/after it.
    let b2 = Peer::new("LE_NORMAL");
    let path2 = ledger_path(&b2);
    let now2 = 1_900_100_000_000u64;
    let used2 = [23u8; 32];
    ledger_register_qr(
        &path2,
        b2.key,
        used2,
        LedgerKind::OnScreen,
        now2,
        now2 + 60_000,
        now2 + 120_000,
        now2,
        0,
    )
    .unwrap();
    ledger_consume_for_internet(&path2, b2.key, used2, "req", now2, now2, 0).unwrap();
    assert!(
        ledger_entry(&path2, b2.key, used2, now2 + 30_000, 0)
            .unwrap()
            .is_some()
    );
    assert!(
        ledger_entry(&path2, b2.key, used2, now2 + 60_001, 0)
            .unwrap()
            .is_none()
    );

    // Caps evict unused entries first; used marks last.
    let b3 = Peer::new("LE_CAP");
    let path3 = ledger_path(&b3);
    let now3 = 1_900_200_000_000u64;
    let used3 = [255u8; 32];
    ledger_register_qr(
        &path3,
        b3.key,
        used3,
        LedgerKind::RemoteOnly,
        now3,
        now3 + 86_400_000,
        0,
        now3,
        0,
    )
    .unwrap();
    ledger_consume_for_internet(&path3, b3.key, used3, "req", now3, now3, 0).unwrap();
    for i in 0..127u16 {
        let mut id = [0u8; 32];
        id[0] = i as u8;
        id[1] = (i >> 8) as u8;
        id[31] = 0x5a;
        ledger_register_qr(
            &path3,
            b3.key,
            id,
            LedgerKind::RemoteOnly,
            now3,
            now3 + 86_400_000,
            0,
            now3,
            0,
        )
        .unwrap();
    }
    ledger_register_qr(
        &path3,
        b3.key,
        [254u8; 32],
        LedgerKind::RemoteOnly,
        now3,
        now3 + 86_400_000,
        0,
        now3,
        0,
    )
    .unwrap();
    assert!(
        ledger_entry(&path3, b3.key, used3, now3, 0)
            .unwrap()
            .is_some(),
        "used mark evicted before unused entries"
    );
    assert!(
        ledger_entry(&path3, b3.key, [254u8; 32], now3, 0)
            .unwrap()
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_f_finish_receipt_clears_maya_banner_via_internet_path() {
    let (mut m, mut r, ms, rs) = far_peers(("LF_M", "LF_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    let invite_id = ms.finishing_internet_rows(now).await.unwrap()[0].invite_id;
    deliver_control(&rs, &approval, now).await;
    pair(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert_eq!(
        status(&m).await["finishing_internet"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let r_id = storage::load_identity(&r.dir.0.join("identity.json")).unwrap();
    let receipt = r_id
        .seal(
            m.key,
            Payload::Receipt {
                message_id: crate::node::pair::finish_receipt_id(invite_id),
            },
        )
        .unwrap();
    // This is the internet receive path (where a random receipt id with no target is dropped).
    m.node().state.receive_internet(receipt).await.unwrap();
    wait_for("Maya FinishingInternet cleared over internet", || async {
        status(&m).await["finishing_internet"]
            .as_array()
            .is_some_and(|rows| rows.is_empty())
    })
    .await;
    let done = m
        .events_named("pair_completed")
        .into_iter()
        .find(|e| e["details"]["kind"] == "internet_finished")
        .expect("Maya internet_finished event");
    assert_eq!(done["details"]["via"], "receipt");
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_m2_wall_jump_keeps_finishing_retry() {
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("LM2_B");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let _invite = make_finishing(&b, &a_id, "lm2-ble", 150).await;
    let state = b.node().state.clone();
    // Jump forward 25 h (> 24 h INVITE_LIFETIME_MS) without advancing monotonic time:
    // without jump_mark() protection this immediately turns Finishing into one_sided and stops retries.
    b.node().state.pair_set_wall_skew(25 * 3600 * 1000);
    let st = status(&b).await;
    assert_eq!(st["finishing"].as_array().unwrap().len(), 1);
    assert!(st["one_sided"].as_array().unwrap().is_empty());
    // The retry timer restart also keeps retries working after the jump.
    let (ctx, mut rx, _h) = synthetic_link(&state, "lm2-ble2", 151, DiscoveryLinkKind::Ble);
    let _ = ctx;
    b.node().state.pair_pass_time(11_000);
    b.node().state.pair_tick_now().await;
    let retry = timeout(Duration::from_secs(3), read_frame(&mut rx))
        .await
        .expect("finishing retry after wall jump");
    assert_eq!(
        Pwp1Frame::decode(&retry).unwrap().kind,
        PairFrameKind::Confirm
    );
    b.stop().await;
}

/// Regression for the M3 block-lock deadlock: repair/re-scan of a saved contact with the
/// internet switch omitted (None) used to call internet_saved_contact() while already holding
/// the block-list lock in pair_on_confirm. Runs the scenario on a separate OS thread with a
/// hard receive timeout so a regression fails the test instead of hanging the suite.
#[test]
fn deadlock_regression_repair_omitted_switch_bounded() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();
        let outcome = rt.block_on(async {
            match tokio::time::timeout(Duration::from_secs(8), async {
                let (mut a, mut b) = (Peer::new("DL_A"), Peer::new("DL_B"));
                start_pair_peer(&mut a, &b, Vec::new()).await;
                start_pair_peer(&mut b, &a, Vec::new()).await;
                let a_store = attach_internet_store(&a).await;
                let b_store = attach_internet_store(&b).await;
                let qr = pair(
                    &b,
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
                        also_internet: Some(true),
                    },
                )
                .await;
                wait_for("DL B incoming", || async {
                    status(&b).await["incoming"].is_object()
                })
                .await;
                let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
                let digits = ast["outgoing"]["match_code"]
                    .as_str()
                    .unwrap()
                    .replace(' ', "");
                let sid = status(&b).await["incoming"]["session_id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                pair(
                    &b,
                    Request::PairDecide {
                        session_id: sid,
                        digits,
                        also_internet: Some(true),
                        name: None,
                    },
                )
                .await;
                wait_for("DL bindings", || async {
                    a_store.snapshot(now_secs()).await.unwrap().bindings.len() == 1
                        && b_store.snapshot(now_secs()).await.unwrap().bindings.len() == 1
                })
                .await;
                // The deadlocking path: saved contact re-scan with the switch left out.
                let qr2 = pair(
                    &b,
                    Request::PairQrCreate {
                        internet_invite: None,
                    },
                )
                .await;
                pair(
                    &a,
                    Request::PairScan {
                        source: PairSource::Camera,
                        text: qr2["text"].as_str().unwrap().to_owned(),
                        also_internet: None,
                    },
                )
                .await;
                wait_for("DL repair completes", || async {
                    status(&a).await["completed"]
                        .as_array()
                        .is_some_and(|rows| rows.len() == 2)
                })
                .await;
                assert_eq!(
                    a_store.snapshot(now_secs()).await.unwrap().bindings.len(),
                    1
                );
                a.stop().await;
                b.stop().await;
            })
            .await
            {
                Ok(()) => None,
                Err(_) => Some("inner timeout"),
            }
        });
        let _ = tx.send(outcome);
    });
    match rx.recv_timeout(Duration::from_secs(14)) {
        Ok(None) => {}
        Ok(Some(reason)) => panic!("repair/re-scan with switch omitted failed: {reason}"),
        Err(_) => panic!("repair/re-scan with switch omitted deadlocked the node"),
    }
}

/// Regression for the hang in `an_hour_out_of_reach_reads_no_session` (AB-BA deadlock between
/// `add_contact` holding `blocks -> contacts.write()` and `check_contacts` holding
/// `contacts.read() -> is_blocked()/is_scoped_sender()`). Also checks concurrent `AddContact`
/// and `ContactBlock` leave `blocks` held only for the check + insert without re-opening the
/// block race. Runs on a separate OS thread with a hard 10 s receive timeout.
#[test]
fn finding0_add_contact_vs_check_contacts_no_deadlock() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();
        let outcome = rt.block_on(async {
            match timeout(Duration::from_secs(10), async {
                let mut b = Peer::new("F0_DEADLOCK");
                start_synthetic_b(&mut b, Vec::new()).await;
                let state = b.node().state.clone();
                let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let checker_state = state.clone();
                let checker_stop = stop_flag.clone();
                let checker = tokio::task::spawn_blocking(move || {
                    let mut calls = 0usize;
                    while !checker_stop.load(Ordering::Relaxed) {
                        let _ = checker_state.check_contacts();
                        calls += 1;
                    }
                    calls
                });
                let mut peers = Vec::new();
                for _ in 0..40 {
                    let id = Identity::generate().unwrap();
                    peers.push(id.public_key());
                    pair(
                        &b,
                        Request::AddContact {
                            public_key: id.public_key(),
                        },
                    )
                    .await;
                }
                // Interleave concurrent AddContact + ContactBlock against check_contacts.
                for key in peers.iter().take(10) {
                    let r = b
                        .node()
                        .request(Request::ContactBlock {
                            contact: key.node_id(),
                        })
                        .await;
                    assert!(r.ok, "block failed: {:?}", r.error);
                    let r2 = b
                        .node()
                        .request(Request::AddContact { public_key: *key })
                        .await;
                    assert!(r2.ok, "add_contact failed: {:?}", r2.error);
                }
                stop_flag.store(true, Ordering::Relaxed);
                let calls = timeout(Duration::from_secs(10), checker)
                    .await
                    .expect("checker join timeout")
                    .expect("checker panicked");
                assert!(calls > 0);
                // Blocked keys stay blocked even after a concurrent/subsequent AddContact.
                let blocks = pair(&b, Request::ContactBlocks).await;
                for key in peers.iter().take(10) {
                    assert!(
                        blocks["blocked"]
                            .as_array()
                            .unwrap()
                            .contains(&json!(key.node_id()))
                    );
                }
                b.stop().await;
            })
            .await
            {
                Ok(()) => None,
                Err(_) => Some("inner 10 s timeout"),
            }
        });
        let _ = tx.send(outcome);
    });
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(None) => {}
        Ok(Some(reason)) => panic!("add_contact vs check_contacts failed: {reason}"),
        Err(_) => panic!("add_contact vs check_contacts deadlocked"),
    }
}

/// Decision 1 regression: normal expiry past 2 min works (not mistaken for a clock jump),
/// monotonic-anchored jump_mark() preserves consumed marks without freezing saved_wall_ms,
/// eviction follows expired -> unused -> revoked unconsumed (oldest first), and a ledger full
/// of unexpired consumed marks refuses new codes with `too_many_pairings` without evicting any.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding1_ledger_normal_expiry_and_consumed_never_evicted() {
    use crate::node::pair::{
        LedgerKind, LedgerState, ledger_consume_for_internet, ledger_entry, ledger_register_qr,
    };

    // Part A: normal expiry > 2 min (MAX_CLOCK_JUMP_MS) expires cleanly when jump_mark == 0.
    let b = Peer::new("F1_EXPIRY");
    let path = ledger_path(&b);
    let now = 1_900_500_000_000u64;
    let id_a = [31u8; 32];
    ledger_register_qr(
        &path,
        b.key,
        id_a,
        LedgerKind::RemoteOnly,
        now,
        now + 600_000,
        0,
        now,
        0,
    )
    .unwrap();
    ledger_consume_for_internet(&path, b.key, id_a, "req-a", now, now, 0).unwrap();
    assert!(
        ledger_entry(&path, b.key, id_a, now + 660_000, 0)
            .unwrap()
            .is_none(),
        "entry expired 11 min after save must be purged on a normal clock"
    );

    // Part B: monotonic-anchored jump preserves a consumed mark, and advancing real time
    // afterward lets it expire (saved_wall_ms is never frozen).
    let mut node_b = Peer::new("F1_JUMP_NODE");
    start_synthetic_b(&mut node_b, Vec::new()).await;
    let qr = pair(
        &node_b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let consumed_id: [u8; 32] = hex::decode(qr["invite_id"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let now_ms = crate::outbox::now_ms().unwrap();
    ledger_consume_for_internet(
        &ledger_path(&node_b),
        node_b.key,
        consumed_id,
        "req-jump",
        now_ms,
        now_ms,
        node_b.node().state.pair_jump_mark(),
    )
    .unwrap();
    // Forward 25 h wall jump without monotonic advance -> jump_mark() detects it.
    node_b.node().state.pair_set_wall_skew(25 * 3600 * 1000);
    let _qr2 = pair(
        &node_b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let jump_mark = node_b.node().state.pair_jump_mark();
    assert!(jump_mark > 0);
    let jumped_now = now_ms + 25 * 3600 * 1000;
    let kept = ledger_entry(
        &ledger_path(&node_b),
        node_b.key,
        consumed_id,
        jumped_now + 1000,
        jump_mark,
    )
    .unwrap();
    assert!(
        kept.is_some(),
        "consumed mark must survive forward wall jump"
    );
    // Second consume on same invite id still refused.
    assert!(
        ledger_consume_for_internet(
            &ledger_path(&node_b),
            node_b.key,
            consumed_id,
            "req-replay",
            jumped_now,
            jumped_now,
            jump_mark,
        )
        .is_err()
    );
    // Advance real time (both mono and wall) by 25 h: no new jump, so consumed mark now expires.
    node_b.node().state.pair_pass_time(25 * 3600 * 1000);
    let after_real = jumped_now + 25 * 3600 * 1000;
    assert!(
        ledger_entry(
            &ledger_path(&node_b),
            node_b.key,
            consumed_id,
            after_real + 5_000,
            node_b.node().state.pair_jump_mark(),
        )
        .unwrap()
        .is_none(),
        "consumed mark must expire once real time passes after jump (saved_wall_ms not frozen)"
    );
    node_b.stop().await;

    // Part C: eviction priority (unused before revoked-unconsumed, oldest first) and refusal
    // with `too_many_pairings` when all 128 entries are unexpired consumed marks.
    let mut c = Peer::new("F1_CAP");
    start_synthetic_b(&mut c, Vec::new()).await;
    let store = attach_internet_store(&c).await;
    let c_path = ledger_path(&c);
    let base = crate::outbox::now_ms().unwrap();
    let exp = base + 86_400_000;

    // Fill 126 unexpired consumed + 1 older revoked-unconsumed + 1 newer active-unused = 128.
    for i in 0..126u8 {
        let id = [i; 32];
        ledger_register_qr(
            &c_path,
            c.key,
            id,
            LedgerKind::RemoteOnly,
            base + i as u64,
            exp,
            0,
            base,
            0,
        )
        .unwrap();
        ledger_consume_for_internet(&c_path, c.key, id, "req", base, base, 0).unwrap();
    }
    let revoked_id = [200u8; 32];
    let unused_id = [201u8; 32];
    // Register revoked_id (older created_at), then replace it via OnScreen registration so it
    // becomes Revoked (never consumed), while unused_id is Active (newer created_at).
    ledger_register_qr(
        &c_path,
        c.key,
        revoked_id,
        LedgerKind::OnScreen,
        base + 1,
        exp,
        base + 120_000,
        base,
        0,
    )
    .unwrap();
    ledger_register_qr(
        &c_path,
        c.key,
        unused_id,
        LedgerKind::OnScreen,
        base + 500,
        exp,
        base + 120_000,
        base,
        0,
    )
    .unwrap();
    assert_eq!(
        ledger_entry(&c_path, c.key, revoked_id, base, 0)
            .unwrap()
            .unwrap()
            .state,
        LedgerState::Revoked
    );
    assert_eq!(
        ledger_entry(&c_path, c.key, unused_id, base, 0)
            .unwrap()
            .unwrap()
            .state,
        LedgerState::Active
    );
    // Registering a RemoteOnly entry when full must evict unused_id BEFORE revoked_id.
    let extra1 = [202u8; 32];
    ledger_register_qr(
        &c_path,
        c.key,
        extra1,
        LedgerKind::RemoteOnly,
        base + 600,
        exp,
        0,
        base,
        0,
    )
    .unwrap();
    assert!(
        ledger_entry(&c_path, c.key, unused_id, base, 0)
            .unwrap()
            .is_none(),
        "unused Active entry must be evicted before revoked-unconsumed"
    );
    assert!(
        ledger_entry(&c_path, c.key, revoked_id, base, 0)
            .unwrap()
            .is_some(),
        "revoked-unconsumed must be kept when an unused entry can be evicted"
    );
    // Consume extra1, then register extra2 -> now only revoked_id is evictable, so it goes.
    ledger_consume_for_internet(&c_path, c.key, extra1, "req", base, base, 0).unwrap();
    let extra2 = [203u8; 32];
    ledger_register_qr(
        &c_path,
        c.key,
        extra2,
        LedgerKind::RemoteOnly,
        base + 700,
        exp,
        0,
        base,
        0,
    )
    .unwrap();
    assert!(
        ledger_entry(&c_path, c.key, revoked_id, base, 0)
            .unwrap()
            .is_none()
    );
    // Consume extra2: all 128 entries are now unexpired Consumed marks.
    ledger_consume_for_internet(&c_path, c.key, extra2, "req", base, base, 0).unwrap();

    // Both pair_qr_create and pair_share_link_create must refuse with `too_many_pairings`
    // and never evict any of the 128 consumed marks.
    let err_qr = pair_err(
        &c,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    assert!(err_qr.contains("too_many_pairings"), "{err_qr}");
    let err_link = pair_err(&c, Request::PairShareLinkCreate { note: None }).await;
    assert!(err_link.contains("too_many_pairings"), "{err_link}");
    // The temporary internet invite created by pair_share_link_create was revoked on failure.
    assert!(
        store.invites(now_secs()).await.unwrap().is_empty(),
        "failed share link must revoke its newly created internet invite"
    );
    for i in 0..126u8 {
        assert!(
            ledger_entry(&c_path, c.key, [i; 32], base, 0)
                .unwrap()
                .is_some(),
            "consumed mark {i} was evicted"
        );
    }
    assert!(
        ledger_entry(&c_path, c.key, extra1, base, 0)
            .unwrap()
            .is_some()
    );
    assert!(
        ledger_entry(&c_path, c.key, extra2, base, 0)
            .unwrap()
            .is_some()
    );
    c.stop().await;
}

/// Decision 2 regression: tri-state `internet_choice` on FinishingEntry, legacy files without the
/// field trigger no startup decline, repair of an unsaved internet-ON Finishing keeps internet ON,
/// and two consecutive repairs of a saved contact keep `repair: true` without turning restorable
/// or changing internet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding2_tristate_internet_choice_and_double_repair() {
    // Part A + C: pair A and B with internet ON (unsaved on B), repair scan from A, restart B ->
    // A stays restored AND B's internet binding stays active (no spurious decline).
    let (mut a, mut b) = (Peer::new("F2_A"), Peer::new("F2_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let a_store = attach_internet_store(&a).await;
    let b_store = attach_internet_store(&b).await;
    let qr = pair(
        &b,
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
            also_internet: Some(true),
        },
    )
    .await;
    wait_for("F2 B incoming", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(true),
            name: None,
        },
    )
    .await;
    wait_for("F2 both bindings", || async {
        a_store.snapshot(now_secs()).await.unwrap().bindings.len() == 1
            && b_store.snapshot(now_secs()).await.unwrap().bindings.len() == 1
    })
    .await;
    // B has NOT called pair_saved yet. A does a repair scan on B's new QR.
    let qr2 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr2["text"].as_str().unwrap().to_owned(),
            also_internet: None,
        },
    )
    .await;
    wait_for("F2 repair completes", || async {
        status(&a).await["completed"]
            .as_array()
            .is_some_and(|rows| rows.len() == 2)
    })
    .await;
    // Restart B with empty contacts + same internet store: A must be restored AND binding kept.
    let b_id = Arc::new(storage::load_identity(&b.dir.0.join("identity.json")).unwrap());
    b.stop().await;
    start_synthetic_b(&mut b, Vec::new()).await;
    let b_store2 = TransportStore::new(&b.dir.0.join("pair-internet"), b_id.clone())
        .with_pair_ledger(ledger_path(&b));
    b.node().state.attach_internet(b_store2.clone());
    sleep(Duration::from_millis(200)).await;
    assert_eq!(b.node().state.contact(&a.id), Some(a.key));
    assert!(
        !pair_file(&b, ".pair-declines.json").exists(),
        "repair of unsaved internet-ON Finishing must not add a decline"
    );
    assert_eq!(
        b_store2.snapshot(now_secs()).await.unwrap().bindings.len(),
        1
    );

    // Part A2: PairDecide(also_internet: None) for a saved contact + restart keeps binding ON.
    // Restart B without A in contacts so incoming session opens, then AddContact(A), then Decide(None).
    b.stop().await;
    let _ = std::fs::remove_file(pair_file(&b, ".pair-finishing.json"));
    start_synthetic_b(&mut b, Vec::new()).await;
    let b_store3 = TransportStore::new(&b.dir.0.join("pair-internet"), b_id.clone())
        .with_pair_ledger(ledger_path(&b));
    b.node().state.attach_internet(b_store3.clone());
    let a_id = storage::load_identity(&a.dir.0.join("identity.json")).unwrap();
    let qr3 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let inv3 = parse_qr(qr3["text"].as_str().unwrap());
    let b_state = b.node().state.clone();
    let (ctx, mut rx, _h) = synthetic_link(&b_state, "f2-ble1", 160, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&a_id, &inv3, nonce(), "A", Vec::new(), &binding);
    let reply = deliver_pair(&b_state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    let chal = open_challenge(&a_id, &reply);
    let d3 = expected_code(&inv3, a_id.public_key(), chal.req_hash, chal.nonce_b);
    let sid3 = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pair(&b, Request::AddContact { public_key: a.key }).await;
    pair(
        &b,
        Request::PairDecide {
            session_id: sid3,
            digits: d3,
            also_internet: None,
            name: None,
        },
    )
    .await;
    // Finishing file has no `internet_choice` (None); restarting B must decline nothing.
    let fin_json: Value =
        serde_json::from_slice(&std::fs::read(pair_file(&b, ".pair-finishing.json")).unwrap())
            .unwrap();
    assert!(fin_json["entries"][0].get("internet_choice").is_none());
    b.stop().await;
    start_synthetic_b(&mut b, vec![a.key]).await;
    let b_store4 = TransportStore::new(&b.dir.0.join("pair-internet"), b_id.clone())
        .with_pair_ledger(ledger_path(&b));
    b.node().state.attach_internet(b_store4.clone());
    sleep(Duration::from_millis(200)).await;
    assert!(!pair_file(&b, ".pair-declines.json").exists());
    assert_eq!(
        b_store4.snapshot(now_secs()).await.unwrap().bindings.len(),
        1
    );

    // Part B: legacy 47705409 Finishing JSON (no `internet_choice` field, `also_internet: false`,
    // `repair: false`) loads cleanly and triggers NO startup decline.
    {
        let mut fin: Value =
            serde_json::from_slice(&std::fs::read(pair_file(&b, ".pair-finishing.json")).unwrap())
                .unwrap();
        fin["entries"][0]
            .as_object_mut()
            .unwrap()
            .remove("internet_choice");
        fin["entries"][0]["also_internet"] = json!(false);
        fin["entries"][0]["repair"] = json!(false);
        std::fs::write(
            pair_file(&b, ".pair-finishing.json"),
            serde_json::to_vec(&fin).unwrap(),
        )
        .unwrap();
    }
    b.stop().await;
    start_synthetic_b(&mut b, vec![a.key]).await;
    let b_store5 = TransportStore::new(&b.dir.0.join("pair-internet"), b_id.clone())
        .with_pair_ledger(ledger_path(&b));
    b.node().state.attach_internet(b_store5.clone());
    sleep(Duration::from_millis(200)).await;
    assert!(b.events_named("pair_state_error").is_empty());
    assert!(!pair_file(&b, ".pair-declines.json").exists());
    assert_eq!(
        b_store5.snapshot(now_secs()).await.unwrap().bindings.len(),
        1
    );

    // Part D: two consecutive repairs of a saved contact keep `repair: true`, never become
    // restorable on empty-config restart, and never decline internet.
    pair(&b, Request::PairSaved { public_key: a.key }).await;
    let _ = std::fs::remove_file(pair_file(&b, ".pair-finishing.json"));
    make_finishing_entry(&b, &a_id, "f2-rep1", 161).await;
    make_finishing_entry(&b, &a_id, "f2-rep2", 162).await;
    let fin2: Value =
        serde_json::from_slice(&std::fs::read(pair_file(&b, ".pair-finishing.json")).unwrap())
            .unwrap();
    assert_eq!(fin2["entries"][0]["repair"], true);
    assert!(fin2["entries"][0].get("internet_choice").is_none());
    b.stop().await;
    start_synthetic_b(&mut b, Vec::new()).await;
    let b_store6 =
        TransportStore::new(&b.dir.0.join("pair-internet"), b_id).with_pair_ledger(ledger_path(&b));
    b.node().state.attach_internet(b_store6.clone());
    sleep(Duration::from_millis(200)).await;
    assert_eq!(
        b.node().state.contact(&a.id),
        None,
        "double repair of saved contact must never turn into a restorable record"
    );
    assert!(!pair_file(&b, ".pair-declines.json").exists());
    assert_eq!(
        b_store6.snapshot(now_secs()).await.unwrap().bindings.len(),
        1
    );
    a.stop().await;
    b.stop().await;
}

/// Decision 3 regression: corrupt `.pair-pending.json` still runs every remaining forget step;
/// internet failure keeps `.pair-forgotten.json` until `internet_revoke` succeeds; `pair_status`
/// and `replace_internet_pins` omit blocked/forgotten keys; startup sweep finishes interrupted
/// cleanup and clears the marker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding3_forget_partial_failure_hiding_and_startup_sweep() {
    // Part A: corrupt .pair-pending.json still cleans .pair-finishing.json, .pair-declines.json
    // and internet store, returns the first error, and keeps .pair-forgotten.json.
    let a_id = Identity::generate().unwrap();
    let mut b = Peer::new("F3_PARTA");
    start_synthetic_b(&mut b, vec![a_id.public_key()]).await;
    let _store = attach_internet_store(&b).await;
    make_finishing_entry(&b, &a_id, "f3-ble1", 170).await;
    b.node()
        .state
        .pair_seed_decline_for_test(a_id.public_key())
        .unwrap();
    std::fs::write(pair_file(&b, ".pair-pending.json"), b"{corrupt").unwrap();
    let err = pair_err(&b, Request::ContactForget { contact: a_id.id() }).await;
    assert!(!err.is_empty());
    assert!(
        !pair_file(&b, ".pair-finishing.json").exists(),
        "corrupt pending must not skip finishing cleanup"
    );
    assert!(
        !pair_file(&b, ".pair-declines.json").exists(),
        "corrupt pending must not skip declines cleanup"
    );
    assert!(
        pair_file(&b, ".pair-forgotten.json").exists(),
        "forgotten marker must stay while any cleanup step failed"
    );
    b.stop().await;

    // Part B: failed internet cleanup keeps `.pair-forgotten.json`, hides rows from pair_status,
    // prevents replace_internet_pins from re-pinning, and startup sweep finishes cleanup.
    let (mut m, mut r, ms, rs) = far_peers(("F3_M", "F3_R")).await;
    let now = now_secs();
    let _approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    assert_eq!(
        status(&m).await["finishing_internet"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Corrupt Maya's internet authorization file temporarily so internet cleanup fails.
    let auth_path = m
        .dir
        .0
        .join("pair-internet")
        .join(hex::encode(m.id.as_bytes()))
        .join("authorization");
    let saved_auth = std::fs::read(&auth_path).unwrap();
    std::fs::write(&auth_path, b"corrupt-auth").unwrap();
    let err = pair_err(&m, Request::ContactForget { contact: r.id }).await;
    assert!(!err.is_empty());
    assert!(
        pair_file(&m, ".pair-forgotten.json").exists(),
        "forgotten marker must remain when internet cleanup failed"
    );
    // Restore the authorization file (transient I/O recovered) before restart.
    std::fs::write(&auth_path, &saved_auth).unwrap();
    // pair_status must omit the forgotten key from finishing_internet and completed.
    let st = status(&m).await;
    assert!(st["finishing_internet"].as_array().unwrap().is_empty());
    assert!(st["completed"].as_array().unwrap().is_empty());
    // replace_internet_pins must omit forgotten keys (verify with a fresh unpinned key marked
    // forgotten on the same node).
    let x = Identity::generate().unwrap();
    m.node().state.pair_mark_forgotten(x.id()).unwrap();
    m.node().state.replace_internet_pins(vec![x.public_key()]);
    assert_eq!(
        m.node().state.contact(&x.id()),
        None,
        "replace_internet_pins must never pin a forgotten key"
    );
    // Restart Maya with empty contacts and re-attach the restored internet store: startup sweep
    // finishes revoking r (and x) and removes .pair-forgotten.json.
    let mid = Arc::new(storage::load_identity(&m.dir.0.join("identity.json")).unwrap());
    m.stop().await;
    start_synthetic_b(&mut m, Vec::new()).await;
    let fresh_m =
        TransportStore::new(&m.dir.0.join("pair-internet"), mid).with_pair_ledger(ledger_path(&m));
    m.node().state.attach_internet(fresh_m.clone());
    wait_for(
        "startup sweep clears forgotten marker and revokes binding",
        || async {
            !pair_file(&m, ".pair-forgotten.json").exists()
                && fresh_m
                    .snapshot(now_secs())
                    .await
                    .is_ok_and(|snap| snap.bindings.is_empty())
        },
    )
    .await;
    assert_eq!(m.node().state.contact(&r.id), None);
    assert!(
        status(&m).await["finishing_internet"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    m.stop().await;
    r.stop().await;
}

/// Decision 4 regression: failed `request_approve` save rolls back `far_completed`, and
/// `pair_status` verifies `far_completed` rows against the internet store so an unapproved/
/// un-finished extra row is never shown to the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding4_far_completed_rollback_and_store_verification() {
    let (mut m, mut r, ms, rs) = far_peers(("F4_M", "F4_R")).await;
    let now = now_secs();
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let invite_id: [u8; 32] = hex::decode(link["invite_id"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let intro = rs
        .invite_accept(
            link["text"].as_str().unwrap(),
            m.key,
            vec![RELAY.to_owned()],
            now,
        )
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let reqs = ms.requests(now).await.unwrap();
    assert_eq!(reqs.len(), 1);
    let req_id = reqs[0].id;

    // Part A: force authorization.tmp save failure during request_approve -> must fail and roll
    // back far_completed cleanly.
    let tmp_dir = m
        .dir
        .0
        .join("pair-internet")
        .join(hex::encode(m.id.as_bytes()))
        .join("authorization.tmp");
    std::fs::create_dir(&tmp_dir).unwrap();
    let res = ms.request_approve(req_id, now).await;
    std::fs::remove_dir(&tmp_dir).unwrap();
    assert!(
        res.is_err(),
        "request_approve must fail when store save fails"
    );
    assert!(
        !pair_file(&m, ".pair-pending.json").exists(),
        "failed request_approve must roll back far_completed"
    );
    assert!(status(&m).await["completed"].as_array().unwrap().is_empty());

    // Part B: an extra far_completed row while Maya's request is still unapproved is hidden.
    m.node()
        .state
        .pair_internet_completed_started(r.key, invite_id, "Ravi", now)
        .unwrap();
    assert!(
        status(&m).await["completed"].as_array().unwrap().is_empty(),
        "unapproved far_completed row must be hidden by pair_status"
    );
    m.node()
        .state
        .pair_internet_completed_remove(r.key, invite_id)
        .unwrap();

    // Now approve legitimately on Maya -> Maya's row IS confirmed and shown.
    let approval = ms.request_approve(req_id, now).await.unwrap();
    assert_eq!(status(&m).await["completed"].as_array().unwrap().len(), 1);

    // On Ravi: deliver Approval (ReadyToFinishInternet, NOT finished yet). An extra far_completed
    // row on Ravi must be hidden until internet_pending_finish succeeds.
    deliver_control(&rs, &approval, now).await;
    r.node()
        .state
        .pair_internet_completed_started(m.key, invite_id, "Maya", now)
        .unwrap();
    assert!(
        status(&r).await["completed"].as_array().unwrap().is_empty(),
        "far_completed row must be hidden while Ravi is still ReadyToFinishInternet"
    );
    pair(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert_eq!(
        status(&r).await["completed"].as_array().unwrap().len(),
        1,
        "confirmed far_completed row must show after internet_pending_finish"
    );
    m.stop().await;
    r.stop().await;
}

/// Decision 5 regression: saved+acked Completed ack-cache rows are evicted oldest-first when the
/// 8-scan limit is reached, so a 9th scan succeeds while unsaved Completed rows stay protected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding5_ninth_scan_evicts_saved_completed_ack_cache() {
    let (mut a, mut b) = (Peer::new("F5_A"), Peer::new("F5_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;

    // Complete 8 pairings on A, marking the first 7 saved+acked and leaving #8 unsaved.
    let mut first_invite = String::new();
    let mut unsaved_invite = String::new();
    for idx in 0..8 {
        let qr = pair(
            &b,
            Request::PairQrCreate {
                internet_invite: None,
            },
        )
        .await;
        let inv_id = qr["invite_id"].as_str().unwrap().to_owned();
        if idx == 0 {
            first_invite = inv_id.clone();
        }
        if idx == 7 {
            unsaved_invite = inv_id.clone();
        }
        pair(
            &a,
            Request::PairScan {
                source: PairSource::Camera,
                text: qr["text"].as_str().unwrap().to_owned(),
                also_internet: Some(false),
            },
        )
        .await;
        if idx == 0 {
            wait_for("F5 initial incoming", || async {
                status(&b).await["incoming"].is_object()
            })
            .await;
            let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
            let digits = ast["outgoing"]["match_code"]
                .as_str()
                .unwrap()
                .replace(' ', "");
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
        }
        wait_for("F5 A completed", || async {
            status(&a).await["completed"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["invite_id"] == json!(inv_id)))
        })
        .await;
        if idx < 7 {
            pair(&a, Request::PairSaved { public_key: b.key }).await;
            pair(&b, Request::PairSaved { public_key: a.key }).await;
        }
        // Advance past the 60 s per-link 12-frame rate limit window between sequential pairings.
        a.node().state.pair_pass_time(61_000);
        b.node().state.pair_pass_time(61_000);
    }
    let file_before: Value =
        serde_json::from_slice(&std::fs::read(pair_file(&a, ".pair-pending.json")).unwrap())
            .unwrap();
    assert_eq!(file_before["entries"].as_array().unwrap().len(), 8);

    // 9th scan must succeed by evicting the oldest saved+acked row (first_invite), keeping the
    // unsaved Completed row (unsaved_invite).
    let qr9 = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let ninth_id = qr9["invite_id"].as_str().unwrap().to_owned();
    let scan9 = pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr9["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    assert_eq!(scan9["kind"], "pairing");
    let file_after: Value =
        serde_json::from_slice(&std::fs::read(pair_file(&a, ".pair-pending.json")).unwrap())
            .unwrap();
    let entries = file_after["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 8);
    assert!(
        entries
            .iter()
            .all(|e| e["invite_id"] != json!(first_invite))
    );
    assert!(
        entries
            .iter()
            .any(|e| e["invite_id"] == json!(unsaved_invite))
    );
    assert!(entries.iter().any(|e| e["invite_id"] == json!(ninth_id)));
    a.stop().await;
    b.stop().await;
}

/// Decision 6 regression: (A) replayed `PairConfirm` for a saved `Completed` ack-cache entry does
/// not clear a newer internet decline; (B) `pair_on_confirm` pin failure rolls back a newly added
/// decline; (C) `pair_consent_on` refuses a blocked contact without clearing `offer_policy.stopped`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding6_low_points_replay_confirm_rollback_and_consent_on_blocked() {
    // Part A: replayed PairConfirm for Completed ack-cache must not wipe a newer decline.
    let (mut a, mut b) = (Peer::new("F6_A"), Peer::new("F6_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let qr = pair(
        &b,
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
            also_internet: Some(true),
        },
    )
    .await;
    wait_for("F6 B incoming", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    let ast = wait_status_state(&a, "state", "outgoing", "challenged").await;
    let digits = ast["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Drop A's first PairAck so B keeps Finishing and retries PairConfirm later.
    a.node().state.pair_drop_next_send();
    pair(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits,
            also_internet: Some(true),
            name: None,
        },
    )
    .await;
    wait_for("F6 A completed", || async {
        status(&a).await["completed"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1)
    })
    .await;
    pair(&a, Request::PairSaved { public_key: b.key }).await;
    pair(&b, Request::PairSaved { public_key: a.key }).await;
    // Now seed a newer decline for B on A, and let B retry PairConfirm into A's ack-cache.
    a.node().state.pair_seed_decline_for_test(b.key).unwrap();
    b.node().state.pair_pass_time(11_000);
    b.node().state.pair_tick_now().await;
    wait_for("F6 B Finishing cleared by re-ack", || async {
        status(&b).await["finishing"].as_array().unwrap().is_empty()
    })
    .await;
    assert!(
        pair_file(&a, ".pair-declines.json").exists(),
        "replayed PairConfirm for Completed ack-cache must not clear a newer decline"
    );
    a.stop().await;
    b.stop().await;

    // Part B: pair_on_confirm pin failure rolls back a newly added decline.
    let (mut a2, mut b2) = (Peer::new("F6_A2"), Peer::new("F6_B2"));
    start_pair_peer(&mut a2, &b2, Vec::new()).await;
    start_pair_peer(&mut b2, &a2, Vec::new()).await;
    let qr2 = pair(
        &b2,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    pair(
        &a2,
        Request::PairScan {
            source: PairSource::Camera,
            text: qr2["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("F6 B2 incoming", || async {
        status(&b2).await["incoming"].is_object()
    })
    .await;
    let ast2 = wait_status_state(&a2, "state", "outgoing", "challenged").await;
    let digits2 = ast2["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    let sid2 = status(&b2).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    a2.node().state.pair_fail_next_pin();
    pair(
        &b2,
        Request::PairDecide {
            session_id: sid2,
            digits: digits2,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    // Wait until A2 processed the PairConfirm and rolled back its pending entry.
    wait_for("F6 A2 rolled back pending", || async {
        !pair_file(&a2, ".pair-pending.json").exists()
    })
    .await;
    assert_eq!(a2.node().state.contact(&b2.id), None);
    assert!(
        !pair_file(&a2, ".pair-declines.json").exists(),
        "pin failure in pair_on_confirm must roll back newly added decline"
    );
    a2.stop().await;
    b2.stop().await;

    // Part C: pair_consent_on refuses a blocked contact without clearing offer_policy.stopped
    // or the contact's persisted setup_stop.
    let (mut m, mut r, ms, rs) = far_peers(("F6_M", "F6_R")).await;
    let now = now_secs();
    let _approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    set_policy_stopped(&ms, r.key);
    ms.contact_change(r.id, Some(true)).await.unwrap();
    let res = ms.pair_consent_on(r.key).await;
    assert!(
        res.is_err(),
        "pair_consent_on must refuse a blocked contact"
    );
    assert!(
        ms.offer_policy().stopped.contains(&r.key),
        "failed pair_consent_on must not clear offer_policy.stopped"
    );
    // Even after unblocking, setup_stop must still hold (pair_consent_on wrote nothing).
    ms.contact_change(r.id, None).await.unwrap();
    assert!(
        ms.snapshot(now).await.unwrap().stopped.contains(&r.key),
        "refused pair_consent_on must leave setup_stop intact"
    );
    m.stop().await;
    r.stop().await;
}
