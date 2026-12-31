//! Ask to chat node integration & security tests (`docs/ask-to-chat-contract.md`,
//! "Tests that pin this page", plus hostile-stranger memory & write bounds).

use super::*;
use crate::{AppOperation, NearbyAskAnswerKind};
use pathweft_core::ContactCard;
use pathweft_core::discovery::{Code, LinkId};
use pathweft_core::nearby::NearbyMessage;
use pathweft_core::nearby_ask::{
    AskWire, Inner, MAX_BLOCKED, REQUEST_LIFETIME_SECS, REQUEST_NUMBER_BYTES, STEP_DONE, STEP_YES,
    build_card_inner,
};
use pathweft_core::spread::{CLASS_ASK, HaveEntry, LinkMedium, NeighbourKey, SpreadFrame};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};

/// Fixed trusted wall-clock timestamp: 2026-12-29 01:00:00 UTC (exact hour, well before 04:00).
const DAY_0100_SECS: u64 = 1_798_506_000;
const DAY_0350_SECS: u64 = DAY_0100_SECS + 2 * 3600 + 50 * 60;
const DAY_0730_SECS: u64 = DAY_0100_SECS + 6 * 3600 + 30 * 60;
const DAY_0800_SECS: u64 = DAY_0100_SECS + 7 * 3600;
const DAY_0955_SECS: u64 = DAY_0100_SECS + 8 * 3600 + 55 * 60;

async fn start_nearby_clock(
    peer: &mut Peer,
    links: &[&Peer],
    nearby: bool,
    clock: Option<Arc<AtomicU64>>,
) {
    start_nearby_at(peer, links, nearby, clock, None).await;
}

async fn start_nearby_at(
    peer: &mut Peer,
    links: &[&Peer],
    nearby: bool,
    clock: Option<Arc<AtomicU64>>,
    utc_offset_secs: Option<i32>,
) {
    let link_list: Vec<DiscoveryLink> = links
        .iter()
        .map(|p| DiscoveryLink {
            address: p.addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        })
        .collect();
    let mut config = Config {
        name: peer.name.clone(),
        identity: peer.dir.0.join("identity.json"),
        control_socket: peer.dir.0.join("control.sock"),
        listen: peer.addr,
        relay: true,
        contacts: Vec::new(),
        routes: Vec::new(),
        links: link_list,
        discovery: false,
        powered: true,
        mailbox: None,
        pickup: None,
        mailbox_route: None,
        mailbox_route_contacts: Vec::new(),
        feeds: None,
        forward_secrecy: false,
        strict_contacts: Vec::new(),
        public_relay: false,
        adapter_socket: None,
        nearby,
    };
    let events = peer.events.clone();
    let sink: EventSink = Arc::new(move |v| events.lock().unwrap().push(v));
    peer.node = Some(match clock {
        Some(wall) => Node::start_with_nearby_clock(config, sink, wall, utc_offset_secs)
            .await
            .unwrap(),
        None => {
            config.discovery = false;
            Node::start(config, sink).await.unwrap()
        }
    });
    let _ = peer
        .node()
        .request(Request::PairSetOwnName {
            name: peer.name.clone(),
        })
        .await;
}

async fn start_nearby(peer: &mut Peer, links: &[&Peer], nearby: bool) {
    start_nearby_clock(peer, links, nearby, None).await;
}

async fn req_ok(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "request failed: {:?}", response.error);
    response.result.unwrap()
}

async fn req_err(peer: &Peer, request: Request) -> String {
    let response = peer.node().request(request).await;
    assert!(
        !response.ok,
        "expected failure, got ok: {:?}",
        response.result
    );
    response.error.unwrap_or_default()
}

async fn nearby_status(peer: &Peer) -> Value {
    req_ok(peer, Request::NearbyStatus).await
}

async fn nearby_asks(peer: &Peer) -> Value {
    req_ok(peer, Request::NearbyAsks).await
}

