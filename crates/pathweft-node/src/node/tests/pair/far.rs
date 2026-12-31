//! E-121 far-apart internet pairing tests (share link, pending/ready/finishing, D5/N4).
use super::*;
use crate::internet::invites::ControlWork;
use crate::internet::offers::OfferDecision;

pub(super) async fn deliver_control_try(
    store: &TransportStore,
    work: &ControlWork,
    now: u64,
) -> Result<Option<ControlWork>, String> {
    let (tx, mut rx) = mpsc::channel(1);
    let verifier = CoreEventVerifier::live(store.clone(), tx);
    let gift =
        nip59::wrap(&work.signer, &work.recipient, &work.body, now).map_err(|e| e.to_string())?;
    let event: Value = serde_json::from_str(gift.event_json().map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    if verifier
        .verify(event, now)
        .await
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Err("unexpected verification claim".into());
    }
    let control = match rx.try_recv() {
        Ok(control) => control,
        Err(_) => return Err("rejected".into()),
    };
    store
        .receive(control, false, now)
        .await
        .map_err(|e| e.to_string())
}

pub(super) async fn deliver_control(
    store: &TransportStore,
    work: &ControlWork,
    now: u64,
) -> Option<ControlWork> {
    deliver_control_try(store, work, now)
        .await
        .unwrap_or_else(|e| panic!("control delivery failed: {e}"))
}