async fn read_messages(peer: &Peer) -> Vec<Value> {
    req_ok(
        peer,
        Request::NearbyRead {
            after: None,
            limit: Some(200),
        },
    )
    .await["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

async fn wait_text(peer: &Peer, text: &str) {
    timeout(Duration::from_secs(25), async {
        loop {
            if read_messages(peer).await.iter().any(|m| m["text"] == text) {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never read {text:?}", peer.name));
}

async fn set_name_and_send(peer: &Peer, name: &str, text: &str) -> String {
    req_ok(peer, Request::NearbySetName { name: name.into() }).await;
    req_ok(peer, Request::NearbySend { text: text.into() }).await;
    let msgs = read_messages(peer).await;
    msgs.iter().rev().find(|m| m["text"] == text).unwrap()["author"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn wait_ask_row(peer: &Peer, pred: impl Fn(&Value) -> bool, desc: &str) -> Value {
    timeout(Duration::from_secs(25), async {
        loop {
            let asks = nearby_asks(peer).await;
            if let Some(row) = asks["asks"].as_array().unwrap().iter().find(|r| pred(r)) {
                return row.clone();
            }
            peer.node().state.nearby_tick().await;
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("{} never got ask row ({desc})", peer.name);
    })
}

async fn wait_nearby_devices(peer: &Peer, devices: u64) {
    timeout(Duration::from_secs(10), async {
        loop {
            if nearby_status(peer).await["devices"].as_u64() == Some(devices) {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never had {devices} Nearby device(s)", peer.name));
}

async fn kill_without_saving(peer: &mut Peer) {
    std::fs::set_permissions(&peer.dir.0, std::fs::Permissions::from_mode(0o500)).unwrap();
    peer.stop().await;
    std::fs::set_permissions(&peer.dir.0, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn events_named(peer: &Peer, name: &str) -> Vec<Value> {
    peer.events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e["event"] == name)
        .cloned()
        .collect()
}

fn advance_mono(peer: &Peer, delta_ms: u64) {
    if let Ok(rt) = peer.node().state.nearby_arc() {
        rt.mono_offset_ms.fetch_add(delta_ms, Ordering::Relaxed);
    }
}

/// Wait for a spawned or ticked save to finish (no write in progress and nothing dirty).
async fn wait_nearby_save_idle(peer: &Peer) {
    let rt = peer.node().state.nearby_arc().unwrap();
    timeout(Duration::from_secs(25), async {
        loop {
            let done = {
                let inner = rt.inner.lock().unwrap();
                !inner.saving && !inner.dirty
            };
            if done {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("nearby save did not settle");
}

fn nearby_writes(peer: &Peer) -> usize {
    peer.node()
        .state
        .nearby_arc()
        .unwrap()
        .writes
        .load(Ordering::Relaxed)
}

fn make_num(seed_byte: u8) -> [u8; REQUEST_NUMBER_BYTES] {
    let mut n = [0_u8; REQUEST_NUMBER_BYTES];
    n[0] = seed_byte.max(1);
    n[15] = 0x5a;
    n
}

fn deliver_channel_msg(peer: &Peer, sender: &Identity, name: &str, text: &str, sent_secs: u64) {
    let msg = NearbyMessage::sign(sender, sent_secs as u32, name, text).unwrap();
    peer.node()
        .state
        .nearby_process(vec![pathweft_core::spread::Output::Delivered {
            message: msg,
            shown_wall_secs: Some(sent_secs),
            own: false,
        }]);
}

/// Three nodes A-B-C (B is a pure carrier with no day key): A asks C through B,
/// C inspects report text and says Yes, both pin each other's contacts live and emit
/// `nearby_ask_agreed`, `contact_saved: false` survives a crash/restart (still pinning
/// live and refusing dismiss), and `nearby_ask_saved` -> `contact_saved: true` survives
/// restart and then allows `nearby_ask_dismiss`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_three_nodes_yes_pins_contact_and_contact_saved_survives_restart() {
    let (mut a, mut b, mut c) = (Peer::new("ASK_A"), Peer::new("ASK_B"), Peer::new("ASK_C"));
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a, &c], true).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut c, &[&b], true).await;
    a.wait_bound(1).await;
    b.wait_bound(2).await;
    c.wait_bound(1).await;
    req_ok(&c, Request::PairSetOwnName { name: "Pix".into() }).await;

    // Default switch on, 0 waiting.
    let c_status = nearby_status(&c).await;
    assert_eq!(c_status["asks_allowed"], true);
    assert_eq!(c_status["asks_waiting"], 0);

    // A and C write channel messages (B never writes, pure carrier).
    let a_day = set_name_and_send(&a, "Kite", "hi from A").await;
    let c_day = set_name_and_send(&c, "Juniper", "hi from C").await;
    wait_text(&c, "hi from A").await;
    wait_text(&a, "hi from C").await;

    // A asks C through B.
    let asked = req_ok(
        &a,
        Request::NearbyAsk {
            author: c_day.clone(),
        },
    )
    .await;
    let a_row_id = asked["id"].as_str().unwrap().to_owned();
    assert_eq!(asked["state"], "asked");
    assert_eq!(a_row_id.len(), 32);

    // Outgoing report text is refused.
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAskReportText {
                id: a_row_id.clone()
            }
        )
        .await,
        "nearby_ask_wrong_state"
    );

    // C receives step 1 across B.
    let c_row = wait_ask_row(
        &c,
        |r| r["direction"] == "in" && r["state"] == "waiting" && r["author"] == a_day,
        "waiting on C",
    )
    .await;
    let c_row_id = c_row["id"].as_str().unwrap().to_owned();
    assert_eq!(c_row["name"], "Kite");
    assert_eq!(
        c_row["expires_at_ms"].as_u64().unwrap() - c_row["asked_at_ms"].as_u64().unwrap(),
        REQUEST_LIFETIME_SECS * 1000
    );
    assert_eq!(nearby_status(&c).await["asks_waiting"], 1);
    assert_eq!(nearby_asks(&c).await["waiting"], 1);

    // Nobody learns a contact card without a yes: step 1 has no card on either phone.
    let a_row_waiting = nearby_asks(&a).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == a_row_id)
        .cloned()
        .unwrap();
    for row in [&a_row_waiting, &c_row] {
        assert!(row.get("contact").is_none(), "no contact before yes: {row}");
        assert!(
            row.get("public_key").is_none(),
            "no card key before yes: {row}"
        );
        assert!(row.get("contact_saved").is_none());
    }
    assert_eq!(a.node().contact_key(c.id), None);
    assert_eq!(c.node().contact_key(a.id), None);

    // `nearby_ask_received` event fired with id, name, signs.
    let recv_events = events_named(&c, "nearby_ask_received");
    assert_eq!(recv_events.len(), 1);
    assert_eq!(recv_events[0]["details"]["id"], c_row_id);
    assert_eq!(recv_events[0]["details"]["name"], "Kite");
    assert_eq!(recv_events[0]["details"]["signs"], c_row["signs"]);

    // `nearby_ask_report_text` returns ONLY name, signs, asked_at_ms.
    let report = req_ok(
        &c,
        Request::NearbyAskReportText {
            id: c_row_id.clone(),
        },
    )
    .await;
    let report_obj = report.as_object().unwrap();
    assert_eq!(report_obj.len(), 3);
    assert_eq!(report["name"], "Kite");
    assert_eq!(report["signs"], c_row["signs"]);
    assert_eq!(report["asked_at_ms"], c_row["asked_at_ms"]);

    // C answers Yes -> step 2 goes through B to A -> step 3 goes through B to C.
    let ans = req_ok(
        &c,
        Request::NearbyAskAnswer {
            id: c_row_id.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;
    assert_eq!(ans["state"], "yes_sent");

    let a_agreed = wait_ask_row(
        &a,
        |r| r["id"] == a_row_id && r["state"] == "agreed",
        "agreed on A",
    )
    .await;
    assert_eq!(a_agreed["direction"], "out");
    assert_eq!(a_agreed["contact"], json!(c.id));
    assert_eq!(a_agreed["public_key"], json!(c.key));
    assert_eq!(a_agreed["card_name"], "Pix");
    assert_eq!(a_agreed["contact_saved"], false);
    assert_eq!(a.node().contact_key(c.id), Some(c.key));

    let c_agreed = wait_ask_row(
        &c,
        |r| r["id"] == c_row_id && r["state"] == "agreed",
        "agreed on C",
    )
    .await;
    assert_eq!(c_agreed["direction"], "in");
    assert_eq!(c_agreed["contact"], json!(a.id));
    assert_eq!(c_agreed["public_key"], json!(a.key));
    assert_eq!(c_agreed["card_name"], "ASK_A");
    assert_eq!(c_agreed["contact_saved"], false);
    assert_eq!(c.node().contact_key(a.id), Some(a.key));

    // Both emitted `nearby_ask_agreed`.
    let a_ev = events_named(&a, "nearby_ask_agreed");
    assert_eq!(a_ev.len(), 1);
    assert_eq!(a_ev[0]["details"]["id"], a_row_id);
    assert_eq!(a_ev[0]["details"]["contact"], json!(c.id));
    assert_eq!(a_ev[0]["details"]["public_key"], json!(c.key));
    assert_eq!(a_ev[0]["details"]["card_name"], "Pix");
    assert_eq!(a_ev[0]["details"]["name"], "Juniper");
    assert_eq!(a_ev[0]["details"]["signs"].as_str().unwrap().len(), 4);

    let c_ev = events_named(&c, "nearby_ask_agreed");
    assert_eq!(c_ev.len(), 1);
    assert_eq!(c_ev[0]["details"]["id"], c_row_id);
    assert_eq!(c_ev[0]["details"]["contact"], json!(a.id));

    // Unsaved agreed row refuses dismiss.
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAskDismiss {
                id: a_row_id.clone()
            }
        )
        .await,
        "nearby_ask_wrong_state"
    );

    // Crash/restart A WITHOUT calling `nearby_ask_saved` (no stop-save!).
    kill_without_saving(&mut a).await;
    start_nearby(&mut a, &[&b], true).await;

    // After restart, `contact_saved` is STILL false, card is still offered, AND C is re-pinned live!
    assert_eq!(
        a.node().contact_key(c.id),
        Some(c.key),
        "unsaved agreed contact must be pinned live again after restart"
    );
    let a_after_crash = nearby_asks(&a).await;
    let row = a_after_crash["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == a_row_id)
        .expect("agreed row missing after crash");
    assert_eq!(row["state"], "agreed");
    assert_eq!(row["contact_saved"], false);
    assert_eq!(row["contact"], json!(c.id));
    assert_eq!(row["public_key"], json!(c.key));
    assert_eq!(row["card_name"], "Pix");

    // Now confirm saved -> survives another crash/restart -> dismiss succeeds.
    req_ok(
        &a,
        Request::NearbyAskSaved {
            id: a_row_id.clone(),
        },
    )
    .await;
    kill_without_saving(&mut a).await;
    start_nearby(&mut a, &[&b], true).await;
    let row2 = nearby_asks(&a).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == a_row_id)
        .expect("saved agreed row missing after restart")
        .clone();
    assert_eq!(row2["state"], "agreed");
    assert_eq!(row2["contact_saved"], true);
    assert!(row2.get("contact").is_none());

    req_ok(
        &a,
        Request::NearbyAskDismiss {
            id: a_row_id.clone(),
        },
    )
    .await;
    assert!(
        nearby_asks(&a).await["asks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["id"] != a_row_id)
    );

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Not now: C chooses `not_now`, nothing is sent to A (A stays `asked`),
/// and replaying the exact same step-1 bytes to C stays dead with zero disk writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_not_now_sends_nothing_and_replay_stays_dead() {
    let (mut a, mut b, mut c) = (Peer::new("NN_A"), Peer::new("NN_B"), Peer::new("NN_C"));
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a, &c], true).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut c, &[&b], true).await;
    a.wait_bound(1).await;
    b.wait_bound(2).await;
    c.wait_bound(1).await;

    let a_day = set_name_and_send(&a, "Kite", "nn hello A").await;
    let c_day = set_name_and_send(&c, "Juniper", "nn hello C").await;
    wait_text(&c, "nn hello A").await;
    wait_text(&a, "nn hello C").await;

    let asked = req_ok(&a, Request::NearbyAsk { author: c_day }).await;
    let a_row_id = asked["id"].as_str().unwrap().to_owned();

    let c_row = wait_ask_row(&c, |r| r["state"] == "waiting", "waiting on C").await;
    let c_row_id = c_row["id"].as_str().unwrap().to_owned();

    // Grab the exact step-1 wire bytes from A before C declines.
    let step1_wire = {
        let rt = a.node().state.nearby_arc().unwrap();
        let inner = rt.inner.lock().unwrap();
        let a_pk: PublicKey = a_day.parse().unwrap();
        let c_pk = c_row["author"].as_str().unwrap();
        let _ = c_pk;
        let rows = inner.ask.state.rows(rt.clock().wall_secs.unwrap(), &[]);
        inner
            .ask
            .state
            .stored_step_wire(&a_pk, &rows[0].peer_day)
            .unwrap()
            .to_vec()
    };

    let ans = req_ok(
        &c,
        Request::NearbyAskAnswer {
            id: c_row_id.clone(),
            answer: NearbyAskAnswerKind::NotNow,
        },
    )
    .await;
    assert_eq!(ans["state"], "not_now");
    assert_eq!(nearby_status(&c).await["asks_waiting"], 0);

    // Wait a moment and confirm A still sees `asked` (nothing sent to A).
    sleep(Duration::from_millis(1200)).await;
    let a_rows = nearby_asks(&a).await;
    let a_row = a_rows["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == a_row_id)
        .unwrap();
    assert_eq!(a_row["state"], "asked");

    // Replaying the exact same step-1 wire directly into C's commit path does nothing and causes 0 writes.
    let writes_before = nearby_writes(&c);
    let recv_before = events_named(&c, "nearby_ask_received").len();
    let rt_c = c.node().state.nearby_arc().unwrap();
    let step1_id = pathweft_core::nearby_ask::ask_id_from_wire(&step1_wire).unwrap();
    c.node()
        .state
        .nearby_ask_commit_item(
            &rt_c,
            crate::node::nearby_ask::AskCommitItem {
                id: step1_id,
                wire: step1_wire,
            },
        )
        .await;
    assert_eq!(
        nearby_writes(&c),
        writes_before,
        "declined replay wrote to disk"
    );
    assert_eq!(events_named(&c, "nearby_ask_received").len(), recv_before);
    assert_eq!(nearby_status(&c).await["asks_waiting"], 0);

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Expiry after 6 hours: `asked` -> `no_answer` (with `day_ended: false` before 04:00),
/// `waiting` -> `expired`, and `yes_sent` -> `expired`; dismiss works on ended rows only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_expiry_after_six_hours_for_asked_waiting_and_yes_sent() {
    let t0 = DAY_0800_SECS; // 08:00 UTC -> next 04:00 is 20 hours later, so +6h (14:00) is same day!
    let clock = Arc::new(AtomicU64::new(t0 * 1000));
    let (mut a, mut b, mut c) = (Peer::new("EXP_A"), Peer::new("EXP_B"), Peer::new("EXP_C"));
    start_nearby_clock(&mut a, &[&b], true, Some(clock.clone())).await;
    start_nearby_clock(&mut b, &[&a, &c], true, Some(clock.clone())).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby_clock(&mut c, &[&b], true, Some(clock.clone())).await;
    a.wait_bound(1).await;
    b.wait_bound(2).await;
    c.wait_bound(1).await;

    for p in [&a, &b, &c] {
        req_ok(p, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    }

    let _a_day = set_name_and_send(&a, "Kite", "exp A").await;
    let c_day = set_name_and_send(&c, "Juniper", "exp C").await;
    wait_text(&c, "exp A").await;
    wait_text(&a, "exp C").await;

    let asked = req_ok(&a, Request::NearbyAsk { author: c_day }).await;
    let a_row_id = asked["id"].as_str().unwrap().to_owned();
    let c_row = wait_ask_row(&c, |r| r["state"] == "waiting", "waiting on C").await;
    let c_row_id = c_row["id"].as_str().unwrap().to_owned();

    // Active rows refuse dismiss.
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAskDismiss {
                id: a_row_id.clone()
            }
        )
        .await,
        "nearby_ask_wrong_state"
    );
    assert_eq!(
        req_err(
            &c,
            Request::NearbyAskDismiss {
                id: c_row_id.clone()
            }
        )
        .await,
        "nearby_ask_wrong_state"
    );

    // Advance +6h + 10s (14:00:10 UTC, still before next 04:00 -> day_ended is false).
    clock.store((t0 + REQUEST_LIFETIME_SECS + 10) * 1000, Ordering::Relaxed);
    a.node().state.nearby_tick().await;
    c.node().state.nearby_tick().await;

    let a_row = nearby_asks(&a).await["asks"][0].clone();
    assert_eq!(a_row["state"], "no_answer");
    assert_eq!(a_row["day_ended"], false);

    let c_row_after = nearby_asks(&c).await["asks"][0].clone();
    assert_eq!(c_row_after["state"], "expired");
    assert_eq!(nearby_status(&c).await["asks_waiting"], 0);

    // Ended rows allow dismiss.
    req_ok(&a, Request::NearbyAskDismiss { id: a_row_id }).await;
    req_ok(&c, Request::NearbyAskDismiss { id: c_row_id }).await;

    // Now test `yes_sent` expiry: D asks C, C answers `yes`, step 3 never arrives, +6h -> `expired`.
    let t1 = t0 + REQUEST_LIFETIME_SECS + 60;
    clock.store(t1 * 1000, Ordering::Relaxed);
    let d_day = Identity::generate().unwrap();
    deliver_channel_msg(&c, &d_day, "Fern", "hi from D", t1);
    let c_day_pk = {
        let rt = c.node().state.nearby_arc().unwrap();
        let inner = rt.inner.lock().unwrap();
        inner.days.current_public_key(t1).unwrap()
    };
    let wire_d = AskWire::seal_and_sign(
        &d_day,
        c_day_pk,
        t1 as u32,
        &Inner::Ask {
            number: make_num(77),
        },
    )
    .unwrap();
    let rt_c = c.node().state.nearby_arc().unwrap();
    c.node()
        .state
        .nearby_ask_commit_item(
            &rt_c,
            crate::node::nearby_ask::AskCommitItem {
                id: wire_d.spread_id(),
                wire: wire_d.wire_bytes().to_vec(),
            },
        )
        .await;
    let d_row_id = nearby_asks(&c).await["asks"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    req_ok(
        &c,
        Request::NearbyAskAnswer {
            id: d_row_id.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;
    assert_eq!(nearby_asks(&c).await["asks"][0]["state"], "yes_sent");
    assert_eq!(
        req_err(
            &c,
            Request::NearbyAskDismiss {
                id: d_row_id.clone()
            }
        )
        .await,
        "nearby_ask_wrong_state"
    );

    clock.store((t1 + REQUEST_LIFETIME_SECS + 10) * 1000, Ordering::Relaxed);
    c.node().state.nearby_tick().await;
    assert_eq!(nearby_asks(&c).await["asks"][0]["state"], "expired");
    req_ok(&c, Request::NearbyAskDismiss { id: d_row_id }).await;

    // Ended rows are removed 30 hours after the ask.
    clock.store((t0 + 30 * 3600 + 60) * 1000, Ordering::Relaxed);
    a.node().state.nearby_tick().await;
    c.node().state.nearby_tick().await;
    assert!(
        nearby_asks(&a).await["asks"].as_array().unwrap().is_empty(),
        "ended rows must leave after 30 hours"
    );
    assert!(
        nearby_asks(&c).await["asks"].as_array().unwrap().is_empty(),
        "ended rows must leave after 30 hours"
    );

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Both ask at once through relay B: smaller day key plays A, both reach `agreed` with
/// ONE row (`direction: "out"`, `state: "agreed"`), and tapping Ask on a waiting incoming
/// row acts as Yes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_both_at_once_through_relay_agrees_with_one_row() {
    let (mut a, mut b, mut c) = (
        Peer::new("BOTH_A"),
        Peer::new("BOTH_B"),
        Peer::new("BOTH_C"),
    );
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a, &c], true).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut c, &[&b], true).await;
    a.wait_bound(1).await;
    b.wait_bound(2).await;
    c.wait_bound(1).await;

    let a_day = set_name_and_send(&a, "Kite", "both A").await;
    let c_day = set_name_and_send(&c, "Juniper", "both C").await;
    wait_text(&c, "both A").await;
    wait_text(&a, "both C").await;

    // Stop relay B briefly so both A and C create outgoing asks before either crosses B.
    b.stop().await;
    // Wait until A and C observe B's disconnect and record `last_down` at current mono time.
    sleep(Duration::from_millis(300)).await;
    a.node().state.nearby_tick().await;
    c.node().state.nearby_tick().await;
    let a_asked = req_ok(&a, Request::NearbyAsk { author: c_day }).await;
    let c_asked = req_ok(&c, Request::NearbyAsk { author: a_day }).await;
    assert_eq!(a_asked["state"], "asked");
    assert_eq!(c_asked["state"], "asked");

    // Bring relay B back up: advance monotonic time past nearby.rs's 60s KEY_CHURN_WAIT_MS
    // on A and C (B's restart minted a fresh link_identity), then both step 1s cross B!
    advance_mono(&a, 65_000);
    advance_mono(&c, 65_000);
    start_nearby(&mut b, &[&a, &c], true).await;
    b.wait_bound(2).await;
    // Let discovery re-sync, then advance past any late last_down recorded during reconnect.
    sleep(Duration::from_millis(300)).await;
    advance_mono(&a, 65_000);
    advance_mono(&c, 65_000);
    a.node().state.nearby_tick().await;
    b.node().state.nearby_tick().await;
    c.node().state.nearby_tick().await;

    let a_row = wait_ask_row(&a, |r| r["state"] == "agreed", "A agreed both-at-once").await;
    let c_row = wait_ask_row(&c, |r| r["state"] == "agreed", "C agreed both-at-once").await;

    assert_eq!(nearby_asks(&a).await["asks"].as_array().unwrap().len(), 1);
    assert_eq!(nearby_asks(&c).await["asks"].as_array().unwrap().len(), 1);
    assert_eq!(a_row["direction"], "out");
    assert_eq!(c_row["direction"], "out");
    assert_eq!(a.node().contact_key(c.id), Some(c.key));
    assert_eq!(c.node().contact_key(a.id), Some(a.key));

    // Also test tapping Ask on an already-waiting incoming row acts as Yes (`yes_sent`).
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let d_day = Identity::generate().unwrap();
    deliver_channel_msg(&a, &d_day, "Moss", "hello from D", now);
    let a_pk = {
        let rt = a.node().state.nearby_arc().unwrap();
        let inner = rt.inner.lock().unwrap();
        inner.days.current_public_key(now).unwrap()
    };
    let wire_d = AskWire::seal_and_sign(
        &d_day,
        a_pk,
        now as u32,
        &Inner::Ask {
            number: make_num(42),
        },
    )
    .unwrap();
    let rt_a = a.node().state.nearby_arc().unwrap();
    a.node()
        .state
        .nearby_ask_commit_item(
            &rt_a,
            crate::node::nearby_ask::AskCommitItem {
                id: wire_d.spread_id(),
                wire: wire_d.wire_bytes().to_vec(),
            },
        )
        .await;
    let tap_ask = req_ok(
        &a,
        Request::NearbyAsk {
            author: d_day.public_key().to_string(),
        },
    )
    .await;
    assert_eq!(tap_ask["state"], "yes_sent");

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Link-key rotation on one side must not leave the other side down: each side
/// clears its received proofs when its own key rotates, so a verified proof has
/// to make us prove ourselves again. A's key rotates at 04:00 UTC, B's (offset
/// -1 h) at 05:00 UTC; a note from A must still reach B after both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_key_rotation_keeps_neighbour_proof_exchange() {
    let clock = Arc::new(AtomicU64::new(DAY_0100_SECS * 1000));
    let (mut a, mut b) = (Peer::new("ROT_A"), Peer::new("ROT_B"));
    start_nearby_at(&mut a, &[&b], true, Some(clock.clone()), Some(0)).await;
    start_nearby_at(&mut b, &[&a], true, Some(clock.clone()), Some(-3600)).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    wait_nearby_devices(&a, 1).await;
    wait_nearby_devices(&b, 1).await;

    req_ok(
        &a,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    req_ok(
        &b,
        Request::NearbySetName {
            name: "Juniper".into(),
        },
    )
    .await;
    req_ok(
        &a,
        Request::NearbySend {
            text: "before rotation".into(),
        },
    )
    .await;
    wait_text(&b, "before rotation").await;

    // 04:00 UTC: A's local 04:00 rotates A's link key; B (UTC-1) rotates at 05:00 UTC.
    clock.store((DAY_0100_SECS + 3 * 3600) * 1000, Ordering::Relaxed);
    advance_mono(&a, 65_000);
    advance_mono(&b, 65_000);
    a.node().state.nearby_tick().await;
    b.node().state.nearby_tick().await;
    req_ok(
        &a,
        Request::NearbySend {
            text: "after A rotated".into(),
        },
    )
    .await;
    wait_text(&b, "after A rotated").await;

    // 05:00 UTC: B rotates its link key and drops its proof keys. A sees B's new
    // key and must prove itself again, or B stays down and loses A's notes.
    clock.store((DAY_0100_SECS + 4 * 3600) * 1000, Ordering::Relaxed);
    // Past the 3 s proof-verify spacing, but less than the 5 s proof resend.
    advance_mono(&a, 3_100);
    advance_mono(&b, 3_100);
    b.node().state.nearby_tick().await;
    a.node().state.nearby_tick().await;
    req_ok(
        &a,
        Request::NearbySend {
            text: "after B rotated".into(),
        },
    )
    .await;
    timeout(Duration::from_secs(10), async {
        loop {
            a.node().state.nearby_tick().await;
            b.node().state.nearby_tick().await;
            if read_messages(&b)
                .await
                .iter()
                .any(|m| m["text"] == "after B rotated")
            {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("B stayed down after its link-key rotation");

    a.stop().await;
    b.stop().await;
}

/// Day change between ask and answer (D3) AND restore order (`AskState` first, then
/// `DayIdentityManager::restore` with `needed_day_keys`):
/// C writes at 01:00 (channel retention ends 07:00), A asks C at 03:50 (day ends 04:00,
/// request ends 09:50), C crashes and restarts at 07:30 (past 04:00 AND past 07:00!),
/// C's old day key survives restart because of `needed_day_keys`, C answers Yes at 08:00,
/// and both complete! Also checks `day_ended: true` on an unanswered ask at 09:55.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_day_change_at_4am_answer_at_0800_and_day_ended_and_restore_order() {
    let clock = Arc::new(AtomicU64::new(DAY_0100_SECS * 1000));
    let (mut a, mut b, mut c) = (Peer::new("D3_A"), Peer::new("D3_B"), Peer::new("D3_C"));
    start_nearby_clock(&mut a, &[&b], true, Some(clock.clone())).await;
    start_nearby_clock(&mut b, &[&a, &c], true, Some(clock.clone())).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby_clock(&mut c, &[&b], true, Some(clock.clone())).await;
    a.wait_bound(1).await;
    b.wait_bound(2).await;
    c.wait_bound(1).await;

    for p in [&a, &b, &c] {
        req_ok(p, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    }

    // 01:00 UTC: C writes its channel message (last_used_at = 01:00 -> channel retention ends 07:00).
    let c_day = set_name_and_send(&c, "Juniper", "01:00 from C").await;
    wait_text(&a, "01:00 from C").await;

    // 03:50 UTC: A writes its channel message and asks C through B.
    clock.store(DAY_0350_SECS * 1000, Ordering::Relaxed);
    let a_old_day = set_name_and_send(&a, "Kite", "03:50 from A").await;
    wait_text(&c, "03:50 from A").await;

    // Also note a fourth peer D at 03:50 so A can ask D and verify `day_ended: true` at 09:55.
    let d_day = Identity::generate().unwrap();
    deliver_channel_msg(&a, &d_day, "Willow", "03:50 from D", DAY_0350_SECS);
    let d_ask = req_ok(
        &a,
        Request::NearbyAsk {
            author: d_day.public_key().to_string(),
        },
    )
    .await;
    let d_row_id = d_ask["id"].as_str().unwrap().to_owned();

    let a_ask = req_ok(&a, Request::NearbyAsk { author: c_day }).await;
    let a_row_id = a_ask["id"].as_str().unwrap().to_owned();
    let c_row = wait_ask_row(&c, |r| r["state"] == "waiting", "waiting on C at 03:50").await;
    let c_row_id = c_row["id"].as_str().unwrap().to_owned();

    // Advance to 07:30 UTC (3h 40m later): past 04:00 day change AND past C's 07:00 channel-key retention!
    clock.store(DAY_0730_SECS * 1000, Ordering::Relaxed);
    advance_mono(&a, (DAY_0730_SECS - DAY_0350_SECS) * 1000);
    advance_mono(&b, (DAY_0730_SECS - DAY_0350_SECS) * 1000);

    // Restart C at 07:30 UTC! Restore MUST read AskState first and pass needed_day_keys to
    // DayIdentityManager::restore, otherwise C's 01:00 day key would be pruned on startup.
    c.stop().await;
    start_nearby_clock(&mut c, &[&b], true, Some(clock.clone())).await;
    req_ok(&c, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    c.wait_bound(1).await;
    wait_nearby_devices(&c, 1).await;
    advance_mono(&b, 65_000);

    // Also advance A past 04:00 and rotate A's day key with a new message (needed_day_keys
    // must protect A's 03:50 key during rotation too!).
    clock.store(DAY_0800_SECS * 1000, Ordering::Relaxed);
    advance_mono(&a, (DAY_0800_SECS - DAY_0730_SECS) * 1000);
    advance_mono(&b, (DAY_0800_SECS - DAY_0730_SECS) * 1000);
    advance_mono(&c, (DAY_0800_SECS - DAY_0730_SECS) * 1000);
    a.node().state.nearby_tick().await;
    b.node().state.nearby_tick().await;
    c.node().state.nearby_tick().await;
    req_ok(
        &a,
        Request::NearbySend {
            text: "08:00 new day A".into(),
        },
    )
    .await;
    let a_new_day = read_messages(&a)
        .await
        .iter()
        .rev()
        .find(|m| m["text"] == "08:00 new day A")
        .unwrap()["author"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(a_old_day, a_new_day, "the new day has a new day key");
    let a_old_pk: PublicKey = a_old_day.parse().unwrap();
    let a_new_pk: PublicKey = a_new_day.parse().unwrap();
    assert_ne!(
        pathweft_core::nearby::author_signs(&a_old_pk),
        pathweft_core::nearby::author_signs(&a_new_pk),
        "the new day has new signs"
    );
    // The waiting row on C still shows the old day key and its old signs.
    let c_waiting = nearby_asks(&c).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == c_row_id)
        .cloned()
        .unwrap();
    assert_eq!(
        c_waiting["signs"],
        pathweft_core::nearby::author_signs(&a_old_pk)
    );

    // At 08:00 UTC, C answers Yes using its retained 01:00 day key!
    let ans = req_ok(
        &c,
        Request::NearbyAskAnswer {
            id: c_row_id.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;
    assert_eq!(ans["state"], "yes_sent");

    timeout(Duration::from_secs(60), async {
        loop {
            a.node().state.nearby_tick().await;
            b.node().state.nearby_tick().await;
            c.node().state.nearby_tick().await;
            let a_rows = nearby_asks(&a).await;
            let c_rows = nearby_asks(&c).await;
            let a_ok = a_rows["asks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == a_row_id && r["state"] == "agreed");
            let c_ok = c_rows["asks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == c_row_id && r["state"] == "agreed");
            if a_ok && c_ok {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("A and C did not agree at 08:00");
    assert_eq!(a.node().contact_key(c.id), Some(c.key));
    assert_eq!(c.node().contact_key(a.id), Some(a.key));

    // At 09:55 UTC (past 6h and past D's 04:00 day end), A's unanswered ask to D shows `day_ended: true`.
    clock.store(DAY_0955_SECS * 1000, Ordering::Relaxed);
    a.node().state.nearby_tick().await;
    let d_row = nearby_asks(&a).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == d_row_id)
        .unwrap()
        .clone();
    assert_eq!(d_row["state"], "no_answer");
    assert_eq!(d_row["day_ended"], true);

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Step 3 lost and the same step 2 bytes resent: A produces ONE step 3 (byte-for-byte
/// identical), causes ZERO extra disk writes on the repeated step 2, and C completes on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_step3_lost_and_same_step2_resent_produces_one_step3() {
    let (mut a, mut b, mut c) = (Peer::new("S3_A"), Peer::new("S3_B"), Peer::new("S3_C"));
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a, &c], true).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut c, &[&b], true).await;
    a.wait_bound(1).await;
    b.wait_bound(2).await;
    c.wait_bound(1).await;

    let a_day = set_name_and_send(&a, "Kite", "s3 A").await;
    let c_day = set_name_and_send(&c, "Juniper", "s3 C").await;
    wait_text(&c, "s3 A").await;
    wait_text(&a, "s3 C").await;

    let asked = req_ok(
        &a,
        Request::NearbyAsk {
            author: c_day.clone(),
        },
    )
    .await;
    let a_row_id = asked["id"].as_str().unwrap().to_owned();
    let c_row = wait_ask_row(&c, |r| r["state"] == "waiting", "waiting on C").await;
    let c_row_id = c_row["id"].as_str().unwrap().to_owned();

    // Stop relay B so C seals step 2 (`Yes`) locally without delivering step 3 yet.
    b.stop().await;
    sleep(Duration::from_millis(300)).await;
    a.node().state.nearby_tick().await;
    c.node().state.nearby_tick().await;
    req_ok(
        &c,
        Request::NearbyAskAnswer {
            id: c_row_id.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;

    // Extract C's exact sealed step-2 (`Yes`) wire bytes.
    let yes_wire = {
        let rt = c.node().state.nearby_arc().unwrap();
        let inner = rt.inner.lock().unwrap();
        let c_pk: PublicKey = c_day.parse().unwrap();
        let a_pk: PublicKey = a_day.parse().unwrap();
        inner
            .ask
            .state
            .stored_step_wire(&c_pk, &a_pk)
            .unwrap()
            .to_vec()
    };
    let yes_id = pathweft_core::nearby_ask::ask_id_from_wire(&yes_wire).unwrap();

    // Deliver step 2 to A while B is down (so step 3 is "lost" and never reaches C).
    let rt_a = a.node().state.nearby_arc().unwrap();
    a.node()
        .state
        .nearby_ask_commit_item(
            &rt_a,
            crate::node::nearby_ask::AskCommitItem {
                id: yes_id,
                wire: yes_wire.clone(),
            },
        )
        .await;
    let a_row = nearby_asks(&a).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == a_row_id)
        .unwrap()
        .clone();
    assert_eq!(a_row["state"], "agreed");
    assert_eq!(nearby_asks(&c).await["asks"][0]["state"], "yes_sent");

    // A neighbour that offers the known step 2 (Yes) must not get step 3 (Done) at once.
    {
        let mut inner = rt_a.inner.lock().unwrap();
        let clock = rt_a.clock();
        let link = LinkId(90);
        let nb_key = NeighbourKey([9; 16]);
        let own_code = Code([10; 16]);
        let peer_code = Code([11; 16]);
        inner
            .ask
            .spreader
            .neighbour_up(clock, link, nb_key, LinkMedium::Wifi, own_code, peer_code);
        let yes = AskWire::decode_verified(&yes_wire).unwrap();
        let have = SpreadFrame::Have {
            sender: peer_code,
            class: CLASS_ASK,
            entries: vec![yes.have_entry(8, 0)],
        };
        let result = inner
            .ask
            .spreader
            .handle_frame(clock, link, have, &|_| true);
        assert!(
            result
                .sends
                .iter()
                .all(|(_, frame)| !matches!(frame, SpreadFrame::Have { .. })),
            "A must not offer step 3 at once to a neighbour offering step 2: {:?}",
            result.sends
        );
    }

    // Capture A's first (and only) step-3 (`Done`) wire bytes.
    let done_wire_1 = {
        let inner = rt_a.inner.lock().unwrap();
        let a_pk: PublicKey = a_day.parse().unwrap();
        let c_pk: PublicKey = c_day.parse().unwrap();
        inner
            .ask
            .state
            .stored_step_wire(&a_pk, &c_pk)
            .unwrap()
            .to_vec()
    };

    // Resend the EXACT same step-2 bytes to A (simulating lost step 3):
    // must cause ZERO extra disk writes and keep the exact same step-3 bytes.
    let writes_before = nearby_writes(&a);
    // Clear `delivered_to_ask` on `yes_id` if present so commit actually runs `receive_yes` again.
    a.node()
        .state
        .nearby_ask_commit_item(
            &rt_a,
            crate::node::nearby_ask::AskCommitItem {
                id: yes_id,
                wire: yes_wire.clone(),
            },
        )
        .await;
    assert_eq!(
        nearby_writes(&a),
        writes_before,
        "repeated Yes must not trigger a disk write"
    );
    let done_wire_2 = {
        let inner = rt_a.inner.lock().unwrap();
        let a_pk: PublicKey = a_day.parse().unwrap();
        let c_pk: PublicKey = c_day.parse().unwrap();
        inner
            .ask
            .state
            .stored_step_wire(&a_pk, &c_pk)
            .unwrap()
            .to_vec()
    };
    assert_eq!(done_wire_1, done_wire_2, "A must produce only one step 3");

    // Now reconnect relay B: advance monotonic time past KEY_CHURN_WAIT_MS on A and C,
    // then A's held step 3 spreads across B to C and C reaches `agreed`!
    advance_mono(&a, 65_000);
    advance_mono(&c, 65_000);
    start_nearby(&mut b, &[&a, &c], true).await;
    b.wait_bound(2).await;
    sleep(Duration::from_millis(300)).await;
    advance_mono(&a, 65_000);
    advance_mono(&c, 65_000);
    a.node().state.nearby_tick().await;
    b.node().state.nearby_tick().await;
    c.node().state.nearby_tick().await;
    wait_ask_row(
        &c,
        |r| r["id"] == c_row_id && r["state"] == "agreed",
        "C gets Done",
    )
    .await;
    assert_eq!(c.node().contact_key(a.id), Some(a.key));

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Restart (crash without stop-save) in every contract state: `asked`, `waiting`, `yes_sent`,
/// `agreed` (unsaved), `agreed` (saved), `not_now`, `no_answer`, `expired`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_restart_in_every_state() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("RST_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;

    let t0 = DAY_0800_SECS;
    let my_day_pk = {
        let rt = node.node().state.nearby_arc().unwrap();
        let inner = rt.inner.lock().unwrap();
        inner.days.current_public_key(t0).unwrap()
    };

    // 1. Outgoing `asked` (peer1)
    let p1 = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p1, "PeerOne", "m1", t0);
    let r_asked = req_ok(
        &node,
        Request::NearbyAsk {
            author: p1.public_key().to_string(),
        },
    )
    .await;
    let id_asked = r_asked["id"].as_str().unwrap().to_owned();

    // 2. Incoming `waiting` (peer2)
    let p2 = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p2, "PeerTwo", "m2", t0);
    let w2 = AskWire::seal_and_sign(
        &p2,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(2),
        },
    )
    .unwrap();
    let rt = node.node().state.nearby_arc().unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w2.spread_id(),
                wire: w2.wire_bytes().to_vec(),
            },
        )
        .await;
    let id_waiting = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == p2.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 3. Incoming `yes_sent` (peer3)
    let p3 = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p3, "PeerThree", "m3", t0);
    let w3 = AskWire::seal_and_sign(
        &p3,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(3),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w3.spread_id(),
                wire: w3.wire_bytes().to_vec(),
            },
        )
        .await;
    let id_yes = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == p3.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    req_ok(
        &node,
        Request::NearbyAskAnswer {
            id: id_yes.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;

    // 4. Incoming `not_now` (peer4)
    let p4 = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p4, "PeerFour", "m4", t0);
    let w4 = AskWire::seal_and_sign(
        &p4,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(4),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w4.spread_id(),
                wire: w4.wire_bytes().to_vec(),
            },
        )
        .await;
    let id_not_now = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == p4.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    req_ok(
        &node,
        Request::NearbyAskAnswer {
            id: id_not_now.clone(),
            answer: NearbyAskAnswerKind::NotNow,
        },
    )
    .await;

    // 5. Incoming `agreed` unsaved (peer5) & 6. Incoming `agreed` saved (peer6)
    let p5_day = Identity::generate().unwrap();
    let p5_contact = Identity::generate().unwrap();
    let p5_card = ContactCard::new(p5_contact.public_key(), Some("Five".into())).unwrap();
    deliver_channel_msg(&node, &p5_day, "PeerFive", "m5", t0);
    let n5 = make_num(5);
    let w5_ask =
        AskWire::seal_and_sign(&p5_day, my_day_pk, t0 as u32, &Inner::Ask { number: n5 }).unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w5_ask.spread_id(),
                wire: w5_ask.wire_bytes().to_vec(),
            },
        )
        .await;
    let id_agreed_unsaved = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == p5_day.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    req_ok(
        &node,
        Request::NearbyAskAnswer {
            id: id_agreed_unsaved.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;
    let done5_inner = build_card_inner(
        STEP_DONE,
        &p5_contact,
        p5_card,
        n5,
        &p5_day.public_key(),
        &my_day_pk,
    )
    .unwrap();
    let w5_done = AskWire::seal_and_sign(&p5_day, my_day_pk, t0 as u32, &done5_inner).unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w5_done.spread_id(),
                wire: w5_done.wire_bytes().to_vec(),
            },
        )
        .await;

    let p6_day = Identity::generate().unwrap();
    let p6_contact = Identity::generate().unwrap();
    let p6_card = ContactCard::new(p6_contact.public_key(), Some("Six".into())).unwrap();
    deliver_channel_msg(&node, &p6_day, "PeerSix", "m6", t0);
    let n6 = make_num(6);
    let w6_ask =
        AskWire::seal_and_sign(&p6_day, my_day_pk, t0 as u32, &Inner::Ask { number: n6 }).unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w6_ask.spread_id(),
                wire: w6_ask.wire_bytes().to_vec(),
            },
        )
        .await;
    let id_agreed_saved = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == p6_day.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    req_ok(
        &node,
        Request::NearbyAskAnswer {
            id: id_agreed_saved.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;
    let done6_inner = build_card_inner(
        STEP_DONE,
        &p6_contact,
        p6_card,
        n6,
        &p6_day.public_key(),
        &my_day_pk,
    )
    .unwrap();
    let w6_done = AskWire::seal_and_sign(&p6_day, my_day_pk, t0 as u32, &done6_inner).unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w6_done.spread_id(),
                wire: w6_done.wire_bytes().to_vec(),
            },
        )
        .await;
    req_ok(
        &node,
        Request::NearbyAskSaved {
            id: id_agreed_saved.clone(),
        },
    )
    .await;

    // Crash without stop-save and restart!
    kill_without_saving(&mut node).await;
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;

    let asks = nearby_asks(&node).await;
    let find = |id: &str| {
        asks["asks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("row {id} missing after crash"))
            .clone()
    };
    assert_eq!(find(&id_asked)["state"], "asked");
    assert_eq!(find(&id_waiting)["state"], "waiting");
    assert_eq!(find(&id_yes)["state"], "yes_sent");
    assert_eq!(find(&id_not_now)["state"], "not_now");
    assert_eq!(find(&id_agreed_unsaved)["state"], "agreed");
    assert_eq!(find(&id_agreed_unsaved)["contact_saved"], false);
    assert_eq!(find(&id_agreed_saved)["state"], "agreed");
    assert_eq!(find(&id_agreed_saved)["contact_saved"], true);
    // Unsaved agreed contact is pinned live on restart!
    assert_eq!(
        node.node().contact_key(p5_contact.id()),
        Some(p5_contact.public_key())
    );

    // Step-1 and step-2 own wires were re-seeded into class-2 spreading after restart.
    {
        let rt2 = node.node().state.nearby_arc().unwrap();
        let inner = rt2.inner.lock().unwrap();
        let w1 = inner
            .ask
            .state
            .stored_step_wire(&my_day_pk, &p1.public_key())
            .unwrap();
        let w1_id = pathweft_core::nearby_ask::ask_id_from_wire(w1).unwrap();
        assert!(inner.ask.spreader.has_held(&w1_id));
        let w3_yes = inner
            .ask
            .state
            .stored_step_wire(&my_day_pk, &p3.public_key())
            .unwrap();
        let w3_id = pathweft_core::nearby_ask::ask_id_from_wire(w3_yes).unwrap();
        assert!(inner.ask.spreader.has_held(&w3_id));
    }

    // Advance +6h + 10s so `asked` -> `no_answer` and `waiting`/`yes_sent` -> `expired`,
    // save, crash-restart, and verify ended states survive restart too!
    clock.store((t0 + REQUEST_LIFETIME_SECS + 10) * 1000, Ordering::Relaxed);
    node.node().state.nearby_tick().await;
    node.stop().await; // normal stop saves ended states
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;

    let asks2 = nearby_asks(&node).await;
    let find2 = |id: &str| {
        asks2["asks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(find2(&id_asked)["state"], "no_answer");
    assert_eq!(find2(&id_waiting)["state"], "expired");
    assert_eq!(find2(&id_yes)["state"], "expired");
    assert_eq!(find2(&id_agreed_unsaved)["state"], "agreed");
    assert_eq!(find2(&id_agreed_unsaved)["contact_saved"], false);

    node.stop().await;
}

/// Block removes incoming rows and drops further asks, unblock does NOT bring them back,
/// a block lasts until unblocked (also across the day change and when the blocked author
/// writes again), the two block lists stay one list, and a full list (1024) makes room
/// only from blocks whose author has not been heard from for more than 30 hours.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_block_persists_until_unblocked_single_list_and_full_eviction_quiet_rule() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("BLK_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;

    let t0 = DAY_0800_SECS;
    let rt = node.node().state.nearby_arc().unwrap();
    let my_day_pk = {
        let inner = rt.inner.lock().unwrap();
        inner.days.current_public_key(t0).unwrap()
    };
    let peer = Identity::generate().unwrap();
    let peer_hex = peer.public_key().to_string();
    deliver_channel_msg(&node, &peer, "Moss", "hello before block", t0);

    let w1 = AskWire::seal_and_sign(
        &peer,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(1),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w1.spread_id(),
                wire: w1.wire_bytes().to_vec(),
            },
        )
        .await;
    assert_eq!(nearby_status(&node).await["asks_waiting"], 1);

    // Block peer -> waiting row removed immediately, asks from peer refused, asking peer refused.
    req_ok(
        &node,
        Request::NearbyBlock {
            author: peer_hex.clone(),
        },
    )
    .await;
    assert_eq!(nearby_status(&node).await["asks_waiting"], 0);
    assert!(
        nearby_asks(&node).await["asks"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        req_err(
            &node,
            Request::NearbyAsk {
                author: peer_hex.clone()
            }
        )
        .await,
        "nearby_ask_blocked"
    );
    assert!(
        read_messages(&node)
            .await
            .iter()
            .all(|m| m["text"] != "hello before block")
    );

    // Further request from blocked peer is dropped unseen with 0 writes.
    let writes_before = nearby_writes(&node);
    let w2 = AskWire::seal_and_sign(
        &peer,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(2),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w2.spread_id(),
                wire: w2.wire_bytes().to_vec(),
            },
        )
        .await;
    assert_eq!(nearby_writes(&node), writes_before);
    assert_eq!(nearby_status(&node).await["asks_waiting"], 0);

    // Both block lists are one list right after every change.
    {
        let inner = rt.inner.lock().unwrap();
        let node_blocked: Vec<String> = inner.blocked.keys().cloned().collect();
        let mut ask_blocked: Vec<String> = inner
            .ask
            .state
            .blocked_days()
            .iter()
            .map(ToString::to_string)
            .collect();
        ask_blocked.sort();
        assert_eq!(node_blocked, vec![peer_hex.clone()]);
        assert_eq!(ask_blocked, node_blocked);
    }

    // Unblock does NOT bring the removed waiting row back.
    req_ok(
        &node,
        Request::NearbyUnblock {
            author: peer_hex.clone(),
        },
    )
    .await;
    assert_eq!(nearby_status(&node).await["asks_waiting"], 0);
    assert!(
        nearby_asks(&node).await["asks"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    {
        let inner = rt.inner.lock().unwrap();
        assert!(inner.blocked.is_empty());
        assert!(inner.ask.state.blocked_days().is_empty());
    }

    // A block lasts until the person unblocks, also across the day change and when
    // the blocked author writes again (a note or a dropped Ask step resets quiet time
    // but never ends the block).
    req_ok(
        &node,
        Request::NearbyBlock {
            author: peer_hex.clone(),
        },
    )
    .await;
    let t_day = t0 + 20 * 3600 + 10;
    clock.store(t_day * 1000, Ordering::Relaxed);
    node.node().state.nearby_tick().await;
    assert_eq!(
        req_ok(&node, Request::NearbyBlocked).await["authors"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "a block must last until unblocked, past the day change"
    );
    let again =
        NearbyMessage::sign(&peer, (t_day + 1) as u32, "Moss", "blocked writes again").unwrap();
    rt.inner
        .lock()
        .unwrap()
        .note_heard(pathweft_core::spread::CLASS_CHANNEL, again.wire_bytes());
    let again_ask = AskWire::seal_and_sign(
        &peer,
        my_day_pk,
        (t_day + 2) as u32,
        &Inner::Ask {
            number: make_num(3),
        },
    )
    .unwrap();
    rt.inner
        .lock()
        .unwrap()
        .note_heard(CLASS_ASK, again_ask.wire_bytes());
    node.node().state.nearby_tick().await;
    assert!(
        req_ok(&node, Request::NearbyBlocked).await["authors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["author"] == peer_hex)
    );
    assert_eq!(nearby_status(&node).await["asks_waiting"], 0);
    assert_eq!(rt.inner.lock().unwrap().blocked[&peer_hex].quiet_secs, 0);

    // Full block list (1024): the 1025th block is refused with
    // "Block list is full on this phone." and must NOT be shown as blocked.
    {
        let mut inner = rt.inner.lock().unwrap();
        let now = clock.load(Ordering::Relaxed) / 1000;
        while inner.blocked.len() < MAX_BLOCKED {
            let i = inner.blocked.len() as u32;
            let mut seed = [0_u8; 32];
            seed[0..4].copy_from_slice(&(i + 1).to_be_bytes());
            let pk = Identity::from_seed(seed).unwrap().public_key();
            inner.ask.state.block(pk, now).unwrap();
            let order = inner.blocked.len() as u64 + 1;
            inner.blocked.insert(
                pk.to_string(),
                crate::node::nearby::BlockedAuthor {
                    author: pk.to_string(),
                    name: None,
                    signs: None,
                    order,
                    quiet_secs: 0,
                },
            );
        }
        inner.sync_ask_blocks(now);
        assert_eq!(inner.blocked.len(), MAX_BLOCKED);
        assert_eq!(inner.ask.state.blocked_days().len(), MAX_BLOCKED);
    }
    let extra = Identity::generate().unwrap().public_key().to_string();
    let full_err = req_err(
        &node,
        Request::NearbyBlock {
            author: extra.clone(),
        },
    )
    .await;
    assert_eq!(full_err, "Block list is full on this phone.");
    assert!(
        req_ok(&node, Request::NearbyBlocked).await["authors"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["author"] != extra),
        "refused 1025th block must not appear in nearby_blocked"
    );

    // Looking at the clock once cannot free anybody: at most one hour per look.
    let mut t = clock.load(Ordering::Relaxed) / 1000;
    t += 100_000;
    clock.store(t * 1000, Ordering::Relaxed);
    node.node().state.nearby_tick().await;
    let oldest = {
        let inner = rt.inner.lock().unwrap();
        inner
            .blocked
            .iter()
            .min_by_key(|(_, b)| b.order)
            .map(|(k, _)| k.clone())
            .unwrap()
    };
    assert!(
        rt.inner
            .lock()
            .unwrap()
            .blocked
            .values()
            .all(|b| b.quiet_secs <= 3600),
        "one look at the clock may add at most one hour"
    );
    assert_eq!(
        req_err(
            &node,
            Request::NearbyBlock {
                author: extra.clone(),
            }
        )
        .await,
        "Block list is full on this phone."
    );

    // Keep running for over 30 hours (a look each hour): hearing nothing, the oldest
    // block may now make room. Both lists lose the same author.
    {
        let mut inner = rt.inner.lock().unwrap();
        for _ in 0..31 {
            t += 3600;
            inner.age_blocks(t);
        }
        assert!(inner.blocked[&oldest].quiet_secs > 30 * 3600);
    }
    clock.store(t * 1000, Ordering::Relaxed);
    req_ok(
        &node,
        Request::NearbyBlock {
            author: extra.clone(),
        },
    )
    .await;
    let authors = req_ok(&node, Request::NearbyBlocked).await["authors"]
        .as_array()
        .unwrap()
        .clone();
    assert!(authors.iter().any(|b| b["author"] == extra));
    assert!(authors.iter().all(|b| b["author"] != oldest));
    {
        let inner = rt.inner.lock().unwrap();
        let mut node_blocked: Vec<String> = inner.blocked.keys().cloned().collect();
        let mut ask_blocked: Vec<String> = inner
            .ask
            .state
            .blocked_days()
            .iter()
            .map(ToString::to_string)
            .collect();
        node_blocked.sort();
        ask_blocked.sort();
        assert_eq!(node_blocked, ask_blocked);
        assert_eq!(node_blocked.len(), MAX_BLOCKED);
    }

    node.stop().await;
}

/// Switch off (`asks_allowed: false`): own open asks -> `no_answer`, waiting incoming ->
/// `not_now` (declined), `yes_sent` stays and step 3 still completes it while off, new asks
/// dropped unseen, and turning back on shows fresh asks again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_switch_off_ends_open_and_waiting_but_keeps_yes_sent_completable() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("SW_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;

    let t0 = DAY_0800_SECS;
    let rt = node.node().state.nearby_arc().unwrap();
    let my_day_pk = rt
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();

    // 1. Own open ask
    let p_out = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p_out, "OutPeer", "m1", t0);
    let out_id = req_ok(
        &node,
        Request::NearbyAsk {
            author: p_out.public_key().to_string(),
        },
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Waiting incoming ask
    let p_wait = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p_wait, "WaitPeer", "m2", t0);
    let w_wait = AskWire::seal_and_sign(
        &p_wait,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(11),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w_wait.spread_id(),
                wire: w_wait.wire_bytes().to_vec(),
            },
        )
        .await;
    let wait_id = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == p_wait.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 3. `yes_sent` incoming ask (D)
    let d_day = Identity::generate().unwrap();
    let d_contact = Identity::generate().unwrap();
    let d_card = ContactCard::new(d_contact.public_key(), Some("DCard".into())).unwrap();
    deliver_channel_msg(&node, &d_day, "DonePeer", "m3", t0);
    let d_num = make_num(12);
    let w_d = AskWire::seal_and_sign(&d_day, my_day_pk, t0 as u32, &Inner::Ask { number: d_num })
        .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w_d.spread_id(),
                wire: w_d.wire_bytes().to_vec(),
            },
        )
        .await;
    let yes_id = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == d_day.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    req_ok(
        &node,
        Request::NearbyAskAnswer {
            id: yes_id.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;

    // Turn switch OFF.
    let sw = req_ok(&node, Request::NearbySetAsksAllowed { on: false }).await;
    assert_eq!(sw["on"], false);
    assert_eq!(nearby_status(&node).await["asks_allowed"], false);
    assert_eq!(nearby_status(&node).await["asks_waiting"], 0);

    let asks = nearby_asks(&node).await;
    let state_of = |id: &str| {
        asks["asks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap()["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(state_of(&out_id), "no_answer");
    assert_eq!(state_of(&wait_id), "not_now");
    assert_eq!(state_of(&yes_id), "yes_sent");

    // New outgoing ask refused while off.
    let p_new = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p_new, "NewPeer", "m4", t0);
    assert_eq!(
        req_err(
            &node,
            Request::NearbyAsk {
                author: p_new.public_key().to_string()
            }
        )
        .await,
        "nearby_ask_off"
    );
    // Saying yes while off is refused too.
    assert_eq!(
        req_err(
            &node,
            Request::NearbyAskAnswer {
                id: wait_id.clone(),
                answer: NearbyAskAnswerKind::Yes,
            }
        )
        .await,
        "nearby_ask_off"
    );

    // New incoming ask dropped unseen while off.
    let w_new = AskWire::seal_and_sign(
        &p_new,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(13),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w_new.spread_id(),
                wire: w_new.wire_bytes().to_vec(),
            },
        )
        .await;
    assert_eq!(nearby_status(&node).await["asks_waiting"], 0);

    // Step 3 (`Done`) from D STILL completes the `yes_sent` row while switch is off!
    let done_inner = build_card_inner(
        STEP_DONE,
        &d_contact,
        d_card,
        d_num,
        &d_day.public_key(),
        &my_day_pk,
    )
    .unwrap();
    let w_done = AskWire::seal_and_sign(&d_day, my_day_pk, t0 as u32, &done_inner).unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w_done.spread_id(),
                wire: w_done.wire_bytes().to_vec(),
            },
        )
        .await;
    let agreed_row = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == yes_id)
        .unwrap()
        .clone();
    assert_eq!(agreed_row["state"], "agreed");
    assert_eq!(
        node.node().contact_key(d_contact.id()),
        Some(d_contact.public_key())
    );

    // Turn switch back ON: a fresh ask from WaitPeer shows again.
    req_ok(&node, Request::NearbySetAsksAllowed { on: true }).await;
    let w_fresh = AskWire::seal_and_sign(
        &p_wait,
        my_day_pk,
        (t0 + 5) as u32,
        &Inner::Ask {
            number: make_num(14),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w_fresh.spread_id(),
                wire: w_fresh.wire_bytes().to_vec(),
            },
        )
        .await;
    assert_eq!(nearby_status(&node).await["asks_waiting"], 1);

    node.stop().await;
}

/// Limits (11 incoming, 6 asks/hour, 10 own open), every contract error text, and
/// `nearby_ask` (plus all other ask commands) refused through `AppOperation`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_limits_11_incoming_6_asks_hour_10_own_open_and_errors_and_app_request() {
    // 1. All 7 ask commands refused in AppOperation (`app_request`).
    for command in [
        "nearby_ask",
        "nearby_asks",
        "nearby_ask_answer",
        "nearby_ask_saved",
        "nearby_ask_dismiss",
        "nearby_ask_report_text",
        "nearby_set_asks_allowed",
    ] {
        let payload = format!(r#"{{"command":"{command}"}}"#);
        assert!(
            serde_json::from_str::<AppOperation>(&payload).is_err(),
            "{command} must not be an app operation"
        );
    }

    // 2. `nearby_off` when nearby is false.
    let mut off = Peer::new("LIM_OFF");
    start_nearby(&mut off, &[], false).await;
    assert_eq!(req_err(&off, Request::NearbyAsks).await, "nearby_off");
    assert_eq!(
        req_err(
            &off,
            Request::NearbyAsk {
                author: "00".repeat(64)
            }
        )
        .await,
        "nearby_off"
    );
    assert_eq!(
        req_err(&off, Request::NearbySetAsksAllowed { on: false }).await,
        "nearby_off"
    );
    off.stop().await;

    // 3. `nearby_clock` when clock is untrusted (`wall_override == 1`), `nearby_no_name`,
    // `nearby_ask_unknown`, `nearby_ask_own`, `nearby_ask_not_found`.
    let clock = Arc::new(AtomicU64::new(1)); // untrusted clock
    let mut a = Peer::new("LIM_A");
    start_nearby_clock(&mut a, &[], true, Some(clock.clone())).await;
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAsk {
                author: "00".repeat(64)
            }
        )
        .await,
        "nearby_clock"
    );
    assert_eq!(nearby_asks(&a).await["asks"], json!([]));

    let t0 = DAY_0800_SECS;
    clock.store(t0 * 1000, Ordering::Relaxed);
    req_ok(&a, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    let unknown_peer = Identity::generate().unwrap();
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAsk {
                author: unknown_peer.public_key().to_string()
            }
        )
        .await,
        "nearby_no_name"
    );
    req_ok(
        &a,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAsk {
                author: unknown_peer.public_key().to_string()
            }
        )
        .await,
        "nearby_ask_unknown"
    );
    let my_day_pk = a
        .node()
        .state
        .nearby_arc()
        .unwrap()
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAsk {
                author: my_day_pk.to_string()
            }
        )
        .await,
        "nearby_ask_own"
    );
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAskAnswer {
                id: "11".repeat(16),
                answer: NearbyAskAnswerKind::Yes,
            }
        )
        .await,
        "nearby_ask_not_found"
    );

    // 4. 6 asks an hour -> 5 succeed, repeat returns `nearby_ask_again`, 6th returns `nearby_ask_too_many`,
    // and after +61 min 5 more succeed (10 open), 11th returns `nearby_ask_full`.
    let mut peers = Vec::new();
    for i in 0..11_u8 {
        let p = Identity::generate().unwrap();
        deliver_channel_msg(&a, &p, &format!("Peer{i:02}"), "hi", t0);
        peers.push(p);
    }
    for peer in &peers[..5] {
        let res = req_ok(
            &a,
            Request::NearbyAsk {
                author: peer.public_key().to_string(),
            },
        )
        .await;
        assert_eq!(res["state"], "asked");
    }
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAsk {
                author: peers[0].public_key().to_string()
            }
        )
        .await,
        "nearby_ask_again"
    );
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAsk {
                author: peers[5].public_key().to_string()
            }
        )
        .await,
        "nearby_ask_too_many"
    );
    // Advance 61 minutes: 5 more asks open (total 10 open).
    let t1 = t0 + 3660;
    clock.store(t1 * 1000, Ordering::Relaxed);
    for peer in &peers[5..10] {
        let res = req_ok(
            &a,
            Request::NearbyAsk {
                author: peer.public_key().to_string(),
            },
        )
        .await;
        assert_eq!(res["state"], "asked");
    }
    // Advance another 61 minutes (rate window clear, still 10 open -> `nearby_ask_full`).
    let t2 = t1 + 3660;
    clock.store(t2 * 1000, Ordering::Relaxed);
    assert_eq!(
        req_err(
            &a,
            Request::NearbyAsk {
                author: peers[10].public_key().to_string()
            }
        )
        .await,
        "nearby_ask_full"
    );

    // 5. 11 incoming requests -> 10 wait, 11th dropped unseen, none of the first 10 pushed out!
    let mut c = Peer::new("LIM_C");
    let c_clock = Arc::new(AtomicU64::new(t0 * 1000));
    start_nearby_clock(&mut c, &[], true, Some(c_clock.clone())).await;
    req_ok(&c, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &c,
        Request::NearbySetName {
            name: "Juniper".into(),
        },
    )
    .await;
    let rt_c = c.node().state.nearby_arc().unwrap();
    let c_day_pk = rt_c
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();

    let mut senders = Vec::new();
    for i in 0..11_u8 {
        let s = Identity::generate().unwrap();
        deliver_channel_msg(&c, &s, &format!("In{i:02}"), "hi", t0);
        senders.push(s);
    }
    for (i, s) in senders.iter().enumerate() {
        // After 10 in one minute, advance 65s so the 11th specifically hits `WaitingFull`
        // (10 waiting cap), NOT the 10/min device budget.
        let now = if i == 10 { t0 + 65 } else { t0 };
        c_clock.store(now * 1000, Ordering::Relaxed);
        let w = AskWire::seal_and_sign(
            s,
            c_day_pk,
            now as u32,
            &Inner::Ask {
                number: make_num((i + 1) as u8),
            },
        )
        .unwrap();
        c.node()
            .state
            .nearby_ask_commit_item(
                &rt_c,
                crate::node::nearby_ask::AskCommitItem {
                    id: w.spread_id(),
                    wire: w.wire_bytes().to_vec(),
                },
            )
            .await;
    }
    let c_asks = nearby_asks(&c).await;
    assert_eq!(c_asks["waiting"], 10);
    assert_eq!(nearby_status(&c).await["asks_waiting"], 10);
    let waiting_authors: Vec<&str> = c_asks["asks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["author"].as_str().unwrap())
        .collect();
    for s in &senders[..10] {
        assert!(waiting_authors.contains(&s.public_key().to_string().as_str()));
    }
    assert!(
        !waiting_authors.contains(&senders[10].public_key().to_string().as_str()),
        "11th incoming request must be dropped unseen"
    );

    a.stop().await;
    c.stop().await;
}

/// Saving BEFORE an item counts as received (`nearby_ask_received` only after save),
/// plus retryable steps (`DeviceRateLimited` recovered after 61s).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_save_before_receive_and_retryable_steps() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut c = Peer::new("SBR_C");
    start_nearby_clock(&mut c, &[], true, Some(clock.clone())).await;
    req_ok(&c, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &c,
        Request::NearbySetName {
            name: "Juniper".into(),
        },
    )
    .await;

    let t0 = DAY_0800_SECS;
    let rt_c = c.node().state.nearby_arc().unwrap();
    let c_day_pk = rt_c
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();

    let s1 = Identity::generate().unwrap();
    deliver_channel_msg(&c, &s1, "Kite", "hello", t0);
    let w1 = AskWire::seal_and_sign(
        &s1,
        c_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(1),
        },
    )
    .unwrap();

    // Put the item into `spreader.held` (as if received over a link) and block writes.
    {
        let mut inner = rt_c.inner.lock().unwrap();
        let link = LinkId(1);
        let nb_key = NeighbourKey([1; 16]);
        let own_code = Code([2; 16]);
        let peer_code = Code([3; 16]);
        inner.ask.spreader.neighbour_up(
            rt_c.clock(),
            link,
            nb_key,
            LinkMedium::Wifi,
            own_code,
            peer_code,
        );
        let have = SpreadFrame::Have {
            sender: peer_code,
            class: CLASS_ASK,
            entries: vec![w1.have_entry(8, 0)],
        };
        let _ = inner
            .ask
            .spreader
            .handle_frame(rt_c.clock(), link, have, &|_| true);
        let item_frame = SpreadFrame::Item {
            sender: peer_code,
            class: CLASS_ASK,
            hops_left: 8,
            age_secs: 0,
            bytes: w1.wire_bytes().to_vec(),
        };
        let _ = inner
            .ask
            .spreader
            .handle_frame(rt_c.clock(), link, item_frame, &|_| true);
    }

    // Make the next save fail (a panic on the blocking worker is a failed save).
    *rt_c.before_write.lock().unwrap() = Some(Box::new(|| panic!("forced write failure")));
    c.node()
        .state
        .nearby_ask_commit_item(
            &rt_c,
            crate::node::nearby_ask::AskCommitItem {
                id: w1.spread_id(),
                wire: w1.wire_bytes().to_vec(),
            },
        )
        .await;

    // Because save failed, the item MUST NOT count as received!
    assert_eq!(nearby_status(&c).await["asks_waiting"], 0);
    assert!(nearby_asks(&c).await["asks"].as_array().unwrap().is_empty());
    assert!(
        events_named(&c, "nearby_ask_received").is_empty(),
        "nearby_ask_received must NEVER fire before the save succeeds"
    );

    // Verify Nearby inner lock is NOT held while writing, wake retries, and tick
    // -> now it saves and commits!
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel();
    *rt_c.before_write.lock().unwrap() = Some(Box::new(move || {
        let _ = entered_tx.send(());
        let _ = go_rx.recv_timeout(Duration::from_secs(5));
    }));
    rt_c.inner.lock().unwrap().ask.spreader.wake_retries();
    c.node().state.nearby_tick().await;
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the retried save must start");
    assert!(
        rt_c.inner.try_lock().is_ok(),
        "Nearby inner lock must NOT be held while writing ask state to disk"
    );
    let _ = go_tx.send(());
    wait_ask_row(
        &c,
        |r| r["state"] == "waiting",
        "retried after write restored",
    )
    .await;
    assert_eq!(events_named(&c, "nearby_ask_received").len(), 1);

    // Now test `DeviceRateLimited` retryability: accept 9 more steps (total 10 in 1 min),
    // decline one so `waiting < 10`, send an 11th step in the same minute -> retryable!
    let mut extra_senders = Vec::new();
    for i in 2..=11_u8 {
        let s = Identity::generate().unwrap();
        deliver_channel_msg(&c, &s, &format!("S{i:02}"), "hi", t0);
        extra_senders.push(s);
    }
    for (idx, s) in extra_senders[..9].iter().enumerate() {
        let w = AskWire::seal_and_sign(
            s,
            c_day_pk,
            t0 as u32,
            &Inner::Ask {
                number: make_num((idx + 2) as u8),
            },
        )
        .unwrap();
        c.node()
            .state
            .nearby_ask_commit_item(
                &rt_c,
                crate::node::nearby_ask::AskCommitItem {
                    id: w.spread_id(),
                    wire: w.wire_bytes().to_vec(),
                },
            )
            .await;
    }
    // Decline one waiting row so waiting == 9 (< 10), leaving device_count == 10 (at budget!).
    let first_id = nearby_asks(&c).await["asks"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    req_ok(
        &c,
        Request::NearbyAskAnswer {
            id: first_id,
            answer: NearbyAskAnswerKind::NotNow,
        },
    )
    .await;
    assert_eq!(nearby_status(&c).await["asks_waiting"], 9);

    // 11th step in the same minute -> hits `DeviceRateLimited` (retryable!) -> stays held & not waiting yet.
    let s11 = &extra_senders[9];
    let w11 = AskWire::seal_and_sign(
        s11,
        c_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(99),
        },
    )
    .unwrap();
    // Insert into spreader as received via link (different neighbour key so carrier limiter allows).
    {
        let mut inner = rt_c.inner.lock().unwrap();
        let link2 = LinkId(2);
        let nb2 = NeighbourKey([9; 16]);
        let own2 = Code([10; 16]);
        let peer2 = Code([11; 16]);
        let mut clk = rt_c.clock();
        clk.wall_secs = Some(t0 + 61); // carrier limiter passes
        inner
            .ask
            .spreader
            .neighbour_up(clk, link2, nb2, LinkMedium::Wifi, own2, peer2);
        let _ = inner.ask.spreader.handle_frame(
            clk,
            link2,
            SpreadFrame::Have {
                sender: peer2,
                class: CLASS_ASK,
                entries: vec![w11.have_entry(8, 0)],
            },
            &|_| true,
        );
        let _ = inner.ask.spreader.handle_frame(
            clk,
            link2,
            SpreadFrame::Item {
                sender: peer2,
                class: CLASS_ASK,
                hops_left: 8,
                age_secs: 0,
                bytes: w11.wire_bytes().to_vec(),
            },
            &|_| true,
        );
    }
    c.node()
        .state
        .nearby_ask_commit_item(
            &rt_c,
            crate::node::nearby_ask::AskCommitItem {
                id: w11.spread_id(),
                wire: w11.wire_bytes().to_vec(),
            },
        )
        .await;
    assert_eq!(nearby_status(&c).await["asks_waiting"], 9);

    // Advance clock +65s (both wall and monotonic, so device 1-min window and write window clear),
    // wake retries, tick -> 11th commits!
    clock.store((t0 + 65) * 1000, Ordering::Relaxed);
    advance_mono(&c, 65_000);
    rt_c.inner.lock().unwrap().ask.spreader.wake_retries();
    c.node().state.nearby_tick().await;
    wait_ask_row(
        &c,
        |r| r["author"] == s11.public_key().to_string() && r["state"] == "waiting",
        "retryable 11th step commits after 65s",
    )
    .await;

    c.stop().await;
}