pub(super) async fn far_peers(names: (&str, &str)) -> (Peer, Peer, TransportStore, TransportStore) {
    let (mut m, mut r) = (Peer::new(names.0), Peer::new(names.1));
    start_synthetic_b(&mut m, Vec::new()).await;
    start_synthetic_b(&mut r, Vec::new()).await;
    pair(
        &m,
        Request::PairSetOwnName {
            name: names.0.into(),
        },
    )
    .await;
    pair(
        &r,
        Request::PairSetOwnName {
            name: names.1.into(),
        },
    )
    .await;
    let ms = attach_internet_store(&m).await;
    let rs = attach_internet_store(&r).await;
    (m, r, ms, rs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn far_share_link_is_remote_only_and_pwp1_rejects_it() {
    // Offline / no store: stable errors and empty rows.
    let mut m = Peer::new("FAR_OFF_M");
    start_synthetic_b(&mut m, Vec::new()).await;
    pair(
        &m,
        Request::PairSetOwnName {
            name: "FAR_OFF_M2".into(),
        },
    )
    .await;
    let err = pair_err(
        &m,
        Request::PairShareLinkCreate {
            note: Some("Ravi from work".into()),
        },
    )
    .await;
    assert!(err.contains("internet_off"), "{err}");
    let rows = pair(&m, Request::InternetPendingOutgoing).await;
    assert_eq!(rows["pending"].as_array().unwrap().len(), 0);
    assert_eq!(rows["ready"].as_array().unwrap().len(), 0);
    assert_eq!(rows["finishing"].as_array().unwrap().len(), 0);
    let err = pair_err(&m, Request::InternetPendingFinish { public_key: m.key }).await;
    assert!(err.contains("not_on"), "{err}");
    let err = pair_err(&m, Request::InternetPendingCancel { public_key: m.key }).await;
    assert!(err.contains("not_on"), "{err}");
    m.stop().await;

    // With a store: fresh remote_only link with note echo and ledger entry.
    let (mut r, mut m, rs, ms) = far_peers(("FAR_OFF_R", "FAR_OFF_M2")).await;
    // Not ready yet: internet_off.
    let mut policy = ms.offer_policy();
    policy.ready = false;
    ms.set_offer_policy(policy.clone());
    let err = pair_err(&m, Request::PairShareLinkCreate { note: None }).await;
    assert!(err.contains("internet_off"), "{err}");
    policy.ready = true;
    ms.set_offer_policy(policy);

    let first = pair(
        &m,
        Request::PairShareLinkCreate {
            note: Some("Ravi from work".into()),
        },
    )
    .await;
    assert_eq!(first["kind"], "remote_only");
    assert_eq!(first["note"], "Ravi from work");
    assert_eq!(first["name"], "FAR_OFF_M2");
    let text = first["text"].as_str().unwrap();
    assert!(text.starts_with("https://pathweft.com/i#n=FAR_OFF_M2&i="));
    let id = hex::decode(first["invite_id"].as_str().unwrap()).unwrap();
    let id: [u8; 32] = id.try_into().unwrap();
    let ledger = ledger_path(&m);
    let entry = crate::node::pair::test_ledger_entry(&ledger, m.key, id).unwrap();
    assert_eq!(entry.kind, crate::node::pair::LedgerKind::RemoteOnly);
    assert_eq!(entry.state, crate::node::pair::LedgerState::Active);
    assert!(entry.expires_at_ms > 0);
    let invite_rows = ms.invites(now_secs()).await.unwrap();
    assert!(
        invite_rows.iter().any(|row| row.id == id && !row.on_screen),
        "share link is not on_screen"
    );
    let second = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    assert_ne!(second["invite_id"], first["invite_id"]);
    assert!(second.get("note").is_none());
    assert!(second["qr"].is_array());

    // A camera scan of the remote-only link cannot consume it over PWP1.
    let (mut r2, mut m2) = (Peer::new("FAR_PWP_R"), Peer::new("FAR_PWP_M"));
    start_pair_peer(&mut r2, &m2, Vec::new()).await;
    start_pair_peer(&mut m2, &r2, Vec::new()).await;
    let _m2s = attach_internet_store(&m2).await;
    let link = pair(&m2, Request::PairShareLinkCreate { note: None }).await;
    let shared_id: [u8; 32] = hex::decode(link["invite_id"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    pair(
        &r2,
        Request::PairScan {
            source: PairSource::Camera,
            text: link["text"].as_str().unwrap().to_owned(),
            also_internet: Some(false),
        },
    )
    .await;
    sleep(Duration::from_millis(250)).await;
    let st = status(&m2).await;
    assert!(st["incoming"].is_null());
    let entry = crate::node::pair::test_ledger_entry(&ledger_path(&m2), m2.key, shared_id).unwrap();
    assert_eq!(entry.state, crate::node::pair::LedgerState::Active);
    assert_eq!(entry.challenged_count, 0);
    let _ = (&rs, &r);
    r.stop().await;
    m.stop().await;
    r2.stop().await;
    m2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn far_flow_pending_ready_finish_and_finishing_clear() {
    let (mut m, mut r, ms, rs) = far_peers(("FAR_M", "FAR_R")).await;
    let now = now_secs();
    let relays = vec![RELAY.to_owned()];
    let link = pair(
        &m,
        Request::PairShareLinkCreate {
            note: Some("private label".into()),
        },
    )
    .await;
    let text = link["text"].as_str().unwrap().to_owned();
    let invite_id: [u8; 32] = hex::decode(link["invite_id"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();

    // Ravi accepts the unified link and becomes PendingInternetOut.
    let preview = rs.invite_inspect(&text, now).await.unwrap();
    assert_eq!(preview.identity, m.key);
    let intro = rs
        .invite_accept(&text, m.key, relays.clone(), now)
        .await
        .unwrap();
    // Before Maya's approval the pending row is listed with the claimed link name.
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert_eq!(rows["pending"].as_array().unwrap().len(), 1);
    assert_eq!(rows["pending"][0]["invite_id"], link["invite_id"]);
    assert_eq!(rows["pending"][0]["name"], "FAR_M");
    assert_eq!(rows["pending"][0]["status"], "waiting_for_approval");
    assert_eq!(rows["pending"][0]["code"], preview.verification_code);
    assert_eq!(rows["pending"][0]["relays"], json!(relays));
    assert!(rows["ready"].as_array().unwrap().is_empty());

    // Deliver Introduction to Maya; approve -> FinishingInternet + contact pinned.
    deliver_control(&ms, &intro, now).await;
    let requests = ms.requests(now).await.unwrap();
    assert_eq!(requests.len(), 1);
    let approval = ms.request_approve(requests[0].id, now).await.unwrap();
    assert_eq!(
        m.node().state.contact(&r.id),
        Some(r.key),
        "approving pins Ravi on Maya's node"
    );
    let mrows = pair(&m, Request::InternetPendingOutgoing).await;
    assert_eq!(mrows["finishing"].as_array().unwrap().len(), 1);
    assert_eq!(mrows["finishing"][0]["invite_id"], link["invite_id"]);
    assert_eq!(mrows["finishing"][0]["contact"], json!(r.id));
    assert_eq!(mrows["finishing"][0]["status"], "waiting_for_other_phone");
    let mst = status(&m).await;
    assert_eq!(mst["finishing_internet"].as_array().unwrap().len(), 1);
    assert_eq!(mst["finishing_internet"][0]["invite_id"], link["invite_id"]);
    assert_eq!(
        crate::node::pair::test_ledger_entry(&ledger_path(&m), m.key, invite_id)
            .unwrap()
            .state,
        crate::node::pair::LedgerState::Consumed
    );
    // FinishingInternet cannot be cancelled from Cancel request.
    let err = pair_err(&m, Request::InternetPendingCancel { public_key: r.key }).await;
    assert!(err.contains("not_cancellable"), "{err}");

    // Deliver Approval to Ravi -> ReadyToFinishInternet + internet_pending_ready.
    let _update = deliver_control(&rs, &approval, now).await;
    let ready_event = wait_pair_event(&r, "internet_pending_ready", 1).await;
    assert_eq!(ready_event["details"]["public_key"], json!(m.key));
    assert_eq!(ready_event["details"]["contact"], json!(m.id));
    assert_eq!(ready_event["details"]["invite_id"], link["invite_id"]);
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert_eq!(rows["pending"].as_array().unwrap().len(), 0);
    assert_eq!(rows["ready"].as_array().unwrap().len(), 1);
    assert_eq!(rows["ready"][0]["invite_id"], link["invite_id"]);
    assert_eq!(rows["ready"][0]["name"], "FAR_M");
    assert_eq!(rows["ready"][0]["code"], preview.verification_code);
    assert_eq!(rows["ready"][0]["already_contact"], false);
    assert_eq!(rows["ready"][0]["status"], "ready_to_finish");
    let ready_expires = rows["ready"][0]["expires"].as_u64().unwrap();
    assert!(ready_expires >= now + 6 * 86400);

    // Ravi confirms -> pinned, ready row gone, completion event.
    let done = pair(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert_eq!(done["connected"], true);
    assert_eq!(done["contact"], json!(m.id));
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    let r_done = r
        .events_named("pair_completed")
        .into_iter()
        .find(|e| e["details"]["kind"] == "internet_finished")
        .expect("Ravi internet_finished event");
    assert_eq!(r_done["details"]["role"], "a");
    assert_eq!(r_done["details"]["invite_id"], link["invite_id"]);

    // The finished link is single-use: Ravi cannot accept the same text again.
    assert!(
        rs.invite_accept(&text, m.key, relays.clone(), now)
            .await
            .is_err()
    );
    // Maya still waits until Ravi's first real authenticated contact traffic.
    sleep(Duration::from_millis(80)).await;
    let mrows = pair(&m, Request::InternetPendingOutgoing).await;
    assert_eq!(mrows["finishing"].as_array().unwrap().len(), 1);
    let r_id = storage::load_identity(&r.dir.0.join("identity.json")).unwrap();
    let receipt = r_id
        .seal(
            m.key,
            Payload::Receipt {
                message_id: Uuid::new_v4(),
            },
        )
        .unwrap();
    m.node().state.received(receipt).await.unwrap();
    wait_for("Maya FinishingInternet cleared", || async {
        status(&m).await["finishing_internet"]
            .as_array()
            .is_some_and(|rows| rows.is_empty())
    })
    .await;
    let mrows = pair(&m, Request::InternetPendingOutgoing).await;
    assert!(mrows["finishing"].as_array().unwrap().is_empty());
    let m_done = m
        .events_named("pair_completed")
        .into_iter()
        .find(|e| e["details"]["kind"] == "internet_finished")
        .expect("Maya internet_finished event");
    assert_eq!(m_done["details"]["role"], "b");
    assert_eq!(m_done["details"]["via"], "receipt");
    // After completion cancel is unknown, not cancellable.
    let err = pair_err(&m, Request::InternetPendingCancel { public_key: r.key }).await;
    assert!(err.contains("unknown_pending"), "{err}");
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn far_cancel_tombstone_and_errors() {
    let (mut m, mut r, ms, rs) = far_peers(("FARC_M", "FARC_R")).await;
    let now = now_secs();
    let relays = vec![RELAY.to_owned()];
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text = link["text"].as_str().unwrap().to_owned();
    let intro = rs.invite_accept(&text, m.key, relays, now).await.unwrap();
    deliver_control(&ms, &intro, now).await;
    // Pending row cannot be finished before Approval.
    let err = pair_err(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert!(err.contains("not_ready"), "{err}");
    // Cancel the PendingInternetOut row.
    let cancelled = pair(&r, Request::InternetPendingCancel { public_key: m.key }).await;
    assert_eq!(cancelled["cancelled"], true);
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["pending"].as_array().unwrap().is_empty());
    // Same link is tombstoned: inspect/accept must fail until a fresh link is made.
    assert!(rs.invite_inspect(&text, now).await.is_err());
    assert!(
        rs.invite_accept(&text, m.key, vec![RELAY.to_owned()], now)
            .await
            .is_err()
    );
    // Unknown key is unknown_pending; cancel error stable.
    let stranger = Identity::generate().unwrap();
    let err = pair_err(
        &r,
        Request::InternetPendingCancel {
            public_key: stranger.public_key(),
        },
    )
    .await;
    assert!(err.contains("unknown_pending"), "{err}");
    let err = pair_err(
        &r,
        Request::InternetPendingFinish {
            public_key: stranger.public_key(),
        },
    )
    .await;
    assert!(err.contains("unknown_pending"), "{err}");
    // A fresh share link works again.
    let fresh = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    assert_ne!(fresh["invite_id"], link["invite_id"]);
    assert!(
        rs.invite_accept(
            fresh["text"].as_str().unwrap(),
            m.key,
            vec![RELAY.to_owned()],
            now,
        )
        .await
        .is_ok()
    );
    // Clear that fresh pending row before reusing the same peer for the ready-row test.
    pair(&r, Request::InternetPendingCancel { public_key: m.key }).await;
    // Cancel a ReadyToFinishInternet row too.
    let link2 = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text2 = link2["text"].as_str().unwrap();
    let intro2 = rs
        .invite_accept(text2, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro2, now).await;
    let req = ms
        .requests(now)
        .await
        .unwrap()
        .into_iter()
        .find(|row| hex::encode(row.invite) == link2["invite_id"])
        .unwrap();
    let approval = ms.request_approve(req.id, now).await.unwrap();
    deliver_control(&rs, &approval, now).await;
    let cancelled = pair(&r, Request::InternetPendingCancel { public_key: m.key }).await;
    assert_eq!(cancelled["cancelled"], true);
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn far_ready_stays_seven_days_after_invite_expiry() {
    let (mut m, mut r, ms, rs) = far_peers(("FARN_M", "FARN_R")).await;
    let now = now_secs();
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let invite_expires = link["expires"].as_u64().unwrap();
    let text = link["text"].as_str().unwrap().to_owned();
    let intro = rs
        .invite_accept(&text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    deliver_control(&rs, &approval, now).await;
    let six_days = now + 6 * 86400;
    assert!(invite_expires < six_days);
    // The invite is expired, but the verified Ready row is still there after 6 days...
    let rows = rs.pending_outgoing(six_days).await.unwrap();
    assert_eq!(rows.ready.len(), 1);
    assert_eq!(rows.ready[0].public_key, m.key);
    assert_eq!(rows.ready[0].expires, now + 7 * 86400);
    // ...and finishing it works at 6 days (N4, rule 3).
    let (invite_id, name, _until) = rs.finish_pending(m.key, six_days).await.unwrap();
    assert_eq!(hex::encode(invite_id), link["invite_id"]);
    assert_eq!(name, "FARN_M");
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());

    // A second flow shows the ready row gone at the 7-day deadline.
    let (mut m2, mut r2, ms2, rs2) = far_peers(("FARX_M", "FARX_R")).await;
    let approval2 = prepare_approval(&m2, &r2, &ms2, &rs2, now).await;
    deliver_control(&rs2, &approval2, now).await;
    let expired = rs2.pending_outgoing(now + 7 * 86400 + 1).await.unwrap();
    assert!(expired.ready.is_empty());
    let rows = pair(&r2, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    m2.stop().await;
    r2.stop().await;
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d5_closed_invite_inbox_keeps_existing_requests() {
    let (mut m, mut r, ms, rs) = far_peers(("D5_M", "D5_R")).await;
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
    let invite_rows = ms.invites(now).await.unwrap();
    assert!(
        invite_rows
            .iter()
            .any(|row| row.id == created.id && row.on_screen),
        "pair_qr_create invite is on_screen"
    );
    let intro = rs
        .invite_accept(&created.text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    // Close the screen QR, then simulate the 15-minute relay-revoke deadline passing.
    let closed = pair(
        &m,
        Request::PairCancel {
            session_id: None,
            invite_id: None,
            qr: true,
        },
    )
    .await;
    assert_eq!(closed["cancelled"], "qr_closed");
    let path = ledger_path(&m);
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for entry in file["entries"].as_array_mut().unwrap() {
        if entry["invite_id"] == hex::encode(created.id) {
            entry["relay_revoke_at_ms"] = json!(now * 1000);
        }
    }
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    m.node().state.pair_tick_now().await;
    let snap = ms.snapshot(now).await.unwrap();
    assert!(
        snap.invitations.iter().all(|i| i.key != created.inbox),
        "closed invite inbox must stop listening"
    );
    // A new Introduction for the closed invite is refused...
    let mut r2 = Peer::new("D5_R2");
    start_synthetic_b(&mut r2, Vec::new()).await;
    let rs2 = attach_internet_store(&r2).await;
    let intro2 = rs2
        .invite_accept(&created.text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    let err = match deliver_control_try(&ms, &intro2, now).await {
        Ok(_) => panic!("closed inbox accepted a new request"),
        Err(err) => err,
    };
    assert!(
        err.contains("closed invite")
            || err.contains("inactive inbox")
            || err == "rejected"
            || err.contains("empty channel"),
        "{err}"
    );
    assert_eq!(ms.requests(now).await.unwrap().len(), 1);
    // ...but the request received before the revoke can still be approved.
    let approval = ms
        .request_approve(req.id, now)
        .await
        .expect("pre-revoke request must remain approvable");
    assert_eq!(approval.body.encode().split('.').next(), Some("pwa1"));
    let entry = crate::node::pair::test_ledger_entry(&path, m.key, created.id).unwrap();
    assert_eq!(entry.state, crate::node::pair::LedgerState::Consumed);
    m.stop().await;
    r.stop().await;
    r2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fallback_after_cancelled_local_try_keeps_internet_invite() {
    let (mut a, mut b) = (Peer::new("FB_A"), Peer::new("FB_B"));
    start_pair_peer(&mut a, &b, Vec::new()).await;
    start_pair_peer(&mut b, &a, Vec::new()).await;
    let a_store = attach_internet_store(&a).await;
    let b_store = attach_internet_store(&b).await;
    let now = now_secs();
    let relays = vec![RELAY.to_owned()];
    let created = b_store
        .invite_create(relays.clone(), 3600, now)
        .await
        .unwrap();
    let body = pathweft_core::pair::extract_invite_link_parts(created.text.as_str())
        .unwrap()
        .0
        .to_owned();
    let link = pathweft_core::pair::build_internet_link(&body, "FB_B");
    let qr = pair(
        &b,
        Request::PairQrCreate {
            internet_invite: Some(link.clone()),
        },
    )
    .await;
    assert_eq!(qr["kind"], "on_screen");
    // A camera-scans the same on-screen internet invite: local PWP1 starts.
    pair(
        &a,
        Request::PairScan {
            source: PairSource::Camera,
            text: link.clone(),
            also_internet: Some(false),
        },
    )
    .await;
    wait_for("B incoming", || async {
        status(&b).await["incoming"].is_object()
    })
    .await;
    wait_status_state(&a, "state", "outgoing", "challenged").await;
    let b_requests_before = b.events_named("pair_request_received").len();
    let a_challenges_before = a.events_named("pair_challenge_ready").len();
    let a_invite = status(&a).await["outgoing"]["invite_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sid = status(&b).await["incoming"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let digits = status(&a).await["outgoing"]["match_code"]
        .as_str()
        .unwrap()
        .replace(' ', "");
    // Cancel the local try on both sides: A drops its scan; B closes its sheet.
    let cancelled = pair(
        &a,
        Request::PairCancel {
            session_id: None,
            invite_id: Some(a_invite),
            qr: false,
        },
    )
    .await;
    assert_eq!(cancelled["cancelled"], "outgoing");
    let cancelled = pair(
        &b,
        Request::PairCancel {
            session_id: Some(sid.clone()),
            invite_id: None,
            qr: false,
        },
    )
    .await;
    assert_eq!(cancelled["cancelled"], "incoming");
    // A late local decide on B refuses and cannot pin.
    let err = pair_err(
        &b,
        Request::PairDecide {
            session_id: sid.clone(),
            digits,
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert!(err.contains("no active pairing session"), "{err}");
    assert_eq!(b.node().state.contact(&a.id), None);
    assert_eq!(a.node().state.contact(&b.id), None);
    assert!(status(&b).await["qr"].is_object());
    // The on-screen internet invite is still active after the local cancels.
    let entry = crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, created.id).unwrap();
    assert_eq!(entry.state, crate::node::pair::LedgerState::Active);
    // Reach over the internet instead with the SAME text.
    let preview = a_store.invite_inspect(&link, now).await.unwrap();
    assert_eq!(preview.identity, b.key);
    let intro = a_store
        .invite_accept(&link, b.key, relays.clone(), now)
        .await
        .unwrap();
    deliver_control(&b_store, &intro, now).await;
    let req = b_store.requests(now).await.unwrap().remove(0);
    let approval = b_store.request_approve(req.id, now).await.unwrap();
    let entry = crate::node::pair::test_ledger_entry(&ledger_path(&b), b.key, created.id).unwrap();
    assert_eq!(entry.state, crate::node::pair::LedgerState::Consumed);
    deliver_control(&a_store, &approval, now).await;
    wait_pair_event(&a, "internet_pending_ready", 1).await;
    pair(&a, Request::InternetPendingFinish { public_key: b.key }).await;
    // A late local answer/decide cannot pin twice or emit a local completion.
    let err = pair_err(
        &b,
        Request::PairDecide {
            session_id: sid,
            digits: "000000".into(),
            also_internet: Some(false),
            name: None,
        },
    )
    .await;
    assert!(err.contains("no active pairing session"), "{err}");
    assert_eq!(a.node().state.contact(&b.id), Some(b.key));
    assert_eq!(b.node().state.contact(&a.id), Some(a.key));
    assert_eq!(
        b.events_named("pair_request_received").len(),
        b_requests_before,
        "late local request reopened a prompt"
    );
    assert_eq!(
        a.events_named("pair_challenge_ready").len(),
        a_challenges_before,
        "late local challenge reopened a session"
    );
    assert!(
        a.events_named("pair_completed")
            .iter()
            .all(|e| e["details"]["kind"] == "internet_finished")
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pre_update_internet_invite_without_ledger_entry_consumes_once() {
    let (mut m, mut r, ms, rs) = far_peers(("PRE_M", "PRE_R")).await;
    let now = now_secs();
    let relays = vec![RELAY.to_owned()];
    // Simulates a 0.3.26 invite created before the shared ledger existed.
    let old = ms.invite_create(relays.clone(), 3600, now).await.unwrap();
    assert!(crate::node::pair::test_ledger_entry(&ledger_path(&m), m.key, old.id).is_none());
    let intro = rs
        .invite_accept(&old.text, m.key, relays, now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let req_hex = hex::encode(req.id);
    let _approval = ms.request_approve(req.id, now).await.unwrap();
    let entry = crate::node::pair::test_ledger_entry(&ledger_path(&m), m.key, old.id)
        .expect("consumed tombstone created for pre-update invite");
    assert_eq!(entry.state, crate::node::pair::LedgerState::Consumed);
    assert_eq!(entry.consumed_by.as_deref(), Some(req_hex.as_str()));
    // A second approval attempt for the same request cannot consume it twice.
    assert!(ms.request_approve(req.id, now).await.is_err());
    let _ = (&rs, &r);
    m.stop().await;
    r.stop().await;
}

pub(super) async fn approve_far_for_records(
    m: &Peer,
    r: &Peer,
    ms: &TransportStore,
    rs: &TransportStore,
    now: u64,
) -> [u8; 32] {
    let link = pair(m, Request::PairShareLinkCreate { note: None }).await;
    let id: [u8; 32] = hex::decode(link["invite_id"].as_str().unwrap())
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
    deliver_control(ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let _approval = ms.request_approve(req.id, now).await.unwrap();
    assert_eq!(m.node().state.contact(&r.id), Some(r.key));
    id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unenrolled_store_block_forget_and_new_calls() {
    let mut m = Peer::new("NE_M");
    start_synthetic_b(&mut m, Vec::new()).await;
    let id = Arc::new(storage::load_identity(&m.dir.0.join("identity.json")).unwrap());
    let store = TransportStore::new(&m.dir.0.join("pair-internet-unenrolled"), id)
        .with_pair_ledger(ledger_path(&m));
    let mut policy = store.offer_policy();
    policy.ready = true;
    policy.advertised = vec![RELAY.to_owned()];
    store.set_offer_policy(policy);
    m.node().state.attach_internet(store.clone());
    let a_id = Identity::generate().unwrap();
    let stranger = Identity::generate().unwrap();

    // Never enrolled: block and forget succeed; local state is still processed.
    let block = m
        .node()
        .request(Request::ContactBlock { contact: a_id.id() })
        .await;
    assert!(block.ok, "block failed: {:?}", block.error);
    let blocks = pair(&m, Request::ContactBlocks).await;
    assert!(
        blocks["blocked"]
            .as_array()
            .unwrap()
            .contains(&json!(a_id.id()))
    );
    let unblock = m
        .node()
        .request(Request::ContactUnblock { contact: a_id.id() })
        .await;
    assert!(unblock.ok, "unblock failed: {:?}", unblock.error);
    let forget = m
        .node()
        .request(Request::ContactForget { contact: a_id.id() })
        .await;
    assert!(forget.ok, "forget failed: {:?}", forget.error);

    // Other far-apart calls: nothing to forget/read is not a store failure.
    let err = pair_err(&m, Request::PairShareLinkCreate { note: None }).await;
    assert!(err.contains("internet_off"), "{err}");
    let rows = pair(&m, Request::InternetPendingOutgoing).await;
    assert!(rows["pending"].as_array().unwrap().is_empty());
    assert!(rows["ready"].as_array().unwrap().is_empty());
    assert!(rows["finishing"].as_array().unwrap().is_empty());
    let st = status(&m).await;
    assert!(st["finishing_internet"].as_array().unwrap().is_empty());
    let err = pair_err(
        &m,
        Request::InternetPendingFinish {
            public_key: stranger.public_key(),
        },
    )
    .await;
    assert!(err.contains("not_on"), "{err}");
    let err = pair_err(
        &m,
        Request::InternetPendingCancel {
            public_key: stranger.public_key(),
        },
    )
    .await;
    assert!(err.contains("not_on"), "{err}");
    let now = now_secs();
    assert_eq!(
        store.close_invite_inboxes(&[[1u8; 32]], now).await.unwrap(),
        0
    );
    assert!(store.finishing_internet_rows(now).await.unwrap().is_empty());
    assert!(
        store
            .pending_outgoing(now)
            .await
            .unwrap()
            .finishing
            .is_empty()
    );
    assert!(store.forget_pair_contact(a_id.id(), now).await.is_ok());
    // Decline apply gets the typed "not enrolled" error and leaves the durable decline alone.
    let error = store
        .pair_decline_internet(stranger.public_key())
        .await
        .unwrap_err();
    assert!(TransportStore::is_not_enrolled(&error));
    m.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enrolled_switched_off_forget_removes_store_records_after_restart() {
    let (mut m, mut r, ms, rs) = far_peers(("NE_OFF_M", "NE_OFF_R")).await;
    let now = now_secs();
    let _id = approve_far_for_records(&m, &r, &ms, &rs, now).await;
    let rows = ms.pending_outgoing(now).await.unwrap();
    assert_eq!(rows.finishing.len(), 1);
    assert_eq!(rows.finishing[0].public_key, r.key);
    // Internet switched off: the attached store still exists, policy not ready.
    let mut policy = ms.offer_policy();
    policy.ready = false;
    ms.set_offer_policy(policy);
    let forget = m
        .node()
        .request(Request::ContactForget { contact: r.id })
        .await;
    assert!(forget.ok, "forget failed: {:?}", forget.error);
    // The records are gone on disk immediately...
    let fresh_id = Arc::new(storage::load_identity(&m.dir.0.join("identity.json")).unwrap());
    let fresh = TransportStore::new(&m.dir.0.join("pair-internet"), fresh_id)
        .with_pair_ledger(ledger_path(&m));
    let rows = fresh.pending_outgoing(now).await.unwrap();
    assert!(rows.pending.is_empty());
    assert!(rows.ready.is_empty());
    assert!(rows.finishing.is_empty());
    // ...and stay gone after a node restart with the store re-attached.
    m.stop().await;
    start_synthetic_b(&mut m, Vec::new()).await;
    m.node().state.attach_internet(fresh.clone());
    let st = status(&m).await;
    assert!(st["finishing_internet"].as_array().unwrap().is_empty());
    assert_eq!(m.node().state.contact(&r.id), None);
    let rows = pair(&m, Request::InternetPendingOutgoing).await;
    assert!(rows["pending"].as_array().unwrap().is_empty());
    assert!(rows["ready"].as_array().unwrap().is_empty());
    assert!(rows["finishing"].as_array().unwrap().is_empty());
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn store_write_failure_forget_is_store_failed_and_contact_stays() {
    let (mut m, mut r, ms, rs) = far_peers(("NE_FAIL_M", "NE_FAIL_R")).await;
    let now = now_secs();
    let _id = approve_far_for_records(&m, &r, &ms, &rs, now).await;
    // Save Ravi as a normal contact, then create a local Finishing record for the same
    // person; it is deleted locally before the store write fails.
    pair(&m, Request::AddContact { public_key: r.key }).await;
    let r_id = storage::load_identity(&r.dir.0.join("identity.json")).unwrap();
    let _invite = make_finishing(&m, &r_id, "ne-fail-local", 90).await;
    assert_eq!(status(&m).await["finishing"].as_array().unwrap().len(), 1);
    let id = storage::load_identity(&m.dir.0.join("identity.json")).unwrap();
    let store_dir = m
        .dir
        .0
        .join("pair-internet")
        .join(hex::encode(id.id().as_bytes()));
    let tmp = store_dir.join("authorization.tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let forget = m
        .node()
        .request(Request::ContactForget { contact: r.id })
        .await;
    assert!(
        !forget.ok,
        "forget must fail when the internet record cannot be saved"
    );
    assert!(
        forget
            .error
            .as_deref()
            .is_some_and(|e| e.contains("store_failed")),
        "{:?}",
        forget.error
    );
    // The contact stays pinned, local records were still deleted first, and the internet
    // record is still there for a retry.
    assert_eq!(m.node().state.contact(&r.id), Some(r.key));
    assert!(status(&m).await["finishing"].as_array().unwrap().is_empty());
    assert_eq!(ms.finishing_internet_rows(now).await.unwrap().len(), 1);
    // M3: blocking saves the block FIRST even when store cleanup fails.
    let block = m
        .node()
        .request(Request::ContactBlock { contact: r.id })
        .await;
    assert!(!block.ok);
    assert!(
        block
            .error
            .as_deref()
            .is_some_and(|e| e.contains("store_failed"))
    );
    let blocks = pair(&m, Request::ContactBlocks).await;
    assert!(blocks["blocked"].as_array().unwrap().contains(&json!(r.id)));
    // A corrupt/unreadable store is also store_failed, not "not enrolled".
    std::fs::remove_dir_all(&tmp).unwrap();
    std::fs::write(store_dir.join("authorization"), b"not json").unwrap();
    let forget = m
        .node()
        .request(Request::ContactForget { contact: r.id })
        .await;
    assert!(!forget.ok);
    assert!(
        forget
            .error
            .as_deref()
            .is_some_and(|e| e.contains("store_failed")),
        "{:?}",
        forget.error
    );
    assert_eq!(m.node().state.contact(&r.id), Some(r.key));
    // Restore a valid store (remove corrupted file -> never enrolled would be wrong;
    // instead write a valid copy back from a fresh enrollment is not needed here).
    let _ = (&rs,);
    m.stop().await;
    r.stop().await;
}

pub(super) async fn prepare_approval(
    m: &Peer,
    _r: &Peer,
    ms: &TransportStore,
    rs: &TransportStore,
    now: u64,
) -> ControlWork {
    let link = pair(m, Request::PairShareLinkCreate { note: None }).await;
    let intro = rs
        .invite_accept(
            link["text"].as_str().unwrap(),
            m.key,
            vec![RELAY.to_owned()],
            now,
        )
        .await
        .unwrap();
    deliver_control(ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    ms.request_approve(req.id, now).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deferred_ready_rule2_rules5_and_restart() {
    let (mut m, mut r, ms, rs) = far_peers(("DR_M", "DR_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    let approval_bytes = match &approval.body {
        pathweft_core::internet::records::Body::Approval(b) => b.clone(),
        _ => panic!("expected Approval"),
    };
    let recipient = approval.recipient;
    deliver_control(&rs, &approval, now).await;
    wait_pair_event(&r, "internet_pending_ready", 1).await;
    // No descriptor, binding, peer, subscription, route or pin before finish.
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(!r.node().state.internet_only.lock().unwrap().contains(&m.id));
    let snap = rs.snapshot(now).await.unwrap();
    assert!(snap.bindings.is_empty());
    assert!(snap.peers.is_empty());
    assert!(snap.subscriptions.is_empty());
    assert!(snap.pending.is_empty());
    let _ = rs.refresh_pins(now).await.unwrap();
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(rs.snapshot(now).await.unwrap().bindings.is_empty());
    assert!(rs.retries(now).await.unwrap().is_empty());
    // D-95 offer cannot import or pin while Ready is held.
    let offer = ms
        .descriptor_export(r.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    assert_eq!(
        rs.offer_receive(m.key, offer, false, now).await.unwrap(),
        OfferDecision::Ignored
    );
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(rs.snapshot(now).await.unwrap().bindings.is_empty());
    // Another message kind (an Update) does not apply the stored Approval or pin early.
    let _ = rs
        .receive_test_control(
            recipient,
            pathweft_core::internet::records::Body::Update(vec![1, 2, 3]),
            now,
        )
        .await;
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(rs.snapshot(now).await.unwrap().bindings.is_empty());
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert_eq!(rows["ready"].as_array().unwrap().len(), 1);
    assert_eq!(rows["ready"][0]["already_contact"], false);
    let ready_expires = rows["ready"][0]["expires"].as_u64().unwrap();

    // A second identical Approval changes nothing; a different one never replaces the first.
    let revision = rs.revision();
    assert!(
        rs.receive_test_control(
            recipient,
            pathweft_core::internet::records::Body::Approval(approval_bytes.clone()),
            now
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(rs.revision(), revision);
    let mut altered = approval_bytes.clone();
    altered[70] ^= 0x01;
    assert!(
        rs.receive_test_control(
            recipient,
            pathweft_core::internet::records::Body::Approval(altered),
            now
        )
        .await
        .is_err()
    );
    assert!(
        rs.receive_test_control(
            recipient,
            pathweft_core::internet::records::Body::Approval(approval_bytes.clone()),
            now
        )
        .await
        .unwrap()
        .is_none()
    );
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert_eq!(rows["ready"].as_array().unwrap().len(), 1);
    assert_eq!(rows["ready"][0]["expires"], json!(ready_expires));
    assert_eq!(r.events_named("internet_pending_ready").len(), 1);

    // Verified Approval bytes survive a restart in a fresh store object.
    let id = Arc::new(storage::load_identity(&r.dir.0.join("identity.json")).unwrap());
    let fresh =
        TransportStore::new(&r.dir.0.join("pair-internet"), id).with_pair_ledger(ledger_path(&r));
    let rows = fresh.pending_outgoing(now).await.unwrap();
    assert_eq!(rows.ready.len(), 1);
    assert_eq!(rows.ready[0].public_key, m.key);
    r.node().state.attach_internet(fresh);
    let done = pair(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert_eq!(done["connected"], true);
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    assert!(rs.snapshot(now).await.unwrap().bindings.len() == 1);
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saved_contact_d93_applies_immediately_and_blocked_deleted_never_applies() {
    // D-93: saved contact (legacy bare 0.3.26 invite) applies on Approval, no prompt.
    let (mut m, mut r, ms, rs) = far_peers(("D93_M", "D93_R")).await;
    let now = now_secs();
    pair(&r, Request::AddContact { public_key: m.key }).await;
    let old = ms
        .invite_create(vec![RELAY.to_owned()], 3600, now)
        .await
        .unwrap();
    let intro = rs
        .invite_accept(&old.text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    deliver_control(&rs, &approval, now).await;
    assert_eq!(rs.snapshot(now).await.unwrap().bindings.len(), 1);
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    assert!(r.events_named("internet_pending_ready").is_empty());
    m.stop().await;
    r.stop().await;

    // Blocked or deleted between request and Approval: never applied, not shown.
    for action in ["block", "forget"] {
        let (mut m, mut r, ms, rs) = far_peers((&format!("D93B_M_{action}"), "D93B_R")).await;
        let now = now_secs();
        let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
        let res = match action {
            "block" => {
                r.node()
                    .request(Request::ContactBlock { contact: m.id })
                    .await
            }
            _ => {
                r.node()
                    .request(Request::ContactForget { contact: m.id })
                    .await
            }
        };
        assert!(res.ok, "{action} failed: {:?}", res.error);
        let err = deliver_control_try(&rs, &approval, now).await;
        assert!(err.is_err(), "{action}: Approval applied after removal");
        let rows = pair(&r, Request::InternetPendingOutgoing).await;
        assert!(rows["pending"].as_array().unwrap().is_empty());
        assert!(rows["ready"].as_array().unwrap().is_empty());
        assert!(rs.snapshot(now).await.unwrap().bindings.is_empty());
        assert_eq!(r.node().state.contact(&m.id), None);
        if action == "block" {
            let blocks = pair(&r, Request::ContactBlocks).await;
            assert!(blocks["blocked"].as_array().unwrap().contains(&json!(m.id)));
        }
        m.stop().await;
        r.stop().await;
    }

    // Blocked after Approval arrived but before finish: finish refuses, nothing pinned.
    let (mut m, mut r, ms, rs) = far_peers(("D93C_M", "D93C_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    deliver_control(&rs, &approval, now).await;
    let res = r
        .node()
        .request(Request::ContactBlock { contact: m.id })
        .await;
    assert!(res.ok);
    let err = pair_err(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert!(
        err.contains("blocked_or_conflict") || err.contains("unknown_pending"),
        "{err}"
    );
    assert_eq!(r.node().state.contact(&m.id), None);
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn temp_pins_become_saved_on_both_sides_and_h7_holds() {
    let (mut m, mut r, ms, rs) = far_peers(("TPS_M", "TPS_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    // Maya is temp-pinned at Approve; H7: repair path must NOT run yet.
    assert_eq!(m.node().state.contact(&r.id), Some(r.key));
    assert!(m.node().state.internet_only.lock().unwrap().contains(&r.id));
    let r_id = storage::load_identity(&r.dir.0.join("identity.json")).unwrap();
    let m_state = m.node().state.clone();
    let qr = pair(
        &m,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&m_state, "tps-m-1", 95, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&r_id, &invite, nonce(), "Ravi", Vec::new(), &binding);
    let reply = deliver_pair(&m_state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    assert_eq!(
        Pwp1Frame::decode(&reply).unwrap().kind,
        PairFrameKind::Challenge,
        "internet_only temp pin must not use repair"
    );
    pair(
        &m,
        Request::PairCancel {
            session_id: None,
            invite_id: None,
            qr: true,
        },
    )
    .await;
    // Saving Maya as a normal contact flips the temp pin to saved without restart.
    pair(&m, Request::AddContact { public_key: r.key }).await;
    assert!(!m.node().state.internet_only.lock().unwrap().contains(&r.id));
    assert_eq!(m.node().state.contact(&r.id), Some(r.key));
    let qr = pair(
        &m,
        Request::PairQrCreate {
            internet_invite: None,
        },
    )
    .await;
    let invite = parse_qr(qr["text"].as_str().unwrap());
    let (ctx, mut rx, _h) = synthetic_link(&m_state, "tps-m-2", 96, DiscoveryLinkKind::Ble);
    let binding = *ctx.binding().as_bytes();
    let (_, _, frame) = make_request(&r_id, &invite, nonce(), "Ravi", Vec::new(), &binding);
    let reply = deliver_pair(&m_state, &ctx, &frame, &mut rx, 1)
        .await
        .remove(0);
    assert_eq!(
        Pwp1Frame::decode(&reply).unwrap().kind,
        PairFrameKind::Confirm,
        "saved contact uses repair fast path"
    );

    // Ravi finishes: temp pin, then becomes saved without restart.
    deliver_control(&rs, &approval, now).await;
    assert_eq!(r.node().state.contact(&m.id), None);
    pair(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    assert!(r.node().state.internet_only.lock().unwrap().contains(&m.id));
    pair(&r, Request::PairSaved { public_key: m.key }).await;
    assert!(!r.node().state.internet_only.lock().unwrap().contains(&m.id));
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finish_twice_write_failure_and_cancel_race() {
    // Finishing twice: one completion, second is a clear not_ready.
    let (mut m, mut r, ms, rs) = far_peers(("FTW_M", "FTW_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    deliver_control(&rs, &approval, now).await;
    let done = pair(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert_eq!(done["connected"], true);
    let completions = r
        .events_named("pair_completed")
        .into_iter()
        .filter(|e| e["details"]["kind"] == "internet_finished")
        .count();
    assert_eq!(completions, 1);
    let err = pair_err(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert!(err.contains("not_ready"), "{err}");
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    assert_eq!(
        r.events_named("pair_completed")
            .into_iter()
            .filter(|e| e["details"]["kind"] == "internet_finished")
            .count(),
        1
    );
    m.stop().await;
    r.stop().await;

    // Crash/write failure in the middle of finishing: nothing applied, retry succeeds once.
    let (mut m, mut r, ms, rs) = far_peers(("FTF_M", "FTF_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    deliver_control(&rs, &approval, now).await;
    let rid = storage::load_identity(&r.dir.0.join("identity.json")).unwrap();
    let store_dir = r
        .dir
        .0
        .join("pair-internet")
        .join(hex::encode(rid.id().as_bytes()));
    let tmp = store_dir.join("authorization.tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let err = pair_err(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert!(err.contains("store_unavailable"), "{err}");
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(
        r.events_named("pair_completed")
            .iter()
            .all(|e| e["details"]["kind"] != "internet_finished")
    );
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert_eq!(rows["ready"].as_array().unwrap().len(), 1);
    std::fs::remove_dir_all(&tmp).unwrap();
    let done = pair(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert_eq!(done["connected"], true);
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    assert_eq!(
        r.events_named("pair_completed")
            .into_iter()
            .filter(|e| e["details"]["kind"] == "internet_finished")
            .count(),
        1
    );
    m.stop().await;
    r.stop().await;

    // Finish racing Cancel: exactly one clear outcome, never both or a half state.
    let (mut m, mut r, ms, rs) = far_peers(("FTR_M", "FTR_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    deliver_control(&rs, &approval, now).await;
    let (f, c) = tokio::join!(
        r.node()
            .request(Request::InternetPendingFinish { public_key: m.key }),
        r.node()
            .request(Request::InternetPendingCancel { public_key: m.key })
    );
    assert_ne!(
        f.ok, c.ok,
        "finish={} ({:?}) cancel={} ({:?})",
        f.ok, f.error, c.ok, c.error
    );
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    if f.ok {
        assert_eq!(f.result.unwrap()["connected"], true);
        assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    } else {
        assert_eq!(c.result.unwrap()["cancelled"], true);
        assert_eq!(r.node().state.contact(&m.id), None);
    }
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_026_stored_pending_request_with_saved_contact_applies() {
    let (mut m, mut r, ms, rs) = far_peers(("LEG26_M", "LEG26_R")).await;
    let now = now_secs();
    pair(&r, Request::AddContact { public_key: m.key }).await;
    let old = ms
        .invite_create(vec![RELAY.to_owned()], 3600, now)
        .await
        .unwrap();
    let intro = rs
        .invite_accept(&old.text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    // Rewrite Ravi's stored state into the pre-E-121 0.3.26 shape: only the old Exchange
    // fields remain, no deferred/ready fields anywhere.
    let rid = storage::load_identity(&r.dir.0.join("identity.json")).unwrap();
    let auth = r
        .dir
        .0
        .join("pair-internet")
        .join(hex::encode(rid.id().as_bytes()))
        .join("authorization");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&auth).unwrap()).unwrap();
    for e in state["exchanges"].as_array_mut().unwrap() {
        if let Some(obj) = e.as_object_mut() {
            for key in [
                "invite_id",
                "claimed_name",
                "ready_expires",
                "deferred_approval",
                "deferred_author",
            ] {
                obj.remove(key);
            }
        }
    }
    for (_pin, c) in state["contacts"].as_object_mut().unwrap() {
        if let Some(obj) = c.as_object_mut() {
            obj.remove("confirm_once");
        }
    }
    if let Some(obj) = state.as_object_mut() {
        obj.remove("finishing_internet");
        obj.remove("cancelled_invites");
    }
    std::fs::write(&auth, serde_json::to_vec(&state).unwrap()).unwrap();
    // Restart with the old-shaped state on a fresh store object; Ravi already saved Maya,
    // so the arriving Approval applies immediately without a Ready prompt.
    let fresh = TransportStore::new(
        &r.dir.0.join("pair-internet"),
        Arc::new(storage::load_identity(&r.dir.0.join("identity.json")).unwrap()),
    )
    .with_pair_ledger(ledger_path(&r));
    r.node().state.attach_internet(fresh.clone());
    let reply = deliver_control(&fresh, &approval, now).await;
    assert!(
        reply.is_some(),
        "saved contact gets the old immediate Update"
    );
    assert_eq!(fresh.snapshot(now).await.unwrap().bindings.len(), 1);
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    assert!(r.events_named("internet_pending_ready").is_empty());
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d142_approval_finishes_automatically_and_replay_cancel_block_are_safe() {
    // 1. Send consent + valid Approval -> completed without internet_pending_finish.
    let (mut m, mut r, ms, rs) = far_peers(("D142_M", "D142_R")).await;
    let now = now_secs();
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text = link["text"].as_str().unwrap();
    let preview = rs.invite_inspect(text, now).await.unwrap();
    let intro = rs
        .invite_accept_with_consent(text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    let approval_bytes = match &approval.body {
        pathweft_core::internet::records::Body::Approval(b) => b.clone(),
        _ => panic!("expected Approval"),
    };
    let recipient = approval.recipient;
    deliver_control(&rs, &approval, now).await;
    wait_for("D142 auto finish", || async {
        r.node().state.contact(&m.id) == Some(m.key)
            && r.events_named("pair_completed")
                .iter()
                .any(|e| e["details"]["kind"] == "internet_finished")
    })
    .await;
    assert_eq!(m.node().state.contact(&r.id), Some(r.key));
    assert_eq!(preview.verification_code.replace(' ', "").len(), 30);
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    let count = r.events_named("pair_completed").len();
    // Replay of the same Approval changes nothing.
    let _ = deliver_control_try(&rs, &approval, now).await;
    assert_eq!(r.events_named("pair_completed").len(), count);
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    // A mutated Approval is refused.
    let mut changed = approval_bytes;
    changed[70] ^= 1;
    assert!(
        rs.receive_test_control(
            recipient,
            pathweft_core::internet::records::Body::Approval(changed),
            now,
        )
        .await
        .is_err()
    );
    m.stop().await;
    r.stop().await;

    // 2. Cancel before Approval arrives: the Approval does nothing.
    let (mut m, mut r, ms, rs) = far_peers(("D142C_M", "D142C_R")).await;
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text = link["text"].as_str().unwrap();
    let intro = rs
        .invite_accept_with_consent(text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    rs.cancel_pending(m.key, now).await.unwrap();
    let _ = deliver_control_try(&rs, &approval, now).await;
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(r.events_named("pair_completed").is_empty());
    m.stop().await;
    r.stop().await;

    // 3. Blocked before Approval arrives: no contact, no completion.
    let (mut m, mut r, ms, rs) = far_peers(("D142B_M", "D142B_R")).await;
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text = link["text"].as_str().unwrap();
    let intro = rs
        .invite_accept_with_consent(text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    pair(&r, Request::ContactBlock { contact: m.id }).await;
    let _ = deliver_control_try(&rs, &approval, now).await;
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(r.events_named("pair_completed").is_empty());
    m.stop().await;
    r.stop().await;

    // 4. Restart after a verified Approval was stored (consent marked): startup auto-finishes.
    let (mut m, mut r, ms, rs) = far_peers(("D142S_M", "D142S_R")).await;
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text = link["text"].as_str().unwrap();
    let intro = rs
        .invite_accept(text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    deliver_control(&rs, &approval, now).await;
    wait_for("old request waits ready", || async {
        !pair(&r, Request::InternetPendingOutgoing).await["ready"]
            .as_array()
            .unwrap()
            .is_empty()
    })
    .await;
    assert_eq!(r.node().state.contact(&m.id), None);
    rs.mark_ready_send_consent_for_test(m.key, now)
        .await
        .unwrap();
    let rid = Arc::new(storage::load_identity(&r.dir.0.join("identity.json")).unwrap());
    r.stop().await;
    start_synthetic_b(&mut r, Vec::new()).await;
    pair(
        &r,
        Request::PairSetOwnName {
            name: "D142S_R".into(),
        },
    )
    .await;
    let fresh =
        TransportStore::new(&r.dir.0.join("pair-internet"), rid).with_pair_ledger(ledger_path(&r));
    r.node().state.attach_internet(fresh.clone());
    wait_for("restart auto finish", || async {
        r.node().state.contact(&m.id) == Some(m.key)
            && fresh.snapshot(now).await.unwrap().bindings.len() == 1
    })
    .await;
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d142_transient_auto_finish_failure_retries_on_pair_tick_without_page() {
    use std::os::unix::fs::PermissionsExt;
    let (mut m, mut r, ms, rs) = far_peers(("D142T_M", "D142T_R")).await;
    let now = now_secs();
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text = link["text"].as_str().unwrap();
    let intro = rs
        .invite_accept_with_consent(text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    // The Approval is stored in the internet store, but the durable completed row in the
    // pairing folder cannot be written: the first automatic finish fails transiently.
    let dir = r.dir.0.clone();
    let old = std::fs::metadata(&dir).unwrap().permissions();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let delivered = deliver_control_try(&rs, &approval, now).await;
    std::fs::set_permissions(&dir, old).unwrap();
    assert!(delivered.is_ok(), "Approval stored");
    wait_for(
        "Approval stays ready after a transient finish failure",
        || async {
            !pair(&r, Request::InternetPendingOutgoing).await["ready"]
                .as_array()
                .unwrap()
                .is_empty()
        },
    )
    .await;
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(r.events_named("pair_completed").is_empty());
    // Node-driven retry: no page, no internet_pending_outgoing/finish/tick request from the app.
    r.node().state.pair_tick_now().await;
    wait_for("the pairing tick finishes the approved request", || async {
        r.node().state.contact(&m.id) == Some(m.key)
            && r.events_named("pair_completed")
                .iter()
                .any(|e| e["details"]["kind"] == "internet_finished")
    })
    .await;
    assert!(
        pair(&r, Request::InternetPendingOutgoing).await["ready"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    pair(&r, Request::PairSaved { public_key: m.key }).await;
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mode2_approval_is_refused_and_never_stored_as_ready() {
    let (mut m, mut r, ms, rs) = far_peers(("M2_M", "M2_R")).await;
    let now = now_secs();
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let intro = rs
        .invite_accept_with_consent(
            link["text"].as_str().unwrap(),
            m.key,
            vec![RELAY.to_owned()],
            now,
        )
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    ms.set_descriptor_mode_for_test(2);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    ms.set_descriptor_mode_for_test(1);
    let err = match deliver_control_try(&rs, &approval, now).await {
        Err(err) => err,
        Ok(_) => panic!("a mode-2 Approval must be refused"),
    };
    assert!(err.contains("contact policy"), "{err}");
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(r.events_named("internet_pending_ready").is_empty());
    assert!(rs.snapshot(now).await.unwrap().bindings.is_empty());
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_finish_backoff_doubles_to_one_hour_and_success_clears_it() {
    use std::os::unix::fs::PermissionsExt;
    let (mut m, mut r, ms, rs) = far_peers(("BK_M", "BK_R")).await;
    let now = now_secs();
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let intro = rs
        .invite_accept_with_consent(
            link["text"].as_str().unwrap(),
            m.key,
            vec![RELAY.to_owned()],
            now,
        )
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    let dir = r.dir.0.clone();
    let old = std::fs::metadata(&dir).unwrap().permissions();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let delivered = deliver_control_try(&rs, &approval, now).await;
    assert!(delivered.is_ok(), "Approval stored");
    wait_for(
        "Approval stays ready after a transient finish failure",
        || async {
            !pair(&r, Request::InternetPendingOutgoing).await["ready"]
                .as_array()
                .unwrap()
                .is_empty()
        },
    )
    .await;
    let a0 = r.node().state.pair_finish_attempts_for_test();
    // First worker tick retries at once, fails, and schedules the first 10 s backoff.
    assert!(r.node().state.pair_tick().await);
    let mut expected = a0 + 1;
    assert_eq!(r.node().state.pair_finish_attempts_for_test(), expected);
    // Not due yet: no attempt, but the short interval is asked for (due in 10 s).
    assert!(r.node().state.pair_tick().await);
    assert_eq!(r.node().state.pair_finish_attempts_for_test(), expected);
    let mut delay = 10_000u64;
    for step in 0..12 {
        // Before due: skipped, no attempt, short interval asked (under a minute left).
        let early = delay.saturating_sub(2_000).max(1);
        r.node().state.pair_pass_time(early);
        assert!(r.node().state.pair_tick().await);
        assert_eq!(
            r.node().state.pair_finish_attempts_for_test(),
            expected,
            "early attempt at step {step}"
        );
        // Due: one attempt, fails, next delay doubles up to one hour.
        r.node().state.pair_pass_time(delay - early);
        expected += 1;
        let short = r.node().state.pair_tick().await;
        assert_eq!(
            r.node().state.pair_finish_attempts_for_test(),
            expected,
            "missing attempt at step {step}"
        );
        let next_delay = delay.saturating_mul(2).min(3_600_000);
        assert_eq!(
            short,
            next_delay <= 60_000,
            "short-interval answer at step {step} with next delay {next_delay}"
        );
        if next_delay > 60_000 {
            // Far in the future: an idle tick asks for no short interval and makes no attempt.
            assert!(!r.node().state.pair_tick().await);
            assert_eq!(r.node().state.pair_finish_attempts_for_test(), expected);
        }
        delay = next_delay;
    }
    assert_eq!(delay, 3_600_000);
    // With the folder writable again the next due tick succeeds and clears the backoff.
    std::fs::set_permissions(&dir, old).unwrap();
    r.node().state.pair_pass_time(delay);
    r.node().state.pair_tick().await;
    expected += 1;
    assert_eq!(r.node().state.pair_finish_attempts_for_test(), expected);
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    assert!(
        r.events_named("pair_completed")
            .iter()
            .any(|e| e["details"]["kind"] == "internet_finished")
    );
    r.node().state.pair_tick().await;
    assert_eq!(r.node().state.pair_finish_attempts_for_test(), expected);
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreadable_forgotten_list_does_not_finish() {
    let (mut m, mut r, ms, rs) = far_peers(("UF_M", "UF_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    deliver_control(&rs, &approval, now).await;
    assert_eq!(
        pair(&r, Request::InternetPendingOutgoing).await["ready"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let path = pair_file(&r, ".pair-forgotten.json");
    std::fs::write(&path, b"not json").unwrap();
    let err = pair_err(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert!(err.contains("store_failed"), "{err}");
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(r.events_named("pair_completed").is_empty());
    std::fs::remove_file(&path).unwrap();
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_between_finish_commit_and_pin_adds_nobody() {
    let (mut m, mut r, ms, rs) = far_peers(("DP_M", "DP_R")).await;
    let now = now_secs();
    let approval = prepare_approval(&m, &r, &ms, &rs, now).await;
    deliver_control(&rs, &approval, now).await;
    r.node().state.pair_delete_after_finish_commit_for_test();
    let err = pair_err(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert!(err.contains("blocked_or_conflict"), "{err}");
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(!r.node().state.internet_only.lock().unwrap().contains(&m.id));
    assert!(r.events_named("pair_completed").is_empty());
    assert!(rs.snapshot(now).await.unwrap().bindings.is_empty());
    m.stop().await;
    r.stop().await;
}

fn strip_send_consent(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.remove("send_consent");
            for child in map.values_mut() {
                strip_send_consent(child);
            }
        }
        serde_json::Value::Array(items) => {
            for child in items {
                strip_send_consent(child);
            }
        }
        _ => {}
    }
}

async fn restart_with_store(peer: &mut Peer, store: TransportStore) {
    peer.node().state.attach_internet(store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d142_restart_after_far_row_and_after_store_commit_recovers() {
    // Restart after the durable completed row (W2) was written, before the store committed.
    let (mut m, mut r, ms, rs) = far_peers(("D142W2_M", "D142W2_R")).await;
    let now = now_secs();
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text = link["text"].as_str().unwrap();
    let invite_id: [u8; 32] = hex::decode(link["invite_id"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let intro = rs
        .invite_accept(text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    deliver_control(&rs, &approval, now).await;
    wait_for("old request ready", || async {
        !pair(&r, Request::InternetPendingOutgoing).await["ready"]
            .as_array()
            .unwrap()
            .is_empty()
    })
    .await;
    assert_eq!(r.node().state.contact(&m.id), None);
    rs.mark_ready_send_consent_for_test(m.key, now)
        .await
        .unwrap();
    assert!(
        r.node()
            .state
            .pair_internet_completed_started(m.key, invite_id, "Maya", now)
            .unwrap()
    );
    let rid = Arc::new(storage::load_identity(&r.dir.0.join("identity.json")).unwrap());
    r.stop().await;
    start_synthetic_b(&mut r, Vec::new()).await;
    pair(
        &r,
        Request::PairSetOwnName {
            name: "D142W2_R".into(),
        },
    )
    .await;
    let fresh =
        TransportStore::new(&r.dir.0.join("pair-internet"), rid).with_pair_ledger(ledger_path(&r));
    restart_with_store(&mut r, fresh.clone()).await;
    wait_for("W2 auto finish", || async {
        r.node().state.contact(&m.id) == Some(m.key)
            && r.events_named("pair_completed")
                .iter()
                .any(|e| e["details"]["kind"] == "internet_finished")
    })
    .await;
    assert_eq!(fresh.snapshot(now).await.unwrap().bindings.len(), 1);
    assert!(
        pair(&r, Request::InternetPendingOutgoing).await["ready"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    pair(&r, Request::PairSaved { public_key: m.key }).await;
    m.stop().await;
    r.stop().await;

    // Restart after the internet store commit (W3), before the pin/event (W4/W5).
    let (mut m, mut r, ms, rs) = far_peers(("D142W3_M", "D142W3_R")).await;
    let now = now_secs();
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text = link["text"].as_str().unwrap();
    let invite_id: [u8; 32] = hex::decode(link["invite_id"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let intro = rs
        .invite_accept(text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    deliver_control(&rs, &approval, now).await;
    wait_for("old request ready", || async {
        !pair(&r, Request::InternetPendingOutgoing).await["ready"]
            .as_array()
            .unwrap()
            .is_empty()
    })
    .await;
    rs.mark_ready_send_consent_for_test(m.key, now)
        .await
        .unwrap();
    assert!(
        r.node()
            .state
            .pair_internet_completed_started(m.key, invite_id, "Maya", now)
            .unwrap()
    );
    rs.finish_pending(m.key, now).await.unwrap();
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(r.events_named("pair_completed").is_empty());
    let rid = Arc::new(storage::load_identity(&r.dir.0.join("identity.json")).unwrap());
    r.stop().await;
    start_synthetic_b(&mut r, Vec::new()).await;
    pair(
        &r,
        Request::PairSetOwnName {
            name: "D142W3_R".into(),
        },
    )
    .await;
    let fresh =
        TransportStore::new(&r.dir.0.join("pair-internet"), rid).with_pair_ledger(ledger_path(&r));
    restart_with_store(&mut r, fresh.clone()).await;
    wait_for("W3 crash repair", || async {
        r.node().state.contact(&m.id) == Some(m.key)
            && r.events_named("pair_completed")
                .iter()
                .any(|e| e["details"]["kind"] == "internet_finished")
    })
    .await;
    assert_eq!(fresh.snapshot(now).await.unwrap().bindings.len(), 1);
    pair(&r, Request::PairSaved { public_key: m.key }).await;
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d142_old_request_without_mark_never_finishes_automatically() {
    let (mut m, mut r, ms, rs) = far_peers(("D142OLD_M", "D142OLD_R")).await;
    let now = now_secs();
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text = link["text"].as_str().unwrap();
    let intro = rs
        .invite_accept(text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    deliver_control(&rs, &approval, now).await;
    wait_for("old ready", || async {
        !pair(&r, Request::InternetPendingOutgoing).await["ready"]
            .as_array()
            .unwrap()
            .is_empty()
    })
    .await;
    let rid = Arc::new(storage::load_identity(&r.dir.0.join("identity.json")).unwrap());
    let auth = r
        .dir
        .0
        .join("pair-internet")
        .join(hex::encode(rid.id().as_bytes()))
        .join("authorization");
    let raw = std::fs::read_to_string(&auth).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
    strip_send_consent(&mut value);
    assert!(!value.to_string().contains("send_consent"));
    r.stop().await;
    std::fs::write(&auth, value.to_string()).unwrap();
    start_synthetic_b(&mut r, Vec::new()).await;
    pair(
        &r,
        Request::PairSetOwnName {
            name: "D142OLD_R".into(),
        },
    )
    .await;
    let fresh =
        TransportStore::new(&r.dir.0.join("pair-internet"), rid).with_pair_ledger(ledger_path(&r));
    restart_with_store(&mut r, fresh).await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(r.events_named("pair_completed").is_empty());
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert_eq!(rows["ready"].as_array().unwrap().len(), 1);
    let done = pair(&r, Request::InternetPendingFinish { public_key: m.key }).await;
    assert_eq!(done["connected"], true);
    assert_eq!(r.node().state.contact(&m.id), Some(m.key));
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d142_invalid_approvals_do_nothing_and_removal_wins() {
    // Block or delete after sending, before the Approval arrives: nothing is pinned or emitted.
    for action in ["block", "forget"] {
        let (mut m, mut r, ms, rs) = far_peers((&format!("D142X_M_{action}"), "D142X_R")).await;
        let now = now_secs();
        let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
        let text = link["text"].as_str().unwrap();
        let intro = rs
            .invite_accept_with_consent(text, m.key, vec![RELAY.to_owned()], now)
            .await
            .unwrap();
        deliver_control(&ms, &intro, now).await;
        let req = ms.requests(now).await.unwrap().remove(0);
        let approval = ms.request_approve(req.id, now).await.unwrap();
        let res = match action {
            "block" => {
                r.node()
                    .request(Request::ContactBlock { contact: m.id })
                    .await
            }
            _ => {
                r.node()
                    .request(Request::ContactForget { contact: m.id })
                    .await
            }
        };
        assert!(res.ok, "{action}: {:?}", res.error);
        assert!(deliver_control_try(&rs, &approval, now).await.is_err());
        assert_eq!(r.node().state.contact(&m.id), None);
        assert!(r.events_named("pair_completed").is_empty());
        let rows = pair(&r, Request::InternetPendingOutgoing).await;
        assert!(rows["pending"].as_array().unwrap().is_empty());
        assert!(rows["ready"].as_array().unwrap().is_empty());
        m.stop().await;
        r.stop().await;
    }

    // Wrong recipient key and an expired invite do nothing.
    let (mut m, mut r, ms, rs) = far_peers(("D142BAD_M", "D142BAD_R")).await;
    let now = now_secs();
    let link = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let text = link["text"].as_str().unwrap();
    let intro = rs
        .invite_accept_with_consent(text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &intro, now).await;
    let req = ms.requests(now).await.unwrap().remove(0);
    let approval = ms.request_approve(req.id, now).await.unwrap();
    let bytes = match &approval.body {
        pathweft_core::internet::records::Body::Approval(b) => b.clone(),
        _ => panic!("expected Approval"),
    };
    assert!(
        rs.receive_test_control(
            [7u8; 32],
            pathweft_core::internet::records::Body::Approval(bytes.clone()),
            now,
        )
        .await
        .is_err()
    );
    assert!(
        deliver_control_try(&rs, &approval, now + 86_400 + 60)
            .await
            .is_err()
    );
    assert_eq!(r.node().state.contact(&m.id), None);
    assert!(r.events_named("pair_completed").is_empty());
    let rows = pair(&r, Request::InternetPendingOutgoing).await;
    assert!(rows["ready"].as_array().unwrap().is_empty());
    m.stop().await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d142_both_sides_share_links_at_once_converge_once() {
    let (mut m, mut r, ms, rs) = far_peers(("D142BOTH_M", "D142BOTH_R")).await;
    let now = now_secs();
    let lm = pair(&m, Request::PairShareLinkCreate { note: None }).await;
    let lr = pair(&r, Request::PairShareLinkCreate { note: None }).await;
    let lm_text = lm["text"].as_str().unwrap();
    let lr_text = lr["text"].as_str().unwrap();
    let lm_id = hex::decode(lm["invite_id"].as_str().unwrap()).unwrap();
    let lr_id = hex::decode(lr["invite_id"].as_str().unwrap()).unwrap();
    // Maya accepts Ravi's link; Ravi accepts Maya's link.
    let maya_intro = ms
        .invite_accept_with_consent(lr_text, r.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&rs, &maya_intro, now).await;
    let ravi_intro = rs
        .invite_accept_with_consent(lm_text, m.key, vec![RELAY.to_owned()], now)
        .await
        .unwrap();
    deliver_control(&ms, &ravi_intro, now).await;
    assert_eq!(
        pair(&m, Request::InternetPendingOutgoing).await["pending"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        pair(&r, Request::InternetPendingOutgoing).await["pending"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let m_req = ms.requests(now).await.unwrap().remove(0);
    let r_req = rs.requests(now).await.unwrap().remove(0);
    // The owner of the smaller invite id approves; the other tap is refused and changes nothing.
    if lm_id < lr_id {
        assert!(rs.request_approve(r_req.id, now).await.is_err());
        assert_eq!(rs.requests(now).await.unwrap().len(), 1);
        let approval = ms.request_approve(m_req.id, now).await.unwrap();
        deliver_control(&rs, &approval, now).await;
        wait_for("Ravi connected by Maya's approval", || async {
            r.node().state.contact(&m.id) == Some(m.key)
                && m.node().state.contact(&r.id) == Some(r.key)
        })
        .await;
        let count = r.events_named("pair_completed").len();
        let _ = deliver_control_try(&rs, &approval, now).await;
        assert_eq!(r.events_named("pair_completed").len(), count);
        assert_eq!(
            r.events_named("pair_completed")
                .iter()
                .filter(|e| e["details"]["kind"] == "internet_finished")
                .count(),
            1
        );
    } else {
        assert!(ms.request_approve(m_req.id, now).await.is_err());
        assert_eq!(ms.requests(now).await.unwrap().len(), 1);
        let approval = rs.request_approve(r_req.id, now).await.unwrap();
        deliver_control(&ms, &approval, now).await;
        wait_for("Maya connected by Ravi's approval", || async {
            m.node().state.contact(&r.id) == Some(r.key)
                && r.node().state.contact(&m.id) == Some(m.key)
        })
        .await;
        let count = m.events_named("pair_completed").len();
        let _ = deliver_control_try(&ms, &approval, now).await;
        assert_eq!(m.events_named("pair_completed").len(), count);
        assert_eq!(
            m.events_named("pair_completed")
                .iter()
                .filter(|e| e["details"]["kind"] == "internet_finished")
                .count(),
            1
        );
    }
    for rows in [
        pair(&m, Request::InternetPendingOutgoing).await,
        pair(&r, Request::InternetPendingOutgoing).await,
    ] {
        assert!(rows["pending"].as_array().unwrap().is_empty());
        assert!(rows["ready"].as_array().unwrap().is_empty());
    }
    assert!(ms.requests(now).await.unwrap().is_empty());
    assert!(rs.requests(now).await.unwrap().is_empty());
    m.stop().await;
    r.stop().await;
}