/// Hostile stranger: floods of steps, replays, wrong signatures, forged contact cards,
/// steps out of order — strict bounds on memory and disk writes (zero writes for attacks).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_hostile_stranger_bounds_memory_and_writes() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut victim = Peer::new("HOST_V");
    start_nearby_clock(&mut victim, &[], true, Some(clock.clone())).await;
    req_ok(&victim, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &victim,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;

    let t0 = DAY_0800_SECS;
    let rt = victim.node().state.nearby_arc().unwrap();
    let victim_day = rt
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();

    // Create one legitimate open outgoing ask so we can also test forged step-2 cards against it!
    let target_day = Identity::generate().unwrap();
    deliver_channel_msg(&victim, &target_day, "Target", "hi", t0);
    req_ok(
        &victim,
        Request::NearbyAsk {
            author: target_day.public_key().to_string(),
        },
    )
    .await;

    let writes_baseline = nearby_writes(&victim);

    // 1. Wrong outer signatures over a link -> neighbour muted after 10 bad items, 0 writes.
    let link_bad = LinkId(50);
    let nb_bad = NeighbourKey([0xba; 16]);
    let own_bad = Code([0x01; 16]);
    let peer_bad = Code([0x02; 16]);
    {
        let mut inner = rt.inner.lock().unwrap();
        let clk = rt.clock();
        inner
            .ask
            .spreader
            .neighbour_up(clk, link_bad, nb_bad, LinkMedium::Wifi, own_bad, peer_bad);

        // Unsolicited items (never offered/wanted): dropped before signature check, no crash.
        for i in 0..30_u8 {
            let s = Identity::generate().unwrap();
            let w = AskWire::seal_and_sign(
                &s,
                victim_day,
                t0 as u32,
                &Inner::Ask {
                    number: make_num(i + 1),
                },
            )
            .unwrap();
            let res = inner.ask.spreader.handle_frame(
                clk,
                link_bad,
                SpreadFrame::Item {
                    sender: peer_bad,
                    class: CLASS_ASK,
                    hops_left: 8,
                    age_secs: 0,
                    bytes: w.wire_bytes().to_vec(),
                },
                &|_| false,
            );
            assert!(res.to_commit.is_empty());
        }

        // 12 wanted items with corrupted signatures -> triggers mute after 10!
        for i in 0..12_u8 {
            let s = Identity::generate().unwrap();
            let w = AskWire::seal_and_sign(
                &s,
                victim_day,
                t0 as u32,
                &Inner::Ask {
                    number: make_num(i + 1),
                },
            )
            .unwrap();
            let mut bad_bytes = w.wire_bytes().to_vec();
            let last = bad_bytes.len() - 1;
            bad_bytes[last] ^= 0xff; // corrupt outer signature (id stays the same!)
            let _ = inner.ask.spreader.handle_frame(
                clk,
                link_bad,
                SpreadFrame::Have {
                    sender: peer_bad,
                    class: CLASS_ASK,
                    entries: vec![w.have_entry(8, 0)],
                },
                &|_| true,
            );
            let res = inner.ask.spreader.handle_frame(
                clk,
                link_bad,
                SpreadFrame::Item {
                    sender: peer_bad,
                    class: CLASS_ASK,
                    hops_left: 8,
                    age_secs: 0,
                    bytes: bad_bytes,
                },
                &|_| true,
            );
            assert!(res.to_commit.is_empty());
        }
        assert!(
            inner.ask.spreader.peer_muted(&nb_bad, clk.mono_ms),
            "hostile neighbour sending bad signatures must be muted"
        );
    }

    // 2. Forged contact card / bad binding signature & out-of-order steps (Yes/Done with no record)
    // & unseen-today stranger asks -> ALL dropped with ZERO disk writes!
    let attacker_contact = Identity::generate().unwrap();
    let victim_other_contact = Identity::generate().unwrap();
    let forged_card =
        ContactCard::new(victim_other_contact.public_key(), Some("Forged".into())).unwrap();

    // 2a. Out-of-order Yes and Done with forged binding for target_day.
    let bad_binding = [0xaa_u8; 64];
    for step in [STEP_YES, STEP_DONE] {
        let inner_card = Inner::Card {
            step,
            number: make_num(77),
            card: forged_card.clone(),
            binding: bad_binding,
        };
        let wire = AskWire::seal_and_sign(&target_day, victim_day, t0 as u32, &inner_card).unwrap();
        victim
            .node()
            .state
            .nearby_ask_commit_item(
                &rt,
                crate::node::nearby_ask::AskCommitItem {
                    id: wire.spread_id(),
                    wire: wire.wire_bytes().to_vec(),
                },
            )
            .await;
    }

    // 2b. Validly signed Done from a stranger who never had an exchange (out of order).
    let stranger_day = Identity::generate().unwrap();
    let stranger_card =
        ContactCard::new(attacker_contact.public_key(), Some("Str".into())).unwrap();
    let ooo_done = build_card_inner(
        STEP_DONE,
        &attacker_contact,
        stranger_card,
        make_num(88),
        &stranger_day.public_key(),
        &victim_day,
    )
    .unwrap();
    let ooo_wire = AskWire::seal_and_sign(&stranger_day, victim_day, t0 as u32, &ooo_done).unwrap();
    victim
        .node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: ooo_wire.spread_id(),
                wire: ooo_wire.wire_bytes().to_vec(),
            },
        )
        .await;

    // 2c. 50 unseen-today asks + 50 garbage/replayed wires -> ZERO disk writes!
    for i in 0..50_u8 {
        let s = Identity::generate().unwrap();
        let w = AskWire::seal_and_sign(
            &s,
            victim_day,
            t0 as u32,
            &Inner::Ask {
                number: make_num(i + 1),
            },
        )
        .unwrap();
        victim
            .node()
            .state
            .nearby_ask_commit_item(
                &rt,
                crate::node::nearby_ask::AskCommitItem {
                    id: w.spread_id(),
                    wire: w.wire_bytes().to_vec(),
                },
            )
            .await;
    }
    assert_eq!(
        nearby_writes(&victim),
        writes_baseline,
        "forged cards, out-of-order steps, bad signatures and unseen asks must cause 0 disk writes"
    );

    // 3. Flood of 300 distinct authors through carrier spreader -> memory strictly bounded!
    let link_flood = LinkId(51);
    let nb_flood = NeighbourKey([0xf1; 16]);
    let own_f = Code([0x11; 16]);
    let peer_f = Code([0x12; 16]);
    {
        let mut inner = rt.inner.lock().unwrap();
        let mut clk = rt.clock();
        inner
            .ask
            .spreader
            .neighbour_up(clk, link_flood, nb_flood, LinkMedium::Wifi, own_f, peer_f);
        let dummy_rx = Identity::generate().unwrap().public_key();
        for i in 0..300_u32 {
            // Advance clock gradually so carrier limiter processes all 300 authors and exercises cap.
            clk.mono_ms += 10_000;
            clk.wall_secs = Some(t0 + u64::from(i) * 10);
            let s = Identity::generate().unwrap();
            let w = AskWire::seal_and_sign(
                &s,
                dummy_rx,
                (t0 + u64::from(i) * 10) as u32,
                &Inner::Ask {
                    number: make_num(((i % 250) + 1) as u8),
                },
            )
            .unwrap();
            let _ = inner.ask.spreader.handle_frame(
                clk,
                link_flood,
                SpreadFrame::Have {
                    sender: peer_f,
                    class: CLASS_ASK,
                    entries: vec![HaveEntry {
                        id: w.spread_id(),
                        author_tag: w.author_tag(),
                        hops_left: 8,
                        age_secs: 0,
                    }],
                },
                &|_| true,
            );
            let _ = inner.ask.spreader.handle_frame(
                clk,
                link_flood,
                SpreadFrame::Item {
                    sender: peer_f,
                    class: CLASS_ASK,
                    hops_left: 8,
                    age_secs: 0,
                    bytes: w.wire_bytes().to_vec(),
                },
                &|_| true,
            );
        }
        assert!(
            inner.ask.spreader.held_len() <= crate::node::nearby_ask::MAX_HELD_ASK_ITEMS,
            "held ask items exceeded cap: {}",
            inner.ask.spreader.held_len()
        );
        assert!(inner.ask.spreader.seen_len() <= 2_048);
        assert!(
            inner.ask.spreader.tracked_carrier_authors()
                <= pathweft_core::nearby_ask::CARRIER_MAX_AUTHORS,
            "carrier author table exceeded cap: {}",
            inner.ask.spreader.tracked_carrier_authors()
        );
    }

    // 4. Even a flood of 15 valid seen-today asks in 1 minute causes at most 10 writes!
    let mut seen_flood = Vec::new();
    for i in 0..15_u8 {
        let s = Identity::generate().unwrap();
        deliver_channel_msg(&victim, &s, &format!("Fl{i:02}"), "hi", t0);
        seen_flood.push(s);
    }
    let writes_before_valid = nearby_writes(&victim);
    for (i, s) in seen_flood.iter().enumerate() {
        let w = AskWire::seal_and_sign(
            s,
            victim_day,
            t0 as u32,
            &Inner::Ask {
                number: make_num((i + 100) as u8),
            },
        )
        .unwrap();
        victim
            .node()
            .state
            .nearby_ask_commit_item(
                &rt,
                crate::node::nearby_ask::AskCommitItem {
                    id: w.spread_id(),
                    wire: w.wire_bytes().to_vec(),
                },
            )
            .await;
    }
    let delta_writes = nearby_writes(&victim) - writes_before_valid;
    assert!(
        delta_writes <= 10,
        "strangers triggered {delta_writes} writes in one minute (limit 10)"
    );

    victim.stop().await;
}

/// Private messages stay fast while class-2 Ask frames travel in the low queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_frames_use_low_lane_and_do_not_delay_private_messages() {
    let (mut a, mut b) = (Peer::new("PRI_A"), Peer::new("PRI_B"));
    let (a_addr, b_addr) = (a.addr, b.addr);
    start_peer_config(&mut b, |config| {
        config.nearby = true;
        config.discovery = true;
        config.contacts = vec![a.key];
        config.routes = vec![Route {
            destination: a.id,
            via: a_addr,
            expected_peer: None,
        }];
        config.links = vec![DiscoveryLink {
            address: a_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
    })
    .await;
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.discovery = true;
        config.contacts = vec![b.key];
        config.routes = vec![Route {
            destination: b.id,
            via: b_addr,
            expected_peer: None,
        }];
        config.links = vec![DiscoveryLink {
            address: b_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
    })
    .await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;

    let _a_day = set_name_and_send(&a, "Kite", "pri A").await;
    let b_day = set_name_and_send(&b, "Juniper", "pri B").await;
    wait_text(&a, "pri B").await;
    wait_text(&b, "pri A").await;

    // Trigger an ask exchange while sending a private message concurrently.
    let _ = req_ok(&a, Request::NearbyAsk { author: b_day }).await;
    let started = std::time::Instant::now();
    let reply = a.send(&b, "urgent private chat", 5000).await;
    let elapsed = started.elapsed();
    assert!(reply.ok, "private send failed: {:?}", reply.error);
    assert!(
        elapsed < Duration::from_secs(2),
        "private message delayed by ask exchange: {elapsed:?}"
    );

    a.stop().await;
    b.stop().await;
}

/// MUST 2: all five Ask commands and `nearby_block`/`nearby_unblock` use `save_own_now`
/// (no save-spacing pause), and the incoming-step worker never touches `last_save_ms`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_commands_and_block_answer_without_save_spacing_after_stranger_write() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("NOW_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;

    let t0 = DAY_0800_SECS;
    let rt = node.node().state.nearby_arc().unwrap();
    let my_day_pk = rt
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();

    let p1 = Identity::generate().unwrap();
    let p2 = Identity::generate().unwrap();
    let p3 = Identity::generate().unwrap();
    let p4 = Identity::generate().unwrap();
    let p3_contact = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p1, "PeerOne", "hi 1", t0);
    deliver_channel_msg(&node, &p2, "PeerTwo", "hi 2", t0);
    deliver_channel_msg(&node, &p3, "PeerThree", "hi 3", t0);
    deliver_channel_msg(&node, &p4, "PeerFour", "hi 4", t0);

    // Wait for `nearby_set_name`'s background save to settle, then make `own_spacing_ms` huge
    // (15 s) so any command accidentally calling `save_own` fails the 1.5 s deadline at once.
    sleep(Duration::from_millis(150)).await;
    let last_save_before_stranger = rt.inner.lock().unwrap().last_save_ms;
    rt.own_spacing_ms.store(15_000, Ordering::Relaxed);

    // Stranger step writes to disk: must NOT touch `last_save_ms`.
    let w1 = AskWire::seal_and_sign(
        &p1,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(11),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w1.spread_id(),
                wire: w1.wire_bytes().to_vec(),
            },
        )
        .await;
    assert_eq!(
        rt.inner.lock().unwrap().last_save_ms,
        last_save_before_stranger,
        "incoming-step worker must not touch last_save_ms"
    );
    let w3 = AskWire::seal_and_sign(
        &p3,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(13),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w3.spread_id(),
                wire: w3.wire_bytes().to_vec(),
            },
        )
        .await;

    let rows = nearby_asks(&node).await["asks"].as_array().unwrap().clone();
    let row_p1 = rows
        .iter()
        .find(|r| r["author"] == p1.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let row_p3 = rows
        .iter()
        .find(|r| r["author"] == p3.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 1. nearby_ask answers without save-spacing pause.
    let started = std::time::Instant::now();
    tokio::time::timeout(
        Duration::from_millis(1500),
        req_ok(
            &node,
            Request::NearbyAsk {
                author: p2.public_key().to_string(),
            },
        ),
    )
    .await
    .expect("nearby_ask paused for save spacing");
    assert!(started.elapsed() < Duration::from_millis(1500));

    // 2. nearby_ask_answer (NotNow and Yes) answer without save-spacing pause.
    tokio::time::timeout(
        Duration::from_millis(1500),
        req_ok(
            &node,
            Request::NearbyAskAnswer {
                id: row_p1,
                answer: NearbyAskAnswerKind::NotNow,
            },
        ),
    )
    .await
    .expect("nearby_ask_answer(NotNow) paused for save spacing");
    tokio::time::timeout(
        Duration::from_millis(1500),
        req_ok(
            &node,
            Request::NearbyAskAnswer {
                id: row_p3.clone(),
                answer: NearbyAskAnswerKind::Yes,
            },
        ),
    )
    .await
    .expect("nearby_ask_answer(Yes) paused for save spacing");

    // Complete p3's ask with step 3 (Done) from p3 so we can test `nearby_ask_saved` & `dismiss`.
    let card_p3 = ContactCard::new(p3_contact.public_key(), Some("P3Card".into())).unwrap();
    let done_inner = build_card_inner(
        STEP_DONE,
        &p3_contact,
        card_p3,
        make_num(13),
        &p3.public_key(),
        &my_day_pk,
    )
    .unwrap();
    let done_wire = AskWire::seal_and_sign(&p3, my_day_pk, t0 as u32, &done_inner).unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: done_wire.spread_id(),
                wire: done_wire.wire_bytes().to_vec(),
            },
        )
        .await;

    // 3. nearby_ask_saved answers without save-spacing pause.
    tokio::time::timeout(
        Duration::from_millis(1500),
        req_ok(&node, Request::NearbyAskSaved { id: row_p3.clone() }),
    )
    .await
    .expect("nearby_ask_saved paused for save spacing");

    // 4. nearby_ask_dismiss answers without save-spacing pause.
    tokio::time::timeout(
        Duration::from_millis(1500),
        req_ok(&node, Request::NearbyAskDismiss { id: row_p3 }),
    )
    .await
    .expect("nearby_ask_dismiss paused for save spacing");

    // 5. nearby_set_asks_allowed answers without save-spacing pause.
    tokio::time::timeout(
        Duration::from_millis(1500),
        req_ok(&node, Request::NearbySetAsksAllowed { on: false }),
    )
    .await
    .expect("nearby_set_asks_allowed paused for save spacing");

    // 6. nearby_block and nearby_unblock answer without save-spacing pause.
    tokio::time::timeout(
        Duration::from_millis(1500),
        req_ok(
            &node,
            Request::NearbyBlock {
                author: p4.public_key().to_string(),
            },
        ),
    )
    .await
    .expect("nearby_block paused for save spacing");
    tokio::time::timeout(
        Duration::from_millis(1500),
        req_ok(
            &node,
            Request::NearbyUnblock {
                author: p4.public_key().to_string(),
            },
        ),
    )
    .await
    .expect("nearby_unblock paused for save spacing");

    node.stop().await;
}

fn current_day_identity(peer: &Peer, now: u64) -> Identity {
    let rt = peer.node().state.nearby_arc().unwrap();
    let inner = rt.inner.lock().unwrap();
    let pk = inner.days.current_public_key(now).unwrap();
    let (_, identity) = inner
        .days
        .retained_identities()
        .into_iter()
        .find(|(key, _)| *key == pk)
        .unwrap();
    Identity::from_seed(*identity.seed_bytes()).unwrap()
}

/// A failed save must not count as saved, must not send the step, and the step is
/// offered once a later save succeeds. A change made during a save is not counted
/// as saved by that save.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_failed_save_offers_step_again_and_change_during_save_not_counted() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("FAILSAVE_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;

    let t0 = DAY_0800_SECS;
    let rt = node.node().state.nearby_arc().unwrap();
    let my_day_pk = rt
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();
    // `nearby_set_name` saves in the background; let that write settle before a test
    // hook takes over `before_write`.
    wait_nearby_save_idle(&node).await;

    // 1. Outgoing ask: the save fails, so the command says not saved and the step is
    // not inserted into spreading; after the next successful save it is offered.
    let p1 = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p1, "PeerOne", "hi", t0);
    *rt.before_write.lock().unwrap() = Some(Box::new(|| panic!("forced ask save failure")));
    assert_eq!(
        req_err(
            &node,
            Request::NearbyAsk {
                author: p1.public_key().to_string()
            }
        )
        .await,
        "nearby_not_saved"
    );
    let step1_id = {
        let inner = rt.inner.lock().unwrap();
        let wire = inner
            .ask
            .state
            .stored_step_wire(&my_day_pk, &p1.public_key())
            .unwrap();
        let id = pathweft_core::nearby_ask::ask_id_from_wire(wire).unwrap();
        assert!(
            !inner.ask.spreader.has_held(&id),
            "a step whose save failed must not be sent or held yet"
        );
        id
    };
    assert_eq!(nearby_asks(&node).await["asks"][0]["state"], "asked");
    // The background save backs off after a failure; after it succeeds, the tick
    // offers the saved step again.
    advance_mono(&node, 11_000);
    node.node().state.nearby_tick().await;
    wait_nearby_save_idle(&node).await;
    node.node().state.nearby_tick().await;
    {
        let inner = rt.inner.lock().unwrap();
        assert!(
            inner.ask.spreader.has_held(&step1_id),
            "step must be offered after its save succeeds"
        );
    }

    // 2. Answer Yes: same rule for step 2.
    let p2 = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p2, "PeerTwo", "hi 2", t0);
    let w2 = AskWire::seal_and_sign(
        &p2,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(22),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w2.spread_id(),
                wire: w2.wire_bytes().to_vec(),
            },
        )
        .await;
    let row2 = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == p2.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    *rt.before_write.lock().unwrap() = Some(Box::new(|| panic!("forced yes save failure")));
    assert_eq!(
        req_err(
            &node,
            Request::NearbyAskAnswer {
                id: row2,
                answer: NearbyAskAnswerKind::Yes,
            }
        )
        .await,
        "nearby_not_saved"
    );
    let yes_id = {
        let inner = rt.inner.lock().unwrap();
        let wire = inner
            .ask
            .state
            .stored_step_wire(&my_day_pk, &p2.public_key())
            .unwrap();
        let id = pathweft_core::nearby_ask::ask_id_from_wire(wire).unwrap();
        assert!(!inner.ask.spreader.has_held(&id));
        id
    };
    advance_mono(&node, 11_000);
    node.node().state.nearby_tick().await;
    wait_nearby_save_idle(&node).await;
    node.node().state.nearby_tick().await;
    assert!(rt.inner.lock().unwrap().ask.spreader.has_held(&yes_id));

    // 3. A change made while a save is being written must not be counted as saved by
    // that save.
    let p3 = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p3, "PeerThree", "hi 3", t0);
    let w3 = AskWire::seal_and_sign(
        &p3,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(33),
        },
    )
    .unwrap();
    let rt_hook = rt.clone();
    *rt.before_write.lock().unwrap() = Some(Box::new(move || {
        let mut inner = rt_hook.inner.lock().unwrap();
        inner.mark_dirty();
    }));
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w3.spread_id(),
                wire: w3.wire_bytes().to_vec(),
            },
        )
        .await;
    {
        let inner = rt.inner.lock().unwrap();
        assert!(
            inner.dirty && inner.dirty_seq > inner.saved_seq,
            "a change during the write must stay unsaved: dirty={} dirty_seq={} saved_seq={}",
            inner.dirty,
            inner.dirty_seq,
            inner.saved_seq
        );
    }
    assert!(
        nearby_asks(&node).await["asks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["author"] == p3.public_key().to_string() && r["state"] == "waiting"),
        "the incoming request must still be visible"
    );

    node.stop().await;
}

/// Contacts full: both said yes but the contact is not pinned; the row shows `no_room`
/// without contact fields, save/ask/yes are refused; once there is room the contact is
/// pinned, `nearby_ask_agreed` is emitted, and saving works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_contacts_full_no_room_until_room_announces_and_saves() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("FULL_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    let t0 = DAY_0800_SECS;
    let rt = node.node().state.nearby_arc().unwrap();
    let my_day_pk = rt
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();

    // P1 says yes (yes_sent) before the contact list is full.
    let p1_day = Identity::generate().unwrap();
    let p1_contact = Identity::generate().unwrap();
    let p1_card = ContactCard::new(p1_contact.public_key(), Some("One".into())).unwrap();
    deliver_channel_msg(&node, &p1_day, "PeerOne", "hi 1", t0);
    let n1 = make_num(51);
    let w1 =
        AskWire::seal_and_sign(&p1_day, my_day_pk, t0 as u32, &Inner::Ask { number: n1 }).unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w1.spread_id(),
                wire: w1.wire_bytes().to_vec(),
            },
        )
        .await;
    let p1_row = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == p1_day.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    req_ok(
        &node,
        Request::NearbyAskAnswer {
            id: p1_row.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;

    // P2 is waiting, so we can check that saying yes is refused while full.
    let p2_day = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p2_day, "PeerTwo", "hi 2", t0);
    let w2 = AskWire::seal_and_sign(
        &p2_day,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(52),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w2.spread_id(),
                wire: w2.wire_bytes().to_vec(),
            },
        )
        .await;
    let p2_row = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == p2_day.public_key().to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Make the contact list full.
    let mut dummy_ids = Vec::new();
    {
        let mut contacts = node.node().state.contacts.write().unwrap();
        let mut i = 0_u32;
        while contacts.len() < MAX_CONTACTS {
            let mut seed = [0_u8; 32];
            seed[0..4].copy_from_slice(&(i + 1).to_be_bytes());
            let key = Identity::from_seed(seed).unwrap().public_key();
            if key.node_id() != p1_contact.id() {
                contacts.insert(key.node_id(), key);
                dummy_ids.push(key.node_id());
            }
            i += 1;
        }
        assert_eq!(contacts.len(), MAX_CONTACTS);
    }

    // Asking and saying yes while full are refused.
    let p3_day = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p3_day, "PeerThree", "hi 3", t0);
    assert_eq!(
        req_err(
            &node,
            Request::NearbyAsk {
                author: p3_day.public_key().to_string()
            }
        )
        .await,
        "nearby_ask_contacts_full"
    );
    assert_eq!(
        req_err(
            &node,
            Request::NearbyAskAnswer {
                id: p2_row,
                answer: NearbyAskAnswerKind::Yes,
            }
        )
        .await,
        "nearby_ask_contacts_full"
    );

    // Step 3 arrives while full: agreed in memory, but no room -> no_room row.
    let done_inner = build_card_inner(
        STEP_DONE,
        &p1_contact,
        p1_card,
        n1,
        &p1_day.public_key(),
        &my_day_pk,
    )
    .unwrap();
    let w_done = AskWire::seal_and_sign(&p1_day, my_day_pk, t0 as u32, &done_inner).unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w_done.spread_id(),
                wire: w_done.wire_bytes().to_vec(),
            },
        )
        .await;
    let row = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == p1_row)
        .unwrap()
        .clone();
    assert_eq!(row["state"], "no_room");
    assert!(row.get("contact").is_none());
    assert!(row.get("public_key").is_none());
    assert!(row.get("contact_saved").is_none());
    assert!(events_named(&node, "nearby_ask_agreed").is_empty());
    assert_eq!(node.node().contact_key(p1_contact.id()), None);
    assert_eq!(
        req_err(&node, Request::NearbyAskSaved { id: p1_row.clone() }).await,
        "nearby_ask_contacts_full"
    );

    // Delete one contact: with room the row becomes agreed, is pinned and announced.
    node.node()
        .state
        .contacts
        .write()
        .unwrap()
        .remove(&dummy_ids[0]);
    node.node().state.nearby_tick().await;
    let row = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == p1_row)
        .unwrap()
        .clone();
    assert_eq!(row["state"], "agreed");
    assert_eq!(row["contact"], p1_contact.id().to_string());
    assert_eq!(row["public_key"], p1_contact.public_key().to_string());
    assert_eq!(row["contact_saved"], false);
    assert_eq!(
        node.node().contact_key(p1_contact.id()),
        Some(p1_contact.public_key())
    );
    let agreed_events = events_named(&node, "nearby_ask_agreed");
    assert_eq!(agreed_events.len(), 1);
    assert_eq!(agreed_events[0]["details"]["id"], p1_row.as_str());
    assert_eq!(
        agreed_events[0]["details"]["contact"],
        p1_contact.id().to_string()
    );

    req_ok(&node, Request::NearbyAskSaved { id: p1_row.clone() }).await;
    let row = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == p1_row)
        .unwrap()
        .clone();
    assert_eq!(row["contact_saved"], true);
    req_ok(&node, Request::NearbyAskDismiss { id: p1_row }).await;

    node.stop().await;
}

/// Turning Nearby off keeps only agreed Ask-to-chat rows whose card was not saved as
/// a contact yet; while off they are not pinned or listed, and with Nearby on again
/// they come back, pin and offer the card; saved rows, open rows and blocks are gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_nearby_off_keeps_only_unsaved_agreed_and_comes_back() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("OFF_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    let t0 = DAY_0800_SECS;
    let rt = node.node().state.nearby_arc().unwrap();
    let my_day_pk = rt
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();

    #[allow(clippy::too_many_arguments)]
    async fn incoming(
        node: &Peer,
        rt: &Arc<crate::node::nearby::NearbyRuntime>,
        day: &Identity,
        contact: &Identity,
        card_name: &str,
        number: u8,
        my_day_pk: &PublicKey,
        t0: u64,
        deliver_done: bool,
    ) -> (String, PublicKey) {
        deliver_channel_msg(node, day, &format!("Peer{number}"), "hi", t0);
        let ask = AskWire::seal_and_sign(
            day,
            *my_day_pk,
            t0 as u32,
            &Inner::Ask {
                number: make_num(number),
            },
        )
        .unwrap();
        node.node()
            .state
            .nearby_ask_commit_item(
                rt,
                crate::node::nearby_ask::AskCommitItem {
                    id: ask.spread_id(),
                    wire: ask.wire_bytes().to_vec(),
                },
            )
            .await;
        let row = nearby_asks(node).await["asks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["author"] == day.public_key().to_string())
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        req_ok(
            node,
            Request::NearbyAskAnswer {
                id: row.clone(),
                answer: NearbyAskAnswerKind::Yes,
            },
        )
        .await;
        if deliver_done {
            let card = ContactCard::new(contact.public_key(), Some(card_name.into())).unwrap();
            let done = build_card_inner(
                STEP_DONE,
                contact,
                card,
                make_num(number),
                &day.public_key(),
                my_day_pk,
            )
            .unwrap();
            let wire = AskWire::seal_and_sign(day, *my_day_pk, t0 as u32, &done).unwrap();
            node.node()
                .state
                .nearby_ask_commit_item(
                    rt,
                    crate::node::nearby_ask::AskCommitItem {
                        id: wire.spread_id(),
                        wire: wire.wire_bytes().to_vec(),
                    },
                )
                .await;
        }
        (row, contact.public_key())
    }

    // 1. Outgoing asked.
    let p1_day = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p1_day, "PeerOne", "hi 1", t0);
    let asked_id = req_ok(
        &node,
        Request::NearbyAsk {
            author: p1_day.public_key().to_string(),
        },
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Incoming waiting.
    let p2_day = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p2_day, "PeerTwo", "hi 2", t0);
    let w2 = AskWire::seal_and_sign(
        &p2_day,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(2),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: w2.spread_id(),
                wire: w2.wire_bytes().to_vec(),
            },
        )
        .await;

    // 3. Incoming yes_sent.
    let p3_day = Identity::generate().unwrap();
    let p3_contact = Identity::generate().unwrap();
    let (yes_id, _) = incoming(
        &node,
        &rt,
        &p3_day,
        &p3_contact,
        "Three",
        3,
        &my_day_pk,
        t0,
        false,
    )
    .await;

    // 4. Agreed and saved.
    let p4_day = Identity::generate().unwrap();
    let p4_contact = Identity::generate().unwrap();
    let (saved_id, _) = incoming(
        &node,
        &rt,
        &p4_day,
        &p4_contact,
        "Four",
        4,
        &my_day_pk,
        t0,
        true,
    )
    .await;
    req_ok(
        &node,
        Request::NearbyAskSaved {
            id: saved_id.clone(),
        },
    )
    .await;

    // 5. Agreed and not saved yet.
    let p5_day = Identity::generate().unwrap();
    let p5_contact = Identity::generate().unwrap();
    let (unsaved_id, _) = incoming(
        &node,
        &rt,
        &p5_day,
        &p5_contact,
        "Five",
        5,
        &my_day_pk,
        t0,
        true,
    )
    .await;

    // 6. A block, which turning Nearby off must delete too.
    let p6_day = Identity::generate().unwrap();
    deliver_channel_msg(&node, &p6_day, "PeerSix", "hi 6", t0);
    req_ok(
        &node,
        Request::NearbyBlock {
            author: p6_day.public_key().to_string(),
        },
    )
    .await;

    // Turn Nearby off (stop and start without Nearby).
    node.stop().await;
    start_nearby_clock(&mut node, &[], false, Some(clock.clone())).await;
    assert_eq!(req_err(&node, Request::NearbyAsks).await, "nearby_off");
    assert_eq!(node.node().contact_key(p5_contact.id()), None);
    let _ = (&asked_id, &yes_id);

    // Turn Nearby on again: only the unsaved agreed row is listed, pinned and offered.
    node.stop().await;
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    let asks = nearby_asks(&node).await;
    let rows = asks["asks"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        1,
        "only the unsaved agreed row comes back: {asks}"
    );
    let row = &rows[0];
    assert_eq!(row["id"], unsaved_id.as_str());
    assert_eq!(row["state"], "agreed");
    assert_eq!(row["contact_saved"], false);
    assert_eq!(
        node.node().contact_key(p5_contact.id()),
        Some(p5_contact.public_key())
    );
    assert_eq!(node.node().contact_key(p4_contact.id()), None);
    assert!(
        req_ok(&node, Request::NearbyBlocked).await["authors"]
            .as_array()
            .unwrap()
            .is_empty(),
        "blocks are deleted when Nearby is turned off"
    );
    assert!(
        events_named(&node, "nearby_ask_agreed")
            .iter()
            .any(|e| e["details"]["id"] == unsaved_id.as_str()),
        "the kept agreed row offers its card again"
    );
    req_ok(&node, Request::NearbyAskSaved { id: unsaved_id }).await;

    // Once saved, turning Nearby off deletes everything.
    node.stop().await;
    start_nearby_clock(&mut node, &[], false, Some(clock.clone())).await;
    node.stop().await;
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    assert_eq!(nearby_asks(&node).await["asks"], json!([]));

    node.stop().await;
}

/// Deleting a contact (`contact_forget`) before the app called `nearby_ask_saved`
/// counts as saved: it is not pinned again at the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_contact_forgotten_before_saved_counts_saved_and_not_pinned_again() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("FORGET_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    let t0 = DAY_0800_SECS;
    let rt = node.node().state.nearby_arc().unwrap();
    let my_day_pk = rt
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();

    let peer_day = Identity::generate().unwrap();
    let peer_contact = Identity::generate().unwrap();
    let card = ContactCard::new(peer_contact.public_key(), Some("Meet".into())).unwrap();
    deliver_channel_msg(&node, &peer_day, "PeerMeet", "hi", t0);
    let ask = AskWire::seal_and_sign(
        &peer_day,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(71),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: ask.spread_id(),
                wire: ask.wire_bytes().to_vec(),
            },
        )
        .await;
    let row_id = nearby_asks(&node).await["asks"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    req_ok(
        &node,
        Request::NearbyAskAnswer {
            id: row_id.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;
    let done = build_card_inner(
        STEP_DONE,
        &peer_contact,
        card,
        make_num(71),
        &peer_day.public_key(),
        &my_day_pk,
    )
    .unwrap();
    let wire = AskWire::seal_and_sign(&peer_day, my_day_pk, t0 as u32, &done).unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: wire.spread_id(),
                wire: wire.wire_bytes().to_vec(),
            },
        )
        .await;
    assert_eq!(
        node.node().contact_key(peer_contact.id()),
        Some(peer_contact.public_key())
    );
    assert_eq!(nearby_asks(&node).await["asks"][0]["contact_saved"], false);

    req_ok(
        &node,
        Request::ContactForget {
            contact: peer_contact.id(),
        },
    )
    .await;
    // The app then saves its settings without the contact and starts again.
    node.stop().await;
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    assert_eq!(node.node().contact_key(peer_contact.id()), None);
    let row = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == row_id)
        .cloned()
        .unwrap();
    assert_eq!(row["contact_saved"], true);
    assert_eq!(node.node().contact_key(peer_contact.id()), None);

    node.stop().await;
}

/// Restart (crash without stop-save) after each of the three steps: the row, its day
/// keys, its exact stored step bytes and spreading come back at every step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_restart_at_each_step_keeps_row_keys_and_exact_steps() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut a = Peer::new("RSTEP_A");
    let mut b = Peer::new("RSTEP_B");
    start_nearby_clock(&mut a, &[], true, Some(clock.clone())).await;
    start_nearby_clock(&mut b, &[], true, Some(clock.clone())).await;
    for p in [&a, &b] {
        req_ok(p, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    }
    req_ok(
        &a,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    req_ok(
        &b,
        Request::NearbySetName {
            name: "Juniper".into(),
        },
    )
    .await;
    let t0 = DAY_0800_SECS;
    let a_day = current_day_identity(&a, t0);
    let b_day = current_day_identity(&b, t0);
    let a_pk = a_day.public_key();
    let b_pk = b_day.public_key();
    deliver_channel_msg(&a, &b_day, "Juniper", "hello from B", t0);
    deliver_channel_msg(&b, &a_day, "Kite", "hello from A", t0);

    // Step 1: A asks B; crash and restart A mid-asked.
    let a_row_id = req_ok(
        &a,
        Request::NearbyAsk {
            author: b_pk.to_string(),
        },
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let w_ask = {
        let rt = a.node().state.nearby_arc().unwrap();
        let inner = rt.inner.lock().unwrap();
        inner
            .ask
            .state
            .stored_step_wire(&a_pk, &b_pk)
            .unwrap()
            .to_vec()
    };
    let ask_id = pathweft_core::nearby_ask::ask_id_from_wire(&w_ask).unwrap();
    kill_without_saving(&mut a).await;
    start_nearby_clock(&mut a, &[], true, Some(clock.clone())).await;
    req_ok(&a, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    let row = nearby_asks(&a).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == a_row_id)
        .cloned()
        .unwrap();
    assert_eq!(row["state"], "asked");
    {
        let rt = a.node().state.nearby_arc().unwrap();
        let inner = rt.inner.lock().unwrap();
        assert_eq!(
            inner.ask.state.stored_step_wire(&a_pk, &b_pk).unwrap(),
            w_ask.as_slice()
        );
        assert!(inner.ask.spreader.has_held(&ask_id));
    }

    // B gets step 1, answers yes; crash and restart B mid-yes_sent.
    let rt_b = b.node().state.nearby_arc().unwrap();
    b.node()
        .state
        .nearby_ask_commit_item(
            &rt_b,
            crate::node::nearby_ask::AskCommitItem {
                id: ask_id,
                wire: w_ask.clone(),
            },
        )
        .await;
    let b_row_id = nearby_asks(&b).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["author"] == a_pk.to_string())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Replaying the accepted step 1 changes nothing and writes nothing.
    let writes_before_replay = nearby_writes(&b);
    let received_before = events_named(&b, "nearby_ask_received").len();
    b.node()
        .state
        .nearby_ask_commit_item(
            &rt_b,
            crate::node::nearby_ask::AskCommitItem {
                id: ask_id,
                wire: w_ask.clone(),
            },
        )
        .await;
    assert_eq!(nearby_writes(&b), writes_before_replay);
    assert_eq!(
        events_named(&b, "nearby_ask_received").len(),
        received_before
    );
    assert_eq!(nearby_status(&b).await["asks_waiting"], 1);
    req_ok(
        &b,
        Request::NearbyAskAnswer {
            id: b_row_id.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;
    let w_yes = {
        let inner = rt_b.inner.lock().unwrap();
        inner
            .ask
            .state
            .stored_step_wire(&b_pk, &a_pk)
            .unwrap()
            .to_vec()
    };
    let yes_id = pathweft_core::nearby_ask::ask_id_from_wire(&w_yes).unwrap();
    kill_without_saving(&mut b).await;
    start_nearby_clock(&mut b, &[], true, Some(clock.clone())).await;
    req_ok(&b, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    let row = nearby_asks(&b).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == b_row_id)
        .cloned()
        .unwrap();
    assert_eq!(row["state"], "yes_sent");
    {
        let rt = b.node().state.nearby_arc().unwrap();
        let inner = rt.inner.lock().unwrap();
        assert_eq!(
            inner.ask.state.stored_step_wire(&b_pk, &a_pk).unwrap(),
            w_yes.as_slice()
        );
        assert!(inner.ask.spreader.has_held(&yes_id));
    }

    // A gets step 2, agrees and pins B; crash and restart A mid-agreed/unsaved.
    let rt_a = a.node().state.nearby_arc().unwrap();
    a.node()
        .state
        .nearby_ask_commit_item(
            &rt_a,
            crate::node::nearby_ask::AskCommitItem {
                id: yes_id,
                wire: w_yes.clone(),
            },
        )
        .await;
    let w_done = {
        let inner = rt_a.inner.lock().unwrap();
        inner
            .ask
            .state
            .stored_step_wire(&a_pk, &b_pk)
            .unwrap()
            .to_vec()
    };
    let done_id = pathweft_core::nearby_ask::ask_id_from_wire(&w_done).unwrap();
    assert_eq!(a.node().contact_key(b.id), Some(b.key));
    kill_without_saving(&mut a).await;
    start_nearby_clock(&mut a, &[], true, Some(clock.clone())).await;
    req_ok(&a, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    let row = nearby_asks(&a).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == a_row_id)
        .cloned()
        .unwrap();
    assert_eq!(row["state"], "agreed");
    assert_eq!(row["contact_saved"], false);
    assert_eq!(a.node().contact_key(b.id), Some(b.key));
    {
        let rt = a.node().state.nearby_arc().unwrap();
        let inner = rt.inner.lock().unwrap();
        assert_eq!(
            inner.ask.state.stored_step_wire(&a_pk, &b_pk).unwrap(),
            w_done.as_slice()
        );
        assert!(inner.ask.spreader.has_held(&done_id));
    }

    // B gets step 3, agrees; crash and restart B mid-agreed/unsaved.
    let rt_b = b.node().state.nearby_arc().unwrap();
    b.node()
        .state
        .nearby_ask_commit_item(
            &rt_b,
            crate::node::nearby_ask::AskCommitItem {
                id: done_id,
                wire: w_done,
            },
        )
        .await;
    let row = nearby_asks(&b).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == b_row_id)
        .cloned()
        .unwrap();
    assert_eq!(row["state"], "agreed");
    assert_eq!(row["contact_saved"], false);
    kill_without_saving(&mut b).await;
    start_nearby_clock(&mut b, &[], true, Some(clock.clone())).await;
    req_ok(&b, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    let row = nearby_asks(&b).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == b_row_id)
        .cloned()
        .unwrap();
    assert_eq!(row["state"], "agreed");
    assert_eq!(row["contact_saved"], false);
    assert_eq!(b.node().contact_key(a.id), Some(a.key));

    // Both save; crashing and restarting again keeps them saved.
    req_ok(
        &a,
        Request::NearbyAskSaved {
            id: a_row_id.clone(),
        },
    )
    .await;
    req_ok(
        &b,
        Request::NearbyAskSaved {
            id: b_row_id.clone(),
        },
    )
    .await;
    kill_without_saving(&mut a).await;
    kill_without_saving(&mut b).await;
    start_nearby_clock(&mut a, &[], true, Some(clock.clone())).await;
    start_nearby_clock(&mut b, &[], true, Some(clock.clone())).await;
    let row_a = nearby_asks(&a).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == a_row_id)
        .cloned()
        .unwrap();
    let row_b = nearby_asks(&b).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == b_row_id)
        .cloned()
        .unwrap();
    assert_eq!(row_a["contact_saved"], true);
    assert_eq!(row_b["contact_saved"], true);

    a.stop().await;
    b.stop().await;
}

/// 32 agreed rows whose card is not saved yet are kept; at the cap a new ask is
/// refused with `nearby_ask_full`; saving one frees a place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_cap_32_unsaved_agreements_refuses_and_saving_one_frees() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("CAP32_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    let t0 = DAY_0800_SECS;
    let rt = node.node().state.nearby_arc().unwrap();
    let my_day_pk = rt
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();

    let mut row_ids = Vec::new();
    for i in 0..32_u8 {
        let now = t0 + u64::from(i) * 65;
        clock.store(now * 1000, Ordering::Relaxed);
        advance_mono(&node, 65_000);
        let day = Identity::generate().unwrap();
        let contact = Identity::generate().unwrap();
        let card = ContactCard::new(contact.public_key(), Some(format!("C{i}"))).unwrap();
        deliver_channel_msg(&node, &day, &format!("P{i}"), "hi", now);
        let number = make_num(i + 1);
        let w_ask =
            AskWire::seal_and_sign(&day, my_day_pk, now as u32, &Inner::Ask { number }).unwrap();
        node.node()
            .state
            .nearby_ask_commit_item(
                &rt,
                crate::node::nearby_ask::AskCommitItem {
                    id: w_ask.spread_id(),
                    wire: w_ask.wire_bytes().to_vec(),
                },
            )
            .await;
        let row_id = nearby_asks(&node).await["asks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["author"] == day.public_key().to_string())
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        req_ok(
            &node,
            Request::NearbyAskAnswer {
                id: row_id.clone(),
                answer: NearbyAskAnswerKind::Yes,
            },
        )
        .await;
        let done = build_card_inner(
            STEP_DONE,
            &contact,
            card,
            number,
            &day.public_key(),
            &my_day_pk,
        )
        .unwrap();
        let w_done = AskWire::seal_and_sign(&day, my_day_pk, now as u32, &done).unwrap();
        node.node()
            .state
            .nearby_ask_commit_item(
                &rt,
                crate::node::nearby_ask::AskCommitItem {
                    id: w_done.spread_id(),
                    wire: w_done.wire_bytes().to_vec(),
                },
            )
            .await;
        let row = nearby_asks(&node).await["asks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == row_id)
            .cloned()
            .unwrap();
        assert_eq!(row["state"], "agreed");
        assert_eq!(row["contact_saved"], false);
        row_ids.push(row_id);
    }
    let now = t0 + 32 * 65;
    clock.store(now * 1000, Ordering::Relaxed);
    assert_eq!(
        nearby_asks(&node).await["asks"].as_array().unwrap().len(),
        20,
        "nearby_asks lists at most 20 live rows"
    );
    assert_eq!(
        rt.inner.lock().unwrap().ask.state.rows(now, &[]).len(),
        32,
        "all 32 unsaved agreed rows are kept"
    );

    let extra_day = Identity::generate().unwrap();
    deliver_channel_msg(&node, &extra_day, "Extra", "hi", now);
    assert_eq!(
        req_err(
            &node,
            Request::NearbyAsk {
                author: extra_day.public_key().to_string()
            }
        )
        .await,
        "nearby_ask_full"
    );

    req_ok(
        &node,
        Request::NearbyAskSaved {
            id: row_ids.remove(0),
        },
    )
    .await;
    let res = req_ok(
        &node,
        Request::NearbyAsk {
            author: extra_day.public_key().to_string(),
        },
    )
    .await;
    assert_eq!(res["state"], "asked");

    node.stop().await;
}

/// Deleting a contact before the app called `nearby_ask_saved` fails when the state
/// cannot be written, so a failed delete cannot let the contact return at the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_contact_forget_fails_when_unsaved_state_cannot_be_written() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("FORGETFAIL_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    let t0 = DAY_0800_SECS;
    let rt = node.node().state.nearby_arc().unwrap();
    let my_day_pk = rt
        .inner
        .lock()
        .unwrap()
        .days
        .current_public_key(t0)
        .unwrap();
    let peer_day = Identity::generate().unwrap();
    let peer_contact = Identity::generate().unwrap();
    let card = ContactCard::new(peer_contact.public_key(), Some("Meet".into())).unwrap();
    deliver_channel_msg(&node, &peer_day, "PeerMeet", "hi", t0);
    let ask = AskWire::seal_and_sign(
        &peer_day,
        my_day_pk,
        t0 as u32,
        &Inner::Ask {
            number: make_num(81),
        },
    )
    .unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: ask.spread_id(),
                wire: ask.wire_bytes().to_vec(),
            },
        )
        .await;
    let row_id = nearby_asks(&node).await["asks"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    req_ok(
        &node,
        Request::NearbyAskAnswer {
            id: row_id.clone(),
            answer: NearbyAskAnswerKind::Yes,
        },
    )
    .await;
    let done = build_card_inner(
        STEP_DONE,
        &peer_contact,
        card,
        make_num(81),
        &peer_day.public_key(),
        &my_day_pk,
    )
    .unwrap();
    let wire = AskWire::seal_and_sign(&peer_day, my_day_pk, t0 as u32, &done).unwrap();
    node.node()
        .state
        .nearby_ask_commit_item(
            &rt,
            crate::node::nearby_ask::AskCommitItem {
                id: wire.spread_id(),
                wire: wire.wire_bytes().to_vec(),
            },
        )
        .await;
    assert_eq!(nearby_asks(&node).await["asks"][0]["contact_saved"], false);

    // The durable write fails: contact_forget answers an error, not success.
    *rt.before_write.lock().unwrap() = Some(Box::new(|| panic!("forced forget save failure")));
    assert_eq!(
        req_err(
            &node,
            Request::ContactForget {
                contact: peer_contact.id(),
            }
        )
        .await,
        "nearby_not_saved"
    );
    // Retrying once the write works marks the row saved and the next start does not pin it.
    node.node()
        .state
        .contacts
        .write()
        .unwrap()
        .remove(&peer_contact.id());
    req_ok(
        &node,
        Request::ContactForget {
            contact: peer_contact.id(),
        },
    )
    .await;
    kill_without_saving(&mut node).await;
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    assert_eq!(node.node().contact_key(peer_contact.id()), None);
    let row = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == row_id)
        .cloned()
        .unwrap();
    assert_eq!(row["contact_saved"], true);
    node.stop().await;
}

/// Names shown are claims: a fake-signs name is refused by the node and a channel
/// message carrying one is not trusted for Ask; a new day's key has its own signs and
/// the old row keeps the old day's signs, with no link between the two days.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_claimed_names_fake_signs_and_new_day_signs_are_not_linked() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("RULES_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    let t0 = DAY_0800_SECS;

    // The node refuses a name that could fake someone's signs.
    assert_eq!(
        req_err(
            &node,
            Request::NearbySetName {
                name: "Kite K7QD".into(),
            }
        )
        .await,
        "nearby_bad_name"
    );

    // A channel message whose name claims signs is not trusted for Ask.
    let fake = Identity::generate().unwrap();
    deliver_channel_msg(&node, &fake, "Kite K7QD", "fake signs name", t0);
    assert_eq!(
        req_err(
            &node,
            Request::NearbyAsk {
                author: fake.public_key().to_string(),
            }
        )
        .await,
        "nearby_ask_unknown"
    );

    // Day 1: someone writes as "Kite"; a row shows their signs.
    let day1 = Identity::generate().unwrap();
    deliver_channel_msg(&node, &day1, "Kite", "day one", t0);
    let row1_id = req_ok(
        &node,
        Request::NearbyAsk {
            author: day1.public_key().to_string(),
        },
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let row1 = nearby_asks(&node).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == row1_id)
        .cloned()
        .unwrap();
    let signs1 = row1["signs"].as_str().unwrap().to_owned();
    assert_eq!(row1["name"], "Kite");

    // Day 2: a new day identity with the same claimed name has different signs; the
    // old row keeps day 1's signs and there is no link between the two rows.
    let t2 = t0 + 24 * 3600;
    clock.store(t2 * 1000, Ordering::Relaxed);
    advance_mono(&node, 24 * 3600 * 1000);
    let day2 = Identity::generate().unwrap();
    deliver_channel_msg(&node, &day2, "Kite", "day two", t2);
    let row2_id = req_ok(
        &node,
        Request::NearbyAsk {
            author: day2.public_key().to_string(),
        },
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let asks = nearby_asks(&node).await;
    let row1_after = asks["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == row1_id)
        .cloned()
        .unwrap();
    let row2 = asks["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == row2_id)
        .cloned()
        .unwrap();
    assert_eq!(row1_after["signs"], signs1);
    assert_ne!(row2["signs"], signs1);
    assert_ne!(row1_after["author"], row2["author"]);
    assert_ne!(row1_id, row2_id);
    assert_eq!(row2["name"], "Kite");

    node.stop().await;
}

/// People under a block see nothing that tells them: blocking A on B sends no frame
/// or event to A, hides A's notes and Ask steps on B, and A's own row still reads
/// "asked" exactly as if no answer came.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_blocked_person_sees_no_hint_of_the_block() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut a = Peer::new("SIL_A");
    let mut b = Peer::new("SIL_B");
    start_nearby_clock(&mut a, &[&b], true, Some(clock.clone())).await;
    start_nearby_clock(&mut b, &[&a], true, Some(clock.clone())).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    for p in [&a, &b] {
        req_ok(p, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    }
    let a_day = set_name_and_send(&a, "Kite", "hello B").await;
    let b_day = set_name_and_send(&b, "Juniper", "hello A").await;
    wait_text(&b, "hello B").await;
    wait_text(&a, "hello A").await;

    let a_row_id = req_ok(
        &a,
        Request::NearbyAsk {
            author: b_day.clone(),
        },
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_ask_row(
        &b,
        |r| r["state"] == "waiting" && r["author"] == a_day,
        "B waiting for A",
    )
    .await;

    let a_ask_events_before: Vec<Value> = a
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| {
            e["event"]
                .as_str()
                .is_some_and(|n| n.starts_with("nearby_ask"))
        })
        .cloned()
        .collect();

    // B blocks A. A must learn nothing: no ask event, no error, no changed row.
    req_ok(
        &b,
        Request::NearbyBlock {
            author: a_day.clone(),
        },
    )
    .await;
    assert_eq!(nearby_status(&b).await["asks_waiting"], 0);
    assert!(nearby_asks(&b).await["asks"].as_array().unwrap().is_empty());
    assert!(
        read_messages(&b)
            .await
            .iter()
            .all(|m| m["text"] != "hello B"),
        "B no longer sees A's note"
    );

    // A writes again; B still hides it, and A still sees only "asked".
    let _ = req_ok(
        &a,
        Request::NearbySend {
            text: "after block".into(),
        },
    )
    .await;
    a.node().state.nearby_tick().await;
    b.node().state.nearby_tick().await;
    sleep(Duration::from_millis(300)).await;
    b.node().state.nearby_tick().await;
    let a_row = nearby_asks(&a).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == a_row_id)
        .cloned()
        .unwrap();
    assert_eq!(a_row["state"], "asked");
    assert!(
        events_named(&a, "nearby_ask_received").is_empty(),
        "A is not told anything by the block"
    );
    assert!(events_named(&a, "nearby_ask_agreed").is_empty());
    let a_ask_events_after: Vec<Value> = a
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| {
            e["event"]
                .as_str()
                .is_some_and(|n| n.starts_with("nearby_ask"))
        })
        .cloned()
        .collect();
    assert_eq!(
        a_ask_events_before, a_ask_events_after,
        "no Ask event reaches A because of the block"
    );
    assert_eq!(a.node().contact_key(b.id), None);

    a.stop().await;
    b.stop().await;
}

/// Fix 1: 4,096 authors with the longest names and notes still save; a block is saved and survives restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_big_author_lists_save_a_block_and_survive_restart() {
    let clock = Arc::new(AtomicU64::new(DAY_0800_SECS * 1000));
    let mut node = Peer::new("BIGSTATE_N");
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    req_ok(
        &node,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    let t0 = DAY_0800_SECS;
    let long_name = "é".repeat(20);
    let long_note = "x".repeat(512);
    {
        let rt = node.node().state.nearby_arc().unwrap();
        let mut inner = rt.inner.lock().unwrap();
        for i in 0..4096_u32 {
            let mut seed = [0x5a_u8; 32];
            seed[..4].copy_from_slice(&(i + 1).to_le_bytes());
            let author = Identity::from_seed(seed).unwrap();
            let msg = NearbyMessage::sign(&author, t0 as u32, &long_name, &long_note).unwrap();
            inner.ask.note_channel_message(&msg, t0, 0);
        }
    }
    let blocker = Identity::generate().unwrap().public_key().to_string();
    req_ok(
        &node,
        Request::NearbyBlock {
            author: blocker.clone(),
        },
    )
    .await;
    node.stop().await;
    start_nearby_clock(&mut node, &[], true, Some(clock.clone())).await;
    req_ok(&node, Request::NearbySetUtcOffset { utc_offset_secs: 0 }).await;
    let blocked = req_ok(&node, Request::NearbyBlocked).await;
    assert!(
        blocked["authors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["author"] == blocker),
        "block lost across restart: {blocked}"
    );
    node.stop().await;
}
