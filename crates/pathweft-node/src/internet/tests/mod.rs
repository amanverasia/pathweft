use super::{
    checkpoint::*, connector::*, journal::*, relay_session::*, retry::*, url_policy::*, *,
};
use anyhow::{Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

const T: u64 = 2_000_000;
type Peer = WebSocketStream<TcpStream>;
#[expect(
    clippy::result_large_err,
    reason = "tungstenite server callback response type"
)]
async fn connection(lab: &Lab) -> (Connection, Peer) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r = ApprovedRelay::lab(l.local_addr().unwrap().port());
    let (client, server) = tokio::join!(
        DirectConnector.connect(&r, [7; 32], lab.pool.token()),
        async {
            tokio_tungstenite::accept_hdr_async(
                l.accept().await.unwrap().0,
                |req: &tokio_tungstenite::tungstenite::handshake::server::Request, res| {
                    assert!(!req.headers().contains_key("sec-websocket-extensions"));
                    Ok(res)
                },
            )
            .await
            .unwrap()
        }
    );
    (client.unwrap(), server)
}
async fn pair(lab: &Lab) -> (Session, Peer) {
    let (c, p) = connection(lab).await;
    (Session::new(c), p)
}
async fn read(p: &mut Peer) -> Value {
    let m = p.next().await.unwrap().unwrap();
    parse(&m.into_data()).unwrap()
}
async fn send(p: &mut Peer, v: Value) {
    p.send(Message::text(v.to_string())).await.unwrap()
}
async fn live(p: &mut Peer) -> Value {
    let req = read(p).await;
    assert!(req[2].get("until").is_none());
    send(p, json!(["EOSE", req[1]])).await;
    req
}
async fn barrier(p: &mut Peer) {
    assert_eq!(read(p).await[0], "CLOSE");
    assert!(matches!(p.next().await, Some(Ok(Message::Ping(_)))));
    p.flush().await.unwrap();
}
struct Lab {
    dir: PathBuf,
    store: Store,
    pool: relay_pool::RelayPool,
    journal: WorkJournal,
    calls: AtomicUsize,
}
impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
impl Lab {
    fn new() -> Self {
        let dir = PathBuf::from(format!("/tmp/pw-relay-{}", uuid::Uuid::new_v4()));
        let store = Store::new(&dir, [1; 32]);
        Self {
            dir,
            pool: relay_pool::RelayPool::new(ConnectorMode::Direct, 1, "lab".into()),
            journal: WorkJournal::new(store.clone()),
            store,
            calls: AtomicUsize::new(0),
        }
    }
    fn input(&self) -> Ingress<'_, Self, Self> {
        Ingress {
            verifier: self,
            journal: &self.journal,
            dispatcher: self,
            clock: || T,
        }
    }
    async fn scan(&self, t: u64) -> Scan {
        Scan::begin(
            &self.store,
            Partition {
                relay: "wss://relay.example/".into(),
                keys: vec![[7; 32]],
                mode: ConnectorMode::Direct,
                generation: 1,
                key_mode: "pair".into(),
            },
            self.pool.token(),
            t,
            true,
            false,
            8192,
        )
        .await
        .unwrap()
    }
    async fn run(&self, s: &mut Session, scan: &mut Scan, page: usize) -> Result<()> {
        s.catch_up(
            scan,
            &self.store,
            Limits {
                slots: 2,
                bytes: 8192,
                page,
                suspect_cap: None,
            },
            self,
            &self.input(),
        )
        .await
    }
}
impl NostrSigner for Lab {
    fn pubkey(&self) -> [u8; 32] {
        [7; 32]
    }
    async fn sign(&self, mut unsigned: Value) -> Result<Value> {
        unsigned["pubkey"] = json!(hex::encode(self.pubkey()));
        unsigned["id"] = json!("auth");
        unsigned["sig"] = json!("fixture");
        Ok(unsigned)
    }
}
fn work(n: u8) -> VerifiedWork {
    VerifiedWork {
        outer: [n; 32],
        packet: [1; 16],
        sender: [2; 32],
        hash: [3; 32],
        source: [4; 32],
        message: [5; 16],
        replay: "ciphertext".into(),
    }
}
impl EventVerifier for Lab {
    async fn verify(&self, event: Value, _: u64) -> Result<Option<VerifiedWork>> {
        Ok((event["id"] == "wrap").then(|| work(1)))
    }
}
impl IngressDispatcher for Lab {
    async fn completed(&self, _: &Pending) -> Result<bool> {
        Ok(false)
    }
    async fn dispatch(&self, p: &Pending) -> Result<Delivery> {
        if !p.receipt_only {
            self.calls.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Delivery::Delivered)
    }
}
fn event(t: u64) -> Value {
    json!({"kind":1059,"content":"fixture","id":"wrap","created_at":t,"tags":[["p",hex::encode([7;32])]]})
}

#[tokio::test]
async fn acknowledgements_and_discard() {
    let lab = Lab::new();
    for (ok, reason, reply) in [
        (true, "", Reply::Accepted),
        (false, "blocked:", Reply::Permanent),
        (false, "pow:", Reply::Permanent),
        (false, "msg-too-large", Reply::Permanent),
        (
            false,
            "banned: too many rate-limit violations",
            Reply::Permanent,
        ),
        (false, "rate-limited:", Reply::Transient),
    ] {
        let (mut s, mut p) = pair(&lab).await;
        let input = lab.input();
        let (got, _) = tokio::join!(s.publish(event(T), &lab, &input), async {
            assert_eq!(read(&mut p).await[0], "EVENT");
            send(&mut p, json!(["OK", "wrap", ok, reason])).await;
        });
        assert_eq!(got.unwrap(), reply);
    }
    let mut a = Schedule::new(["a", "b", "c"].map(String::from), 1, T + 90000);
    a.begin("a", "wrap".into(), 1, T, true).unwrap();
    a.result("a", "wrap", 1, T, Outcome::Accepted, 0);
    assert_eq!(a.due(T), ["b", "c"]);
    a.persist(&lab.store, [0; 16]).await.unwrap();
    let mut a = Schedule::restore(&lab.store, [0; 16]).await.unwrap();
    assert_eq!(a.status(T), Status::WaitingForRecipient);
    assert_eq!(a.probe(T + 1799), None);
    assert_eq!(a.probe(T + 1800), Some(Probe::Query));
    assert_eq!(a.probe(T + 9000), Some(Probe::QueryAndRedeliver));
    assert_eq!(a.status(T + 90000), Status::Expired);
    a.authenticated_receipt();
    assert_eq!(a.status(T), Status::Delivered);
}

#[tokio::test]
async fn timeout_and_bad_frames() {
    let lab = Lab::new();
    for bad in ["", "oversize", "invalid", "loop"] {
        let (mut s, mut p) = pair(&lab).await;
        let input = lab.input();
        let (got, _) = tokio::join!(s.publish(event(T), &lab, &input), async {
            read(&mut p).await;
            match bad {
                "" => {
                    tokio::time::pause();
                    tokio::time::advance(Duration::from_secs(16)).await;
                    tokio::time::resume();
                }
                "oversize" => p.send(Message::text("x".repeat(FRAME + 1))).await.unwrap(),
                "invalid" => send(&mut p, json!(["AUTH", ""])).await,
                _ => {
                    send(&mut p, json!(["AUTH", "c"])).await;
                    send(&mut p, json!(["AUTH", "c"])).await;
                }
            }
        });
        assert!(got.is_err());
        assert_eq!(s.state(), State::Backoff);
    }
    assert!(parse(br#"{"a":1,"\u0061":2}"#).is_err());
    assert!(parse(b"[[[[[[[[[0]]]]]]]]]").is_err());
}
#[tokio::test]
async fn auth_ok_requires_operation_retry() {
    let lab = Lab::new();
    for history in [false, true] {
        let (mut s, mut p) = pair(&lab).await;
        let mut scan = lab.scan(T).await;
        let (_, ()) = tokio::join!(
            async {
                if history {
                    lab.run(&mut s, &mut scan, 256).await.unwrap()
                } else {
                    assert_eq!(
                        s.publish(event(T), &lab, &lab.input()).await.unwrap(),
                        Reply::Accepted
                    )
                }
            },
            async {
                if history {
                    live(&mut p).await;
                }
                let cmd = read(&mut p).await;
                send(&mut p, json!(["AUTH", "challenge"])).await;
                send(
                    &mut p,
                    if history {
                        json!(["CLOSED", cmd[1], "auth-required:"])
                    } else {
                        json!(["OK", "wrap", false, "auth-required:"])
                    },
                )
                .await;
                let auth = read(&mut p).await;
                assert_eq!(auth[1]["kind"], 22242);
                assert_eq!(auth[1]["tags"][1][1], "challenge");
                assert_eq!(auth[1]["created_at"], T);
                send(&mut p, json!(["OK", "auth", true, ""])).await;
                assert_eq!(read(&mut p).await, cmd);
                send(
                    &mut p,
                    if history {
                        json!(["EOSE", cmd[1]])
                    } else {
                        json!(["OK", "wrap", true, ""])
                    },
                )
                .await;
                if history {
                    barrier(&mut p).await;
                }
            }
        );
    }
}
/// A session connected to the mock relay, which may ask for a login.
async fn relay_session(lab: &Lab, relay: &crate::internet::lab::LabRelay) -> Session {
    let connection = DirectConnector
        .connect(&ApprovedRelay::lab(relay.port), [7; 32], lab.pool.token())
        .await
        .unwrap();
    Session::new(connection)
}

#[tokio::test]
async fn handshake_refusal_is_typed_and_keeps_only_whole_seconds() {
    let lab = Lab::new();
    for (status, header, expected) in [
        (429u16, Some("90"), Some(90)),
        (503, None, None),
        (429, Some("Wed, 21 Oct 2015 07:28:00 GMT"), None),
        (429, Some("12.5"), None),
        (429, Some("junk"), None),
    ] {
        let relay = crate::internet::lab::LabRelay::new().await;
        {
            let mut h = relay.handshake.lock().unwrap();
            h.remaining = 1;
            h.status = status;
            h.retry_after = header.map(str::to_owned);
        }
        let result = DirectConnector
            .connect(&ApprovedRelay::lab(relay.port), [7; 32], lab.pool.token())
            .await;
        let err = match result {
            Ok(_) => panic!("handshake accepted"),
            Err(e) => e,
        };
        let refused = err.downcast_ref::<HandshakeRefused>().unwrap();
        assert_eq!(refused.status, status);
        assert_eq!(refused.retry_after, expected);
        assert_eq!(err.to_string(), format!("handshake http {status}"));
    }
    // Other statuses keep today's ordinary handshake error.
    let relay = crate::internet::lab::LabRelay::new().await;
    {
        let mut h = relay.handshake.lock().unwrap();
        h.remaining = 1;
        h.status = 403;
    }
    let result = DirectConnector
        .connect(&ApprovedRelay::lab(relay.port), [7; 32], lab.pool.token())
        .await;
    let err = match result {
        Ok(_) => panic!("handshake accepted"),
        Err(e) => e,
    };
    assert!(err.downcast_ref::<HandshakeRefused>().is_none());
}

#[tokio::test]
async fn retry_after_does_not_leak_into_the_next_publish() {
    let lab = Lab::new();
    let relay = crate::internet::lab::LabRelay::new().await;
    relay.refusals.store(6, Ordering::Relaxed);
    let mut s = relay_session(&lab, &relay).await;
    assert_eq!(
        s.publish(event(T), &lab, &lab.input()).await.unwrap(),
        Reply::Transient
    );
    assert_eq!(s.retry_after, 90);
    relay.refusals.store(0, Ordering::Relaxed);
    assert_eq!(
        s.publish(event(T + 1), &lab, &lab.input()).await.unwrap(),
        Reply::Accepted
    );
    assert_eq!(s.retry_after, 0);
}

/// Brings up a session with `slots - 1` live subscriptions and returns it
/// with its peer and the live sub ids.
async fn live_session(lab: &Lab, mut scan: Scan, slots: usize) -> (Session, Peer, Vec<String>) {
    let (mut s, mut p) = pair(lab).await;
    let input = lab.input();
    let (res, ids) = tokio::join!(
        s.catch_up(
            &mut scan,
            &lab.store,
            Limits {
                slots,
                bytes: 8192,
                page: 256,
                suspect_cap: None,
            },
            lab,
            &input,
        ),
        async {
            let mut ids = vec![];
            loop {
                let m = p.next().await.unwrap().unwrap();
                match m {
                    Message::Text(t) => {
                        let f = parse(t.as_bytes()).unwrap();
                        if f[0] == "REQ" {
                            if f[2]["until"].is_null() {
                                ids.push(f[1].as_str().unwrap().to_owned());
                            }
                            send(&mut p, json!(["EOSE", f[1]])).await;
                            if !f[2]["until"].is_null() {
                                assert_eq!(read(&mut p).await[0], "CLOSE");
                            }
                        }
                    }
                    Message::Ping(_) => {
                        p.flush().await.unwrap();
                        break;
                    }
                    _ => {}
                }
            }
            ids
        }
    );
    res.unwrap();
    (s, p, ids)
}

#[tokio::test]
async fn event_ok_before_auth_ok_is_accepted() {
    let lab = Lab::new();
    let relay = crate::internet::lab::LabRelay::new().await;
    relay.login.store(1, Ordering::Relaxed);
    let mut s = relay_session(&lab, &relay).await;
    assert_eq!(
        s.publish(event(T), &lab, &lab.input()).await.unwrap(),
        Reply::Accepted
    );
    assert_eq!(relay.attempts.load(Ordering::Relaxed), 1);
    assert_eq!(relay.events.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_late_auth_ok_keeps_the_session_usable() {
    let lab = Lab::new();
    let relay = crate::internet::lab::LabRelay::new().await;
    relay.login.store(1, Ordering::Relaxed);
    let mut s = relay_session(&lab, &relay).await;
    assert_eq!(
        s.publish(event(T), &lab, &lab.input()).await.unwrap(),
        Reply::Accepted
    );
    // The relay's OK for our AUTH is still unread; the next publish must
    // consume it and then accept its own event.
    assert_eq!(
        s.publish(event(T + 1), &lab, &lab.input()).await.unwrap(),
        Reply::Accepted
    );
    assert_eq!(relay.auths.load(Ordering::Relaxed), 1);
    assert_eq!(relay.attempts.load(Ordering::Relaxed), 2);
    assert_eq!(relay.events.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_late_auth_refusal_does_not_undo_an_accepted_publish() {
    let lab = Lab::new();
    let relay = crate::internet::lab::LabRelay::new().await;
    relay.login.store(2, Ordering::Relaxed);
    let mut s = relay_session(&lab, &relay).await;
    assert_eq!(
        s.publish(event(T), &lab, &lab.input()).await.unwrap(),
        Reply::Accepted
    );
    // The next operation reads the late refusal and behaves as today.
    let err = s.listen(&lab, &lab.input()).await.unwrap_err();
    assert!(err.to_string().contains("auth denied"), "{err}");
    assert_eq!(s.state(), State::NeedsExchange);
    assert!(s.publish(event(T + 1), &lab, &lab.input()).await.is_err());
}

#[tokio::test]
async fn catch_up_retries_after_eose_before_login() {
    let lab = Lab::new();
    let relay = crate::internet::lab::LabRelay::new().await;
    relay.login.store(3, Ordering::Relaxed);
    relay.events.lock().unwrap().push(event(T));
    let mut s = relay_session(&lab, &relay).await;
    let mut scan = lab.scan(T).await;
    lab.run(&mut s, &mut scan, 256).await.unwrap();
    assert_eq!(scan.checkpoint, Some(T));
    // Live, its repeat after the login, then history.
    assert_eq!(relay.requests.load(Ordering::Relaxed), 3);
}

/// Accepts every event with its own work identity, so a test can count them.
struct Every;
impl EventVerifier for Every {
    async fn verify(&self, event: Value, _: u64) -> Result<Option<VerifiedWork>> {
        let n = event["created_at"].as_u64().unwrap_or(0) as u8;
        let mut w = work(n);
        w.sender[0] = n;
        w.packet[0] = n;
        w.hash[0] = n;
        w.source[0] = n;
        w.message[0] = n;
        w.replay = format!("ciphertext-{n}");
        Ok(Some(w))
    }
}

#[tokio::test]
async fn events_hidden_before_login_all_arrive_after_it() {
    let lab = Lab::new();
    let relay = crate::internet::lab::LabRelay::new().await;
    relay.login.store(4, Ordering::Relaxed);
    relay.events.lock().unwrap().push(event(T));
    relay.events.lock().unwrap().push(event(T + 1));
    let mut s = relay_session(&lab, &relay).await;
    let mut scan = lab.scan(T).await;
    let every = Every;
    let input = Ingress {
        verifier: &every,
        journal: &lab.journal,
        dispatcher: &lab,
        clock: || T,
    };
    s.catch_up(
        &mut scan,
        &lab.store,
        Limits {
            slots: 2,
            bytes: 8192,
            page: 256,
            suspect_cap: None,
        },
        &lab,
        &input,
    )
    .await
    .unwrap();
    assert_eq!(lab.calls.load(Ordering::SeqCst), 2);
    assert_eq!(relay.connections.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn history_count_restarts_after_a_login_retry() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    let (mut s, mut p) = pair(&lab).await;
    let (res, ()) = tokio::join!(lab.run(&mut s, &mut scan, 3), async {
        let live = read(&mut p).await;
        assert_eq!(live[0], "REQ");
        send(&mut p, json!(["EOSE", live[1]])).await;
        let h = read(&mut p).await;
        assert_eq!(h[0], "REQ");
        for _ in 0..2 {
            send(&mut p, json!(["EVENT", h[1], event(T)])).await;
        }
        send(&mut p, json!(["AUTH", "late"])).await;
        let auth = read(&mut p).await;
        assert_eq!(auth[1]["kind"], 22242);
        // EOSE before the login answer: it is not coverage.
        send(&mut p, json!(["EOSE", h[1]])).await;
        send(&mut p, json!(["OK", auth[1]["id"], true, ""])).await;
        // The same request is sent once more and its EOSE is the answer.
        assert_eq!(read(&mut p).await, h);
        for _ in 0..2 {
            send(&mut p, json!(["EVENT", h[1], event(T)])).await;
        }
        send(&mut p, json!(["EOSE", h[1]])).await;
        // Two events are below the page of three, so no split follows.
        assert_eq!(read(&mut p).await[0], "CLOSE");
        assert!(matches!(p.next().await, Some(Ok(Message::Ping(_)))));
        p.flush().await.unwrap();
    });
    res.unwrap();
}

#[tokio::test]
async fn refused_login_after_eose_keeps_todays_result() {
    let lab = Lab::new();
    let relay = crate::internet::lab::LabRelay::new().await;
    relay.login.store(5, Ordering::Relaxed);
    let mut s = relay_session(&lab, &relay).await;
    let mut scan = lab.scan(T).await;
    let err = lab.run(&mut s, &mut scan, 256).await.unwrap_err();
    assert!(err.to_string().contains("auth denied"), "{err}");
    assert_eq!(s.state(), State::NeedsExchange);
}

#[tokio::test]
async fn unanswered_login_ends_at_the_deadline() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    let (mut s, mut p) = pair(&lab).await;
    let (res, ()) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
        let live = read(&mut p).await;
        send(&mut p, json!(["AUTH", "never"])).await;
        read(&mut p).await;
        send(&mut p, json!(["EOSE", live[1]])).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::time::resume();
    });
    let err = res.unwrap_err();
    assert!(err.to_string().contains("deadline"), "{err}");
}

#[tokio::test]
async fn auth_ok_before_eose_repeats_the_live_request() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    let (mut s, mut p) = pair(&lab).await;
    let (res, ()) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
        let live = read(&mut p).await;
        send(&mut p, json!(["AUTH", "first"])).await;
        let auth = read(&mut p).await;
        send(&mut p, json!(["OK", auth[1]["id"], true, ""])).await;
        // The first REQ's EOSE comes after the login finished.
        send(&mut p, json!(["EOSE", live[1]])).await;
        assert_eq!(read(&mut p).await, live);
        send(&mut p, json!(["EOSE", live[1]])).await;
        let h = read(&mut p).await;
        send(&mut p, json!(["EOSE", h[1]])).await;
        barrier(&mut p).await;
    });
    res.unwrap();
}

#[tokio::test]
async fn auth_ok_before_eose_repeats_the_history_request() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    let (mut s, mut p) = pair(&lab).await;
    let (res, ()) = tokio::join!(lab.run(&mut s, &mut scan, 3), async {
        let live = read(&mut p).await;
        send(&mut p, json!(["EOSE", live[1]])).await;
        let h = read(&mut p).await;
        send(&mut p, json!(["EVENT", h[1], event(T)])).await;
        send(&mut p, json!(["AUTH", "first"])).await;
        let auth = read(&mut p).await;
        send(&mut p, json!(["OK", auth[1]["id"], true, ""])).await;
        send(&mut p, json!(["EOSE", h[1]])).await;
        assert_eq!(read(&mut p).await, h);
        send(&mut p, json!(["EVENT", h[1], event(T)])).await;
        send(&mut p, json!(["EOSE", h[1]])).await;
        assert_eq!(read(&mut p).await[0], "CLOSE");
        assert!(matches!(p.next().await, Some(Ok(Message::Ping(_)))));
        p.flush().await.unwrap();
    });
    res.unwrap();
}

#[tokio::test]
async fn a_second_challenge_during_the_repeat_sends_one_more() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    let (mut s, mut p) = pair(&lab).await;
    let (res, ()) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
        let live = read(&mut p).await;
        send(&mut p, json!(["AUTH", "first"])).await;
        let a1 = read(&mut p).await;
        send(&mut p, json!(["OK", a1[1]["id"], true, ""])).await;
        send(&mut p, json!(["EOSE", live[1]])).await;
        assert_eq!(read(&mut p).await, live);
        send(&mut p, json!(["AUTH", "second"])).await;
        let a2 = read(&mut p).await;
        // The repeat's EOSE arrives while the second login is pending.
        send(&mut p, json!(["EOSE", live[1]])).await;
        send(&mut p, json!(["OK", a2[1]["id"], true, ""])).await;
        assert_eq!(read(&mut p).await, live);
        send(&mut p, json!(["EOSE", live[1]])).await;
        let h = read(&mut p).await;
        send(&mut p, json!(["EOSE", h[1]])).await;
        barrier(&mut p).await;
    });
    res.unwrap();
}

#[tokio::test]
async fn listen_after_an_unanswered_login_ends_at_the_deadline() {
    let lab = Lab::new();
    let (mut s, mut p) = pair(&lab).await;
    let input = lab.input();
    let (res, ()) = tokio::join!(s.publish(event(T), &lab, &input), async {
        let ev = read(&mut p).await;
        assert_eq!(ev[0], "EVENT");
        send(&mut p, json!(["AUTH", "never"])).await;
        read(&mut p).await;
        send(&mut p, json!(["OK", ev[1]["id"], true, ""])).await;
    });
    assert_eq!(res.unwrap(), Reply::Accepted);
    let (res, ()) = tokio::join!(s.listen(&lab, &input), async {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::time::resume();
    });
    let err = res.unwrap_err();
    assert!(err.to_string().contains("deadline"), "{err}");
}

#[tokio::test]
async fn no_login_sends_one_request_per_operation() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    let (mut s, mut p) = pair(&lab).await;
    let (res, ()) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
        let live = read(&mut p).await;
        assert_eq!(live[0], "REQ");
        send(&mut p, json!(["EOSE", live[1]])).await;
        let h = read(&mut p).await;
        assert_eq!(h[0], "REQ");
        send(&mut p, json!(["EOSE", h[1]])).await;
        assert_eq!(read(&mut p).await[0], "CLOSE");
        assert!(matches!(p.next().await, Some(Ok(Message::Ping(_)))));
        p.flush().await.unwrap();
    });
    res.unwrap();
}

#[tokio::test]
async fn publish_is_degraded_when_a_live_auth_is_required_during_it() {
    for two in [false, true] {
        let lab = Lab::new();
        let mut scan = if two {
            two_key_scan(&lab, T).await
        } else {
            lab.scan(T).await
        };
        if two {
            // Split the live page so two subscriptions are established.
            scan.live_refused(&lab.store, 0).await.unwrap();
            assert_eq!(scan.live.len(), 2);
        }
        let slots = if two { 3 } else { 2 };
        let (mut s, mut p, ids) = live_session(&lab, scan, slots).await;
        assert_eq!(ids.len(), slots - 1);
        let input = lab.input();
        let (res, ()) = tokio::join!(s.publish(event(T), &lab, &input), async {
            let ev = read(&mut p).await;
            assert_eq!(ev[0], "EVENT");
            send(&mut p, json!(["AUTH", "during"])).await;
            read(&mut p).await;
            send(&mut p, json!(["CLOSED", ids[0], "auth-required:"])).await;
            send(&mut p, json!(["OK", ev[1]["id"], true, ""])).await;
            // publish() closes whatever live subs are left after Degraded.
            for _ in 1..ids.len() {
                let m = tokio::time::timeout(Duration::from_secs(1), read(&mut p))
                    .await
                    .unwrap();
                assert_eq!(m[0], "CLOSE");
            }
        });
        assert_eq!(res.unwrap(), Reply::Accepted);
        assert_eq!(s.state(), State::Degraded);
    }
}

#[tokio::test]
async fn an_event_ok_after_an_auth_required_refusal_is_not_accepted() {
    let lab = Lab::new();
    let input = lab.input();
    let (mut s, mut p) = pair(&lab).await;
    let (res, ()) = tokio::join!(s.publish(event(T), &lab, &input), async {
        read(&mut p).await;
        send(&mut p, json!(["AUTH", "late"])).await;
        read(&mut p).await;
        send(&mut p, json!(["OK", "wrap", false, "auth-required:"])).await;
        // The event's OK comes before the login answer.
        send(&mut p, json!(["OK", "wrap", true, ""])).await;
    });
    let err = res.unwrap_err();
    assert!(err.to_string().contains("unconfirmed auth"), "{err}");
}

#[tokio::test]
async fn barrier_waits_for_a_pending_login() {
    for ok in [true, false] {
        let lab = Lab::new();
        let mut scan = lab.scan(T).await;
        let (mut s, mut p) = pair(&lab).await;
        let (res, ()) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
            let live = read(&mut p).await;
            send(&mut p, json!(["EOSE", live[1]])).await;
            let h = read(&mut p).await;
            send(&mut p, json!(["EOSE", h[1]])).await;
            assert_eq!(read(&mut p).await[0], "CLOSE");
            assert!(matches!(p.next().await, Some(Ok(Message::Ping(_)))));
            send(&mut p, json!(["AUTH", "barrier"])).await;
            let auth = read(&mut p).await;
            // The pong is read while the login is still pending.
            p.flush().await.unwrap();
            send(
                &mut p,
                json!(["OK", auth[1]["id"], ok, if ok { "" } else { "error:" }]),
            )
            .await;
        });
        if ok {
            res.unwrap();
        } else {
            let err = res.unwrap_err();
            assert!(err.to_string().contains("auth denied"), "{err}");
            assert_eq!(s.state(), State::NeedsExchange);
        }
    }
}

#[tokio::test]
async fn eose_then_auth_required_repeats_once_for_one_login() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    let (mut s, mut p) = pair(&lab).await;
    let (res, ()) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
        let live = read(&mut p).await;
        send(&mut p, json!(["AUTH", "one"])).await;
        let auth = read(&mut p).await;
        send(&mut p, json!(["EOSE", live[1]])).await;
        send(&mut p, json!(["CLOSED", live[1], "auth-required:"])).await;
        send(&mut p, json!(["OK", auth[1]["id"], true, ""])).await;
        assert_eq!(read(&mut p).await, live);
        send(&mut p, json!(["EOSE", live[1]])).await;
        // A second repeat would be another live REQ here.
        let h = read(&mut p).await;
        assert_eq!(h[0], "REQ");
        assert!(!h[2]["until"].is_null());
        send(&mut p, json!(["EOSE", h[1]])).await;
        assert_eq!(read(&mut p).await[0], "CLOSE");
        assert!(matches!(p.next().await, Some(Ok(Message::Ping(_)))));
        p.flush().await.unwrap();
    });
    res.unwrap();
}

#[tokio::test]
async fn live_history_race_reconnect_and_split() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    assert_eq!(scan.pending[0].since, T - HORIZON);
    let (mut s, mut p) = pair(&lab).await;
    let (res, _) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
        live(&mut p).await;
        let h = read(&mut p).await;
        send(&mut p, json!(["EOSE", h[1]])).await;
        barrier(&mut p).await;
    });
    res.unwrap();
    for drop_socket in [true, false] {
        let mut scan = lab.scan(T + 500).await;
        assert_eq!(scan.checkpoint, Some(T));
        let (mut s, mut p) = pair(&lab).await;
        let (res, _) = tokio::join!(lab.run(&mut s, &mut scan, 1), async move {
            let live = live(&mut p).await;
            assert!(live[2].get("until").is_none());
            let h = read(&mut p).await;
            let a = h[2]["since"].as_u64().unwrap();
            let b = h[2]["until"].as_u64().unwrap();
            assert_eq!((a, b), (T - 172800 - 1800, T + 1400));
            if drop_socket {
                return;
            }
            let ev = event(T - 172800);
            for id in [&live[1], &h[1]] {
                send(&mut p, json!(["EVENT", id, ev])).await;
            }
            send(&mut p, json!(["EOSE", h[1]])).await;
            let m = (a + b) / 2;
            for (lo, hi) in [(a, m), (m + 1, b)] {
                assert_eq!(read(&mut p).await[0], "CLOSE");
                let page = read(&mut p).await;
                assert_eq!(page[2]["since"], lo);
                assert_eq!(page[2]["until"], hi);
                send(&mut p, json!(["EOSE", page[1]])).await;
            }
            barrier(&mut p).await;
        });
        if drop_socket {
            assert!(res.is_err());
            assert_eq!(scan.checkpoint, Some(T))
        } else {
            res.unwrap();
            assert_eq!(scan.checkpoint, Some(T + 500));
            assert_eq!(lab.calls.load(Ordering::SeqCst), 1)
        }
    }
}
#[tokio::test]
async fn saturated_second_survives_restart() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    scan.pending[0].since = T;
    scan.pending[0].until = T;
    let (mut s, mut p) = pair(&lab).await;
    let (res, _) = tokio::join!(lab.run(&mut s, &mut scan, 1), async {
        live(&mut p).await;
        let h = read(&mut p).await;
        send(&mut p, json!(["EVENT", h[1], event(T)])).await;
        send(&mut p, json!(["EOSE", h[1]])).await;
        barrier(&mut p).await;
    });
    assert!(res.is_err());
    assert_eq!(s.state(), State::Degraded);
    let scan = lab.scan(T + 1).await;
    assert_eq!(scan.gaps.len(), 1);
    assert_eq!(scan.checkpoint, None);
}
#[tokio::test]
async fn pending_recovery_conflict_and_throttling() {
    struct Crash;
    impl IngressDispatcher for Crash {
        async fn completed(&self, _: &Pending) -> Result<bool> {
            Ok(false)
        }
        async fn dispatch(&self, _: &Pending) -> Result<Delivery> {
            bail!("power loss")
        }
    }
    let lab = Lab::new();
    assert!(lab.journal.ingest(work(1), T, &Crash).await.is_err());
    let j = WorkJournal::new(lab.store.clone());
    j.recover(&lab).await.unwrap();
    for (n, delay, result) in [
        (1, 60, Disposition::Repeated),
        (2, 61, Disposition::Recovery),
        (3, 62, Disposition::Repeated),
    ] {
        assert_eq!(j.ingest(work(n), T + delay, &lab).await.unwrap(), result);
    }
    let mut other = work(4);
    other.hash = [9; 32];
    assert_eq!(
        j.ingest(other, T + 65, &lab).await.unwrap(),
        Disposition::Conflict
    );
    assert_eq!(lab.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_held_copy_arriving_through_a_reader_is_delivered_and_the_checkpoint_moves() {
    struct TwoCopies {
        b_calls: AtomicUsize,
    }
    impl NostrSigner for TwoCopies {
        fn pubkey(&self) -> [u8; 32] {
            [7; 32]
        }
        async fn sign(&self, mut unsigned: Value) -> Result<Value> {
            unsigned["pubkey"] = json!(hex::encode(self.pubkey()));
            unsigned["id"] = json!("auth");
            unsigned["sig"] = json!("fixture");
            Ok(unsigned)
        }
    }
    impl EventVerifier for TwoCopies {
        async fn verify(&self, event: Value, _: u64) -> Result<Option<VerifiedWork>> {
            Ok((event["id"] == "copy-b").then(copy_b))
        }
    }
    impl IngressDispatcher for TwoCopies {
        async fn completed(&self, _: &Pending) -> Result<bool> {
            Ok(false)
        }
        async fn dispatch(&self, p: &Pending) -> Result<Delivery> {
            if p.work.outer == work(1).outer {
                bail!("stale sender key");
            }
            self.b_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Delivery::Delivered)
        }
    }
    let lab = Lab::new();
    // Copy A (old sender key) is pending and failing.
    let fail_all = Counter::new();
    fail_all.fail.store(usize::MAX, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &fail_all).await.is_err());
    let two = TwoCopies {
        b_calls: AtomicUsize::new(0),
    };
    let mut scan = lab.scan(T).await;
    let (mut s, mut p) = pair(&lab).await;
    let input = Ingress {
        verifier: &two,
        journal: &lab.journal,
        dispatcher: &two,
        clock: || T,
    };
    let (res, _) = tokio::join!(
        s.catch_up(
            &mut scan,
            &lab.store,
            Limits {
                slots: 2,
                bytes: 8192,
                page: 256,
                suspect_cap: None,
            },
            &two,
            &input,
        ),
        async {
            live(&mut p).await;
            let h = read(&mut p).await;
            let mut ev = event(T);
            ev["id"] = json!("copy-b");
            send(&mut p, json!(["EVENT", h[1], ev])).await;
            send(&mut p, json!(["EOSE", h[1]])).await;
            barrier(&mut p).await;
        }
    );
    res.unwrap();
    // B was held against the failing A and delivered in the same pass; the
    // checkpoint moved past it instead of losing it.
    assert_eq!(two.b_calls.load(Ordering::SeqCst), 1);
    assert_eq!(lab.scan(T).await.checkpoint, Some(T));
}

/// A dispatcher that stays inside `dispatch` until the test releases it, so
/// the claim of one message can be held while another reader arrives.
struct Gate {
    entered: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
    calls: AtomicUsize,
    fail: AtomicUsize,
}
impl Gate {
    fn new() -> Self {
        Self {
            entered: tokio::sync::Semaphore::new(0),
            release: tokio::sync::Semaphore::new(0),
            calls: AtomicUsize::new(0),
            fail: AtomicUsize::new(0),
        }
    }
    async fn entered(&self) {
        self.entered.acquire().await.unwrap().forget();
    }
    fn release(&self, n: usize) {
        self.release.add_permits(n);
    }
}
impl IngressDispatcher for Gate {
    async fn completed(&self, _: &Pending) -> Result<bool> {
        Ok(false)
    }
    async fn dispatch(&self, _: &Pending) -> Result<Delivery> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.entered.add_permits(1);
        self.release.acquire().await.unwrap().forget();
        if call <= self.fail.load(Ordering::SeqCst) {
            bail!("dispatch failed")
        }
        Ok(Delivery::Delivered)
    }
}

/// A dispatcher that never blocks. The first `fail` calls fail, later ones
/// succeed.
struct Counter {
    calls: AtomicUsize,
    fail: AtomicUsize,
    dropped: AtomicUsize,
}
impl Counter {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            fail: AtomicUsize::new(0),
            dropped: AtomicUsize::new(0),
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}
impl IngressDispatcher for Counter {
    async fn completed(&self, _: &Pending) -> Result<bool> {
        Ok(false)
    }
    async fn dispatch(&self, _: &Pending) -> Result<Delivery> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call <= self.fail.load(Ordering::SeqCst) {
            bail!("dispatch failed")
        }
        if call <= self.dropped.load(Ordering::SeqCst) {
            return Ok(Delivery::Dropped);
        }
        Ok(Delivery::Delivered)
    }
}

/// A dispatcher keyed by outer id: one outer always fails, one drops, the
/// rest deliver (and remember delivery, so `completed` answers true after).
struct Router {
    fail_outer: [u8; 32],
    drop_outer: [u8; 32],
    calls: std::sync::Mutex<std::collections::BTreeMap<[u8; 32], usize>>,
    done: std::sync::Mutex<std::collections::BTreeSet<[u8; 32]>>,
}
impl Router {
    fn new(fail_outer: [u8; 32], drop_outer: [u8; 32]) -> Self {
        Self {
            fail_outer,
            drop_outer,
            calls: Default::default(),
            done: Default::default(),
        }
    }
    fn calls(&self, outer: &[u8; 32]) -> usize {
        self.calls.lock().unwrap().get(outer).copied().unwrap_or(0)
    }
    fn delivered(&self, outer: &[u8; 32]) -> bool {
        self.done.lock().unwrap().contains(outer)
    }
}
impl IngressDispatcher for Router {
    async fn completed(&self, p: &Pending) -> Result<bool> {
        Ok(self.delivered(&p.work.outer))
    }
    async fn dispatch(&self, p: &Pending) -> Result<Delivery> {
        *self.calls.lock().unwrap().entry(p.work.outer).or_insert(0) += 1;
        if p.work.outer == self.fail_outer {
            bail!("stale outer");
        }
        if p.work.outer == self.drop_outer {
            return Ok(Delivery::Dropped);
        }
        self.done.lock().unwrap().insert(p.work.outer);
        Ok(Delivery::Delivered)
    }
}

/// Copy B of the message in `work(1)`, under a rotated sender key.
fn copy_b() -> VerifiedWork {
    let mut w = work(9);
    w.sender = [8; 32];
    w.packet = [8; 16];
    w.hash = [8; 32];
    w
}

async fn one_waiter(lab: &Lab) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while lab.store.claim_waiters() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("one reader waits for the claim");
}

#[tokio::test]
async fn a_second_reader_waits_for_the_claim_and_records_both_outer_ids() {
    let lab = Lab::new();
    let gate = Arc::new(Gate::new());
    let first = tokio::spawn({
        let (journal, gate) = (lab.journal.clone(), gate.clone());
        async move { journal.ingest(work(1), T, &*gate).await }
    });
    gate.entered().await;
    let mut duplicate = work(1);
    duplicate.outer = [9; 32];
    let second = tokio::spawn({
        let (journal, gate, duplicate) = (lab.journal.clone(), gate.clone(), duplicate.clone());
        async move { journal.ingest(duplicate, T, &*gate).await }
    });
    one_waiter(&lab).await;
    gate.release(1);
    assert_eq!(first.await.unwrap().unwrap(), Disposition::Applied);
    assert_eq!(second.await.unwrap().unwrap(), Disposition::Repeated);
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    // At T+61 the 60-second inner window is over: only a recorded outer id
    // can still make this a repeat.
    assert_eq!(
        lab.journal.ingest(duplicate, T + 61, &*gate).await.unwrap(),
        Disposition::Repeated
    );
}

#[tokio::test]
async fn a_failed_first_dispatch_is_finished_by_the_second_reader() {
    let lab = Lab::new();
    let gate = Arc::new(Gate::new());
    gate.fail.store(1, Ordering::SeqCst);
    let first = tokio::spawn({
        let (journal, gate) = (lab.journal.clone(), gate.clone());
        async move { journal.ingest(work(1), T, &*gate).await }
    });
    gate.entered().await;
    let mut duplicate = work(1);
    duplicate.outer = [9; 32];
    let second = tokio::spawn({
        let (journal, gate, duplicate) = (lab.journal.clone(), gate.clone(), duplicate.clone());
        async move { journal.ingest(duplicate, T, &*gate).await }
    });
    one_waiter(&lab).await;
    gate.release(1);
    assert!(first.await.unwrap().is_err());
    gate.entered().await;
    gate.release(1);
    assert_eq!(second.await.unwrap().unwrap(), Disposition::Repeated);
    assert_eq!(gate.calls.load(Ordering::SeqCst), 2);
    // The pending entry is gone and both outer ids are recorded, so later
    // copies are merely repeated.
    for copy in [work(1), duplicate] {
        assert_eq!(
            lab.journal.ingest(copy, T + 61, &*gate).await.unwrap(),
            Disposition::Repeated
        );
    }
}

#[tokio::test]
async fn a_new_copy_is_dispatched_after_its_old_work_is_dropped() {
    let lab = Lab::new();
    let d = Counter::new();
    d.fail.store(1, Ordering::SeqCst);
    d.dropped.store(2, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &d).await.is_err());
    // The old copy is pending. Its route is gone, so finishing it succeeds
    // without delivering; the new copy under the new key must still go out,
    // even inside the 60 s window.
    let mut newer = work(1);
    newer.outer = [9; 32];
    newer.sender = [8; 32];
    newer.packet = [8; 16];
    newer.hash = [8; 32];
    // The inner row is kept with time 0 (never delivered), so this copy is
    // ordinary work again, not receipt-only recovery: nothing was ever
    // delivered for it to ask about.
    assert_eq!(
        lab.journal.ingest(newer, T + 10, &d).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(d.calls(), 3);
}

#[tokio::test]
async fn a_drop_in_recovery_keeps_the_repeat_window_for_the_next_copy() {
    let lab = Lab::new();
    let d = Counter::new();
    assert_eq!(
        lab.journal.ingest(work(1), T, &d).await.unwrap(),
        Disposition::Applied
    );
    let mut p2 = work(1);
    p2.outer = [2; 32];
    p2.packet = [2; 16];
    p2.hash = [2; 32];
    d.fail.store(2, Ordering::SeqCst);
    assert!(lab.journal.ingest(p2, T + 61, &d).await.is_err());
    d.dropped.store(3, Ordering::SeqCst);
    lab.journal.recover(&d).await.unwrap();
    // The message was delivered earlier, so the recovery copy's drop does
    // not reset the inner time: a copy one second later is inside the
    // window from the recovery copy and is a repeat. Past the window it
    // dispatches again.
    let mut p3 = work(1);
    p3.outer = [3; 32];
    p3.packet = [3; 16];
    p3.hash = [3; 32];
    assert_eq!(
        lab.journal.ingest(p3.clone(), T + 62, &d).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(d.calls(), 3);
    let mut p4 = work(1);
    p4.outer = [4; 32];
    p4.packet = [4; 16];
    p4.hash = [4; 32];
    assert_eq!(
        lab.journal.ingest(p4, T + 122, &d).await.unwrap(),
        Disposition::Recovery
    );
    assert_eq!(d.calls(), 4);
}

#[tokio::test]
async fn a_first_dispatch_drop_does_not_suppress_the_next_copy() {
    let lab = Lab::new();
    let d = Counter::new();
    d.dropped.store(1, Ordering::SeqCst);
    assert_eq!(
        lab.journal.ingest(work(1), T, &d).await.unwrap(),
        Disposition::Applied
    );
    let mut newer = work(1);
    newer.outer = [9; 32];
    newer.packet = [9; 16];
    newer.hash = [9; 32];
    // Nothing was delivered (the first copy dropped and zeroed the inner
    // time), so this is ordinary work, not recovery.
    assert_eq!(
        lab.journal.ingest(newer, T + 10, &d).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(d.calls(), 2);
}

#[tokio::test]
async fn two_drops_do_not_suppress_a_third_copy_within_the_window() {
    let lab = Lab::new();
    let d = Counter::new();
    // Calls 1-2 drop, call 3 delivers.
    d.dropped.store(2, Ordering::SeqCst);
    assert_eq!(
        lab.journal.ingest(work(1), T, &d).await.unwrap(),
        Disposition::Applied
    );
    // A second relay's copy drops too. Nothing was delivered, so this is
    // ordinary work again (not recovery), and its drop zeroes the inner
    // time again instead of starting a 60 s repeat window.
    assert_eq!(
        lab.journal.ingest(work(2), T + 2, &d).await.unwrap(),
        Disposition::Applied
    );
    // Within 60 s of both drops a copy that has a route is delivered, not
    // refused as a repeat.
    assert_eq!(
        lab.journal.ingest(work(3), T + 4, &d).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(d.calls(), 3);
}

#[tokio::test]
async fn a_failed_dispatch_of_the_copy_after_a_drop_is_counted_and_recoverable() {
    let lab = Lab::new();
    let d = Counter::new();
    d.dropped.store(1, Ordering::SeqCst);
    assert_eq!(
        lab.journal.ingest(work(1), T, &d).await.unwrap(),
        Disposition::Applied
    );
    d.fail.store(2, Ordering::SeqCst);
    let mut newer = work(1);
    newer.outer = [9; 32];
    newer.packet = [9; 16];
    newer.hash = [9; 32];
    assert!(lab.journal.ingest(newer, T + 10, &d).await.is_err());
    assert_eq!(
        lab.journal
            .failure_count(&digest(&(work(1).source, work(1).message)).unwrap()),
        1
    );
    assert!(lab.journal.retry_soon());
    // The entry is still pending: recovery delivers it (call 3).
    assert!(lab.journal.recover(&d).await.is_ok());
    assert_eq!(d.calls(), 3);
    assert!(!lab.journal.retry_soon());
}

#[tokio::test]
async fn the_same_outer_after_a_drop_is_a_repeat() {
    let lab = Lab::new();
    let d = Counter::new();
    d.dropped.store(1, Ordering::SeqCst);
    assert_eq!(
        lab.journal.ingest(work(1), T, &d).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(
        lab.journal.ingest(work(1), T + 10, &d).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(d.calls(), 1);
}

#[tokio::test]
async fn a_drop_keeps_other_packets_and_the_inner_row() {
    let lab = Lab::new();
    let d = Counter::new();
    let p1 = work(1);
    assert_eq!(
        lab.journal.ingest(p1.clone(), T, &d).await.unwrap(),
        Disposition::Applied
    );
    let mut p2 = work(1);
    p2.outer = [2; 32];
    p2.packet = [2; 16];
    p2.hash = [2; 32];
    d.fail.store(2, Ordering::SeqCst);
    assert!(lab.journal.ingest(p2, T + 61, &d).await.is_err());
    // P2 is pending and its route is gone. A copy carrying P1 must not see an
    // inner row removed from under the packet P1 still points at; its outer id
    // was already delivered, so it is a repeat.
    d.dropped.store(3, Ordering::SeqCst);
    assert_eq!(
        lab.journal.ingest(p1, T + 62, &d).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(d.calls(), 3);
}

#[tokio::test]
async fn after_a_drop_a_conflict_then_a_good_copy_keeps_the_inner_row() {
    let lab = Lab::new();
    let d = Counter::new();
    let p1 = work(1);
    assert_eq!(
        lab.journal.ingest(p1.clone(), T, &d).await.unwrap(),
        Disposition::Applied
    );
    let mut p2 = work(1);
    p2.outer = [2; 32];
    p2.packet = [2; 16];
    p2.hash = [2; 32];
    d.fail.store(2, Ordering::SeqCst);
    assert!(lab.journal.ingest(p2.clone(), T + 61, &d).await.is_err());
    d.dropped.store(3, Ordering::SeqCst);
    let mut conflict = p2;
    conflict.outer = [3; 32];
    conflict.hash = [3; 32];
    assert_eq!(
        lab.journal.ingest(conflict, T + 62, &d).await.unwrap(),
        Disposition::Conflict
    );
    // The conflict recorded nothing, and the recovery copy's drop did not
    // reset the inner row (its message was delivered earlier): inside the
    // window from that recovery copy a good copy is a repeat, past it it
    // dispatches.
    let mut good = work(1);
    good.outer = [4; 32];
    good.packet = [4; 16];
    good.hash = [4; 32];
    assert_eq!(
        lab.journal.ingest(good.clone(), T + 63, &d).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(d.calls(), 3);
    let mut later = work(1);
    later.outer = [5; 32];
    later.packet = [5; 16];
    later.hash = [5; 32];
    assert_eq!(
        lab.journal.ingest(later, T + 122, &d).await.unwrap(),
        Disposition::Recovery
    );
    assert_eq!(d.calls(), 4);
}

#[tokio::test]
async fn a_new_copy_after_delivery_is_not_dispatched_again() {
    let lab = Lab::new();
    let d = Counter::new();
    d.fail.store(1, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &d).await.is_err());
    let mut newer = work(1);
    newer.outer = [9; 32];
    newer.sender = [8; 32];
    newer.packet = [8; 16];
    newer.hash = [8; 32];
    // Finishing the old copy delivers it (call 2): this copy is a repeat even
    // though it is more than 60 s old.
    assert_eq!(
        lab.journal.ingest(newer, T + 61, &d).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(d.calls(), 2);
}

#[tokio::test]
async fn a_failed_finish_keeps_and_tries_the_new_copy() {
    let lab = Lab::new();
    let d = Counter::new();
    d.fail.store(2, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &d).await.is_err());
    let mut newer = work(1);
    newer.outer = [9; 32];
    newer.sender = [8; 32];
    newer.packet = [8; 16];
    newer.hash = [8; 32];
    // The old copy fails its finish, so the new copy is kept as an alternate
    // and tried in the same pass: it delivers, and the entry is finished.
    assert_eq!(
        lab.journal.ingest(newer.clone(), T + 10, &d).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(d.calls(), 3);
    assert_eq!(
        lab.journal
            .failure_count(&digest(&(newer.source, newer.message)).unwrap()),
        0
    );
    // Delivered at most once: reading the same copy again is a repeat.
    assert_eq!(
        lab.journal.ingest(newer, T + 10, &d).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(d.calls(), 3);
}

#[tokio::test]
async fn the_same_pass_attempt_asks_first_and_does_not_redispatch_a_done_copy() {
    // The old copy's second dispatch records it done at the endpoint and
    // then fails (the interrupted-pass shape): finishing the old work
    // errors, the new copy is held, and the same-pass attempt must ask
    // `completed` first, find the done copy, and end the entry without
    // dispatching the new copy.
    struct DoneOnSecondFail {
        done: std::sync::Mutex<std::collections::BTreeSet<[u8; 32]>>,
        old_calls: AtomicUsize,
        new_calls: AtomicUsize,
    }
    impl IngressDispatcher for DoneOnSecondFail {
        async fn completed(&self, p: &Pending) -> Result<bool> {
            Ok(self.done.lock().unwrap().contains(&p.work.outer))
        }
        async fn dispatch(&self, p: &Pending) -> Result<Delivery> {
            if p.work.outer == copy_b().outer {
                self.new_calls.fetch_add(1, Ordering::SeqCst);
                bail!("the new copy must not be dispatched");
            }
            let call = self.old_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call >= 2 {
                self.done.lock().unwrap().insert(p.work.outer);
            }
            bail!("stale outer")
        }
    }
    let lab = Lab::new();
    let d = DoneOnSecondFail {
        done: Default::default(),
        old_calls: AtomicUsize::new(0),
        new_calls: AtomicUsize::new(0),
    };
    assert!(lab.journal.ingest(work(1), T, &d).await.is_err());
    assert_eq!(
        lab.journal.ingest(copy_b(), T, &d).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(d.old_calls.load(Ordering::SeqCst), 2);
    assert_eq!(d.new_calls.load(Ordering::SeqCst), 0);
    // The entry ended in that same pass: recovery dispatches nothing.
    lab.journal.recover(&d).await.unwrap();
    assert_eq!(d.old_calls.load(Ordering::SeqCst), 2);
    assert_eq!(d.new_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_repeated_failing_event_does_not_fail_the_read_and_others_arrive() {
    let lab = Lab::new();
    let d = Counter::new();
    d.fail.store(usize::MAX, Ordering::SeqCst);
    // The first dispatch of newly taken work may still fail.
    assert!(lab.journal.ingest(work(1), T, &d).await.is_err());
    // Reading the same event again finishes old work; its failure is held.
    assert_eq!(
        lab.journal.ingest(work(1), T, &d).await.unwrap(),
        Disposition::Held
    );
    // Another message still arrives.
    let mut other = work(2);
    other.message = [2; 16];
    other.packet = [2; 16];
    other.hash = [2; 32];
    assert_eq!(
        lab.journal.ingest(other, T, &lab).await.unwrap(),
        Disposition::Applied
    );
    // The first entry is still pending and does not end the read.
    assert_eq!(
        lab.journal.ingest(work(1), T, &d).await.unwrap(),
        Disposition::Held
    );
}

#[tokio::test]
async fn a_held_copy_is_dispatched_by_recover_after_the_old_copy_drops() {
    let lab = Lab::new();
    let fail_all = Counter::new();
    fail_all.fail.store(usize::MAX, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &fail_all).await.is_err());
    assert_eq!(
        lab.journal.ingest(copy_b(), T, &fail_all).await.unwrap(),
        Disposition::Held
    );
    // The old key's route is gone (A drops); the kept copy under the new key
    // is dispatched by recovery and delivered exactly once.
    let r = Router::new([0; 32], work(1).outer);
    lab.journal.recover(&r).await.unwrap();
    assert_eq!(r.calls(&work(1).outer), 1);
    assert_eq!(r.calls(&copy_b().outer), 1);
    assert!(r.delivered(&copy_b().outer));
    lab.journal.recover(&r).await.unwrap();
    assert_eq!(r.calls(&copy_b().outer), 1);
}

#[tokio::test]
async fn held_alternates_survive_reopening_the_journal() {
    let lab = Lab::new();
    let fail_all = Counter::new();
    fail_all.fail.store(usize::MAX, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &fail_all).await.is_err());
    assert_eq!(
        lab.journal.ingest(copy_b(), T, &fail_all).await.unwrap(),
        Disposition::Held
    );
    // A new journal handle over the same store (a restart): the alternate is
    // still on disk and is dispatched after A drops.
    let reopened = WorkJournal::new(lab.store.clone());
    let r = Router::new([0; 32], work(1).outer);
    reopened.recover(&r).await.unwrap();
    assert_eq!(r.calls(&copy_b().outer), 1);
    assert!(r.delivered(&copy_b().outer));
}

#[tokio::test]
async fn a_good_copy_is_not_hidden_by_a_failing_copy_from_the_same_sender() {
    let lab = Lab::new();
    let r = Router::new(work(1).outer, [0; 32]);
    assert!(lab.journal.ingest(work(1), T, &r).await.is_err());
    // Same sender key, another packet of the same message: A fails for ever,
    // B is good and is delivered in the same pass that holds it.
    let mut b = work(2);
    b.packet = [2; 16];
    b.hash = [2; 32];
    assert_eq!(
        lab.journal.ingest(b.clone(), T, &r).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(r.calls(&b.outer), 1);
    assert!(r.delivered(&b.outer));
    lab.journal.recover(&r).await.unwrap();
    assert_eq!(r.calls(&b.outer), 1, "delivered at most once");
}

#[tokio::test]
async fn alternates_are_not_dispatched_once_a_copy_is_delivered() {
    let lab = Lab::new();
    let fail_all = Counter::new();
    fail_all.fail.store(usize::MAX, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &fail_all).await.is_err());
    let b = copy_b();
    assert_eq!(
        lab.journal.ingest(b.clone(), T, &fail_all).await.unwrap(),
        Disposition::Held
    );
    let mut c = work(8);
    c.sender = [9; 32];
    c.packet = [9; 16];
    c.hash = [9; 32];
    assert_eq!(
        lab.journal.ingest(c.clone(), T, &fail_all).await.unwrap(),
        Disposition::Held
    );
    let r = Router::new([0; 32], [0; 32]);
    lab.journal.recover(&r).await.unwrap();
    assert_eq!(r.calls(&work(1).outer), 1);
    assert_eq!(r.calls(&b.outer), 0, "alternates finish as repeats");
    assert_eq!(r.calls(&c.outer), 0);
    // Their indices were recorded: a later read is a repeat, not a dispatch,
    // even once the 60 s window has passed.
    assert_eq!(
        lab.journal.ingest(b.clone(), T + 61, &r).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(
        lab.journal.ingest(c.clone(), T + 61, &r).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(r.calls(&b.outer), 0);
    assert_eq!(r.calls(&c.outer), 0);
}

#[tokio::test]
async fn a_fifth_copy_replaces_the_oldest_alternate_and_delivers_once() {
    let alt = |outer: u8, sender: u8, packet: u8, hash: u8| {
        let mut w = work(outer);
        w.sender = [sender; 32];
        w.packet = [packet; 16];
        w.hash = [hash; 32];
        w
    };
    let (b, c, d, e) = (
        alt(9, 8, 8, 8),
        alt(8, 9, 9, 9),
        alt(7, 10, 10, 10),
        alt(6, 11, 11, 11),
    );
    // Seed the pending work plus three alternates, then a fifth copy, all
    // failing: the fifth is accepted without error (the reader's checkpoint
    // moves on), replacing the oldest alternate.
    async fn seeded(lab: &Lab, kept: [&VerifiedWork; 3], fifth: &VerifiedWork) {
        let fail_all = Counter::new();
        fail_all.fail.store(usize::MAX, Ordering::SeqCst);
        assert!(lab.journal.ingest(work(1), T, &fail_all).await.is_err());
        for copy in kept {
            assert_eq!(
                lab.journal
                    .ingest(copy.clone(), T, &fail_all)
                    .await
                    .unwrap(),
                Disposition::Held
            );
        }
        assert_eq!(
            lab.journal
                .ingest(fifth.clone(), T, &fail_all)
                .await
                .unwrap(),
            Disposition::Held
        );
    }
    // The oldest alternate (B) is the one replaced: with A dropped, C is the
    // first kept copy tried and delivered; B is never dispatched.
    let lab = Lab::new();
    seeded(&lab, [&b, &c, &d], &e).await;
    let r = Router::new([0; 32], work(1).outer);
    lab.journal.recover(&r).await.unwrap();
    assert_eq!(r.calls(&work(1).outer), 1);
    assert_eq!(r.calls(&b.outer), 0, "the replaced oldest alternate");
    assert_eq!(r.calls(&c.outer), 1);
    assert!(r.delivered(&c.outer));
    assert_eq!(r.calls(&e.outer), 0);
    // When the fifth copy is the good one, it is delivered exactly once and
    // the entry ends.
    struct OnlyFifth {
        calls: AtomicUsize,
    }
    impl IngressDispatcher for OnlyFifth {
        async fn completed(&self, _: &Pending) -> Result<bool> {
            Ok(false)
        }
        async fn dispatch(&self, p: &Pending) -> Result<Delivery> {
            if p.work.outer == [6; 32] {
                self.calls.fetch_add(1, Ordering::SeqCst);
                return Ok(Delivery::Delivered);
            }
            bail!("stale outer");
        }
    }
    let lab = Lab::new();
    seeded(&lab, [&b, &c, &d], &e).await;
    let only = OnlyFifth {
        calls: AtomicUsize::new(0),
    };
    lab.journal.recover(&only).await.unwrap();
    assert_eq!(only.calls.load(Ordering::SeqCst), 1);
    lab.journal.recover(&only).await.unwrap();
    assert_eq!(
        only.calls.load(Ordering::SeqCst),
        1,
        "delivered at most once"
    );
}

#[tokio::test]
async fn a_dropped_recovery_copy_does_not_reopen_the_repeat_window() {
    let lab = Lab::new();
    let d = Counter::new();
    assert_eq!(
        lab.journal.ingest(work(1), T, &d).await.unwrap(),
        Disposition::Applied
    );
    // A recovery copy (the message was delivered earlier) whose route is gone.
    let mut recovery = work(2);
    recovery.packet = [2; 16];
    recovery.hash = [2; 32];
    d.dropped.store(2, Ordering::SeqCst);
    assert_eq!(
        lab.journal.ingest(recovery, T + 61, &d).await.unwrap(),
        Disposition::Recovery
    );
    assert_eq!(d.calls(), 2);
    // The inner time was not reset to 0: inside the window from the
    // recovery copy another copy is still a repeat, not a new dispatch.
    let mut again = work(3);
    again.packet = [3; 16];
    again.hash = [3; 32];
    assert_eq!(
        lab.journal.ingest(again, T + 62, &d).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(d.calls(), 2);
}

#[tokio::test]
async fn an_interrupted_alternate_ends_the_entry_without_redispatching_the_pending_work() {
    struct CancelOnB {
        done: std::sync::Mutex<std::collections::BTreeSet<[u8; 32]>>,
    }
    impl IngressDispatcher for CancelOnB {
        async fn completed(&self, p: &Pending) -> Result<bool> {
            Ok(self.done.lock().unwrap().contains(&p.work.outer))
        }
        async fn dispatch(&self, p: &Pending) -> Result<Delivery> {
            if p.work.outer == work(1).outer {
                bail!("stale");
            }
            // The endpoint stores B as done, then the task is cancelled
            // before the journal finishes the entry.
            self.done.lock().unwrap().insert(p.work.outer);
            std::future::pending::<()>().await;
            unreachable!()
        }
    }
    let lab = Lab::new();
    let fail_all = Counter::new();
    fail_all.fail.store(usize::MAX, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &fail_all).await.is_err());
    assert_eq!(
        lab.journal.ingest(copy_b(), T, &fail_all).await.unwrap(),
        Disposition::Held
    );
    let cancel = Arc::new(CancelOnB {
        done: Default::default(),
    });
    let journal = lab.journal.clone();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { journal.recover(&*cancel).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !cancel.done.lock().unwrap().contains(&copy_b().outer) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.is_err());
    // Recovery asks about every copy first: B is already done at the
    // endpoint, so the entry ends without dispatching A again.
    let r = Router::new([0; 32], [0; 32]);
    r.done.lock().unwrap().insert(copy_b().outer);
    lab.journal.recover(&r).await.unwrap();
    assert_eq!(r.calls(&work(1).outer), 0);
    lab.journal.recover(&r).await.unwrap();
    assert_eq!(r.calls(&work(1).outer), 0);
}

#[tokio::test]
async fn a_replaced_alternate_is_not_a_repeat_when_its_copy_returns_after_a_drop() {
    struct DropAll;
    impl IngressDispatcher for DropAll {
        async fn completed(&self, _: &Pending) -> Result<bool> {
            Ok(false)
        }
        async fn dispatch(&self, _: &Pending) -> Result<Delivery> {
            Ok(Delivery::Dropped)
        }
    }
    let lab = Lab::new();
    let fail_all = Counter::new();
    fail_all.fail.store(usize::MAX, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &fail_all).await.is_err());
    let alt = |outer: u8, sender: u8, packet: u8, hash: u8| {
        let mut w = work(outer);
        w.sender = [sender; 32];
        w.packet = [packet; 16];
        w.hash = [hash; 32];
        w
    };
    let (b, c, d, e) = (
        alt(9, 8, 8, 8),
        alt(8, 9, 9, 9),
        alt(7, 10, 10, 10),
        alt(6, 11, 11, 11),
    );
    for kept in [&b, &c, &d, &e] {
        assert_eq!(
            lab.journal
                .ingest(kept.clone(), T, &fail_all)
                .await
                .unwrap(),
            Disposition::Held
        );
    }
    // Every kept copy drops: nothing was delivered. The replaced copy B
    // must not be called a repeat when it comes again (its packets row
    // stays for the Conflict check; C's outer row, never replaced, stays).
    lab.journal.recover(&DropAll).await.unwrap();
    let r = Router::new([0; 32], [0; 32]);
    // Nothing was delivered (every copy dropped, inner time zeroed), so B
    // is ordinary work again, not receipt-only recovery.
    assert_eq!(
        lab.journal.ingest(b.clone(), T, &r).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(r.calls(&b.outer), 1);
    assert!(r.delivered(&b.outer));
    assert_eq!(
        lab.journal.ingest(c.clone(), T, &r).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(r.calls(&c.outer), 0);
}

#[tokio::test]
async fn an_already_delivered_copy_is_not_kept_on_a_recovery_entry() {
    let lab = Lab::new();
    let first = Router::new([0; 32], [0; 32]);
    assert_eq!(
        lab.journal.ingest(work(1), T, &first).await.unwrap(),
        Disposition::Applied
    );
    let mut recovery = work(2);
    recovery.packet = [2; 16];
    recovery.hash = [2; 32];
    let failing = Router::new(recovery.outer, [0; 32]);
    assert!(
        lab.journal
            .ingest(recovery.clone(), T + 61, &failing)
            .await
            .is_err()
    );
    // The old copy's outer id is already indexed from its delivery and it
    // is not part of this entry: it is a repeat, kept nowhere.
    assert_eq!(
        lab.journal.ingest(work(1), T + 62, &failing).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(failing.calls(&work(1).outer), 0);
    let r = Router::new([0; 32], [0; 32]);
    lab.journal.recover(&r).await.unwrap();
    assert_eq!(r.calls(&recovery.outer), 1);
    assert!(r.delivered(&recovery.outer));
    assert_eq!(r.calls(&work(1).outer), 0);
}

#[tokio::test]
async fn a_conflicting_copy_arriving_while_work_is_pending_is_a_conflict() {
    let lab = Lab::new();
    let fail_all = Counter::new();
    fail_all.fail.store(usize::MAX, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &fail_all).await.is_err());
    // Same sender and packet label as the pending work, another hash: the
    // Conflict check through `hold` catches it.
    let mut conflict = work(1);
    conflict.outer = [9; 32];
    conflict.hash = [9; 32];
    assert_eq!(
        lab.journal.ingest(conflict, T, &fail_all).await.unwrap(),
        Disposition::Conflict
    );
    let r = Router::new([0; 32], [0; 32]);
    lab.journal.recover(&r).await.unwrap();
    assert_eq!(r.calls(&work(1).outer), 1);
    assert_eq!(r.calls(&[9; 32]), 0);
}

#[tokio::test]
async fn the_record_limit_inside_hold_errors_and_loses_nothing() {
    let lab = Lab::new();
    // Five records: the pending work's three indices plus its entry fit,
    // keeping one more copy (two indices plus the alternate) does not.
    let limited = WorkJournal::new(lab.store.limited(32 * 1024 * 1024, 5));
    let fail_all = Counter::new();
    fail_all.fail.store(usize::MAX, Ordering::SeqCst);
    assert!(limited.ingest(work(1), T, &fail_all).await.is_err());
    assert!(limited.ingest(copy_b(), T, &fail_all).await.is_err());
    // Nothing was kept: recovery on an unlimited handle delivers only the
    // pending work, and B is delivered when read again past the window.
    let r = Router::new([0; 32], [0; 32]);
    lab.journal.recover(&r).await.unwrap();
    assert_eq!(r.calls(&work(1).outer), 1);
    assert_eq!(r.calls(&copy_b().outer), 0);
    assert_eq!(
        lab.journal.ingest(copy_b(), T + 61, &r).await.unwrap(),
        Disposition::Recovery
    );
    assert_eq!(r.calls(&copy_b().outer), 1);
    assert!(r.delivered(&copy_b().outer));
}

#[tokio::test]
async fn a_conflicting_copy_is_still_a_conflict() {
    let lab = Lab::new();
    let d = Counter::new();
    d.fail.store(1, Ordering::SeqCst);
    assert!(lab.journal.ingest(work(1), T, &d).await.is_err());
    let mut conflict = work(1);
    conflict.outer = [9; 32];
    conflict.hash = [9; 32];
    d.fail.store(0, Ordering::SeqCst);
    assert_eq!(
        lab.journal.ingest(conflict, T + 61, &d).await.unwrap(),
        Disposition::Conflict
    );
    assert_eq!(d.calls(), 2);
}

#[tokio::test]
async fn a_poisoned_entry_does_not_block_recovery_forever() {
    struct Selective {
        poison: [u8; 32],
        poison_calls: AtomicUsize,
        good_calls: AtomicUsize,
    }
    impl IngressDispatcher for Selective {
        async fn completed(&self, _: &Pending) -> Result<bool> {
            Ok(false)
        }
        async fn dispatch(&self, p: &Pending) -> Result<Delivery> {
            if p.work.outer == self.poison {
                self.poison_calls.fetch_add(1, Ordering::SeqCst);
                bail!("poisoned work")
            }
            self.good_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Delivery::Delivered)
        }
    }
    let lab = Lab::new();
    let mut poison = work(2);
    poison.message = [2; 16];
    poison.packet = [2; 16];
    poison.hash = [2; 32];
    let mut good = work(3);
    good.message = [3; 16];
    good.packet = [3; 16];
    good.hash = [3; 32];
    let failing = Counter::new();
    failing.fail.store(usize::MAX, Ordering::SeqCst);
    // Seed the pending entries through another journal handle, so their first
    // dispatch failures do not preload the counts this test watches.
    let seed = WorkJournal::new(lab.store.clone());
    assert!(seed.ingest(poison.clone(), T, &failing).await.is_err());
    assert!(seed.ingest(good, T, &failing).await.is_err());
    let d = Selective {
        poison: poison.outer,
        poison_calls: AtomicUsize::new(0),
        good_calls: AtomicUsize::new(0),
    };
    for pass in 1..=5 {
        // An entry failure never fails recovery now.
        assert!(lab.journal.recover(&d).await.is_ok(), "pass {pass}");
        assert_eq!(
            lab.journal.retry_soon(),
            pass < 5,
            "short interval after pass {pass}"
        );
        // A new endpoint generation builds a new journal and starts clean.
        assert!(!WorkJournal::new(lab.store.clone()).retry_soon());
    }
    assert_eq!(d.good_calls.load(Ordering::SeqCst), 1);
    assert_eq!(d.poison_calls.load(Ordering::SeqCst), 5);
    // The poisoned entry is still pending and tried on every later pass.
    assert!(lab.journal.recover(&d).await.is_ok());
    assert_eq!(d.poison_calls.load(Ordering::SeqCst), 6);
    assert_eq!(d.good_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_cancelled_first_reader_lets_an_already_waiting_second_go_on() {
    let lab = Lab::new();
    let gate = Arc::new(Gate::new());
    let first = tokio::spawn({
        let (journal, gate) = (lab.journal.clone(), gate.clone());
        async move { journal.ingest(work(1), T, &*gate).await }
    });
    gate.entered().await;
    let second = tokio::spawn({
        let (journal, gate) = (lab.journal.clone(), gate.clone());
        async move { journal.ingest(work(1), T, &*gate).await }
    });
    one_waiter(&lab).await;
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    gate.entered().await;
    gate.release(1);
    assert_eq!(second.await.unwrap().unwrap(), Disposition::Repeated);
    assert_eq!(gate.calls.load(Ordering::SeqCst), 2);
    assert_eq!(lab.store.claims_len(), 0);
}

#[tokio::test]
async fn a_cancelled_waiter_leaves_no_claim_entry() {
    let lab = Lab::new();
    let gate = Arc::new(Gate::new());
    let first = tokio::spawn({
        let (journal, gate) = (lab.journal.clone(), gate.clone());
        async move { journal.ingest(work(1), T, &*gate).await }
    });
    gate.entered().await;
    let second = tokio::spawn({
        let (journal, gate) = (lab.journal.clone(), gate.clone());
        async move { journal.ingest(work(1), T, &*gate).await }
    });
    one_waiter(&lab).await;
    second.abort();
    assert!(second.await.unwrap_err().is_cancelled());
    gate.release(1);
    assert_eq!(first.await.unwrap().unwrap(), Disposition::Applied);
    assert_eq!(lab.store.claim_waiters(), 0);
    assert_eq!(lab.store.claims_len(), 0);
}

#[tokio::test(start_paused = true)]
async fn waiting_for_a_claim_is_bounded() {
    let lab = Lab::new();
    let gate = Arc::new(Gate::new());
    let first = tokio::spawn({
        let (journal, gate) = (lab.journal.clone(), gate.clone());
        async move { journal.ingest(work(1), T, &*gate).await }
    });
    gate.entered().await;
    let second = tokio::spawn({
        let (journal, gate) = (lab.journal.clone(), gate.clone());
        async move { journal.ingest(work(1), T, &*gate).await }
    });
    tokio::task::yield_now().await;
    assert_eq!(lab.store.claim_waiters(), 1);
    tokio::time::advance(CLAIM_WAIT).await;
    assert_eq!(
        second.await.unwrap().unwrap_err().to_string(),
        "work in progress"
    );
    assert_eq!(lab.store.claim_waiters(), 0);
    // A claim timeout is not a failure of the entry.
    assert_eq!(
        lab.journal
            .failure_count(&digest(&(work(1).source, work(1).message)).unwrap()),
        0
    );
    gate.release(1);
    assert_eq!(first.await.unwrap().unwrap(), Disposition::Applied);
    assert_eq!(lab.store.claims_len(), 0);
}

#[tokio::test]
async fn policy_rebinding_and_tor() {
    let approved = |s: &str| ApprovedRelay::new(s, &[s.into()], "home".into(), None);
    for url in [
        "ws://x.example/",
        "wss://EX.example/",
        "wss://x.example",
        "wss://x.example:443/",
        "wss://x.example:01/",
        "wss://x.example/?token",
        "wss://a@b.example/",
        "wss://a.example/%61",
        "wss://a.example/../",
        "wss://127.1/",
        "wss://0x7f000001/",
        "wss://localhost/",
        "wss://host.local/",
        "wss://[::ffff:8.8.8.8]/",
        "wss://[fc00::1]/",
        "wss://169.254.169.254/",
        "wss://100.100.100.200/",
        "wss://192.168.1.1/",
        "wss://224.0.0.1/",
    ] {
        assert!(approved(url).is_err(), "{url}");
    }
    let relay = approved("wss://relay.example:7443/chat").unwrap();
    let public = "8.8.8.8".parse().unwrap();
    let private = "10.0.0.1".parse().unwrap();
    assert!(relay.validate(&[public]).is_ok());
    assert!(relay.validate(&[public, private]).is_err());
    let url = "wss://relay.example:7443/chat";
    for network in ["home", "away"] {
        let r = ApprovedRelay::new(
            url,
            &[url.into()],
            network.into(),
            Some(LocalRelayException {
                host: "relay.example".into(),
                port: 7443,
                ip: private,
                network_id: "home".into(),
            }),
        )
        .unwrap();
        assert_eq!(r.validate(&[private]).is_ok(), network == "home");
        assert!(r.validate(&[private, public]).is_err());
    }
    assert!(
        TorRequiredConnector
            .connect(&relay, [7; 32], Lab::new().pool.token())
            .await
            .is_err()
    );
    let policy = RelaySelectionPolicy {
        custom_only: true,
        defaults: ["default".into()].into(),
        custom: ["mine".into()].into(),
    };
    assert_eq!(
        policy.select(&["default".into(), "mine".into(), "unknown".into()]),
        ["mine"]
    );
}
#[tokio::test]
async fn rotation_caps_and_stale_scan() {
    let lab = Lab::new();
    let mut old = lab.scan(T).await;
    let fresh = lab.scan(T + 1).await;
    assert!(old.page_done(&lab.store, 0, 256, false).await.is_err());
    assert_eq!(fresh.checkpoint, None);
    let mut s = Scan::begin(
        &lab.store,
        Partition {
            relay: "relay".into(),
            keys: (0..65).map(|i| [i; 32]).collect(),
            mode: ConnectorMode::Direct,
            generation: 1,
            key_mode: "pair".into(),
        },
        lab.pool.token(),
        T,
        true,
        false,
        512,
    )
    .await
    .unwrap();
    assert!(s.pending.len() > 3);
    for p in &s.pending {
        assert!(p.req("1", Some(256), 512).unwrap().len() <= 512)
    }
    let n = s.pending.len();
    s.refused(&lab.store).await.unwrap();
    assert_eq!(s.pending.len(), n + 1);
}
#[test]
fn independent_backoff() {
    let mut s = Schedule::new(["a".into(), "b".into()], 3, T + 100000);
    let mut now = T;
    for delay in [30, 120, 600, 1800, 7200, 21600, 21600] {
        s.begin("a", "a".into(), 3, now, true).unwrap();
        s.result("a", "a", 3, now, Outcome::Transient { retry_after: 0 }, 0);
        now += delay;
        assert_eq!(s.due(now - 1), ["b"]);
        assert_eq!(s.due(now), ["a", "b"]);
    }
    s.begin("a", "a".into(), 3, now, true).unwrap();
    s.result("a", "a", 3, now, Outcome::Permanent, 0);
    s.begin("b", "b".into(), 3, now, true).unwrap();
    s.timeouts(now + 15, 0);
    assert!(s.due(now + 44).is_empty());
    assert_eq!(s.due(now + 45), ["b"]);
}

#[tokio::test]
async fn missing_eose_deadline() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    let (mut s, mut p) = pair(&lab).await;
    let (res, _) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
        live(&mut p).await;
        read(&mut p).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::time::resume();
    });
    assert!(res.is_err());
    assert_eq!(s.state(), State::Backoff);
    assert_eq!(lab.scan(T + 10).await.checkpoint, None);
}
#[tokio::test]
async fn reset_cancels_open_sockets_and_stale_callbacks() {
    let mut pool = relay_pool::RelayPool::new(ConnectorMode::Direct, 7, "lab".into());
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r = || ApprovedRelay::lab(l.local_addr().unwrap().port());
    let token = pool.token();
    for i in 0..4 {
        pool.start(r(), [i; 32], |socket, _| async move {
            let _socket = socket;
            std::future::pending().await
        })
        .unwrap();
    }
    assert!(pool.start(r(), [4; 32], |_, _| async { Ok(()) }).is_err());
    let mut peer = tokio_tungstenite::accept_async(l.accept().await.unwrap().0)
        .await
        .unwrap();
    pool.reset(ConnectorMode::TorRequired, 8, "lab".into())
        .await;
    assert!(!token.current());
    assert!(pool.token().current());
    assert!(!matches!(peer.next().await, Some(Ok(Message::Text(_)))));
    assert!(pool.start(r(), [0; 32], |_, _| async { Ok(()) }).is_err());
}
#[tokio::test]
async fn storage_stall_does_not_block_runtime() {
    let lab = Lab::new();
    let store = lab.store.clone();
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let write = tokio::spawn(async move {
        store
            .update("slow".into(), move |_: &mut u64| {
                started.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5))?;
                Ok(())
            })
            .await
    });
    ready.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(10), lab.scan(T))
            .await
            .is_err()
    );
    release.send(()).unwrap();
    write.await.unwrap().unwrap();
    assert_eq!(lab.scan(T).await.checkpoint, None);
}

#[test]
fn command_budget() {
    let mut e = event(T);
    e["content"] = json!("a".repeat(27396));
    e["pubkey"] = json!("1".repeat(64));
    e["sig"] = json!("2".repeat(128));
    e["id"] = json!("3".repeat(64));
    let mut limits = PublishLimits {
        command: Some(32768),
        content: Some(28672),
    };
    assert!(limits.qualifies());
    let size = limits.command(&e).unwrap().len();
    println!("synthetic maximum EVENT command {size} bytes");
    limits.command = Some(size - 1);
    assert!(limits.command(&e).is_err());
    limits.command = Some(size);
    limits.content = Some(27395);
    assert!(limits.command(&e).is_err());
}

#[tokio::test]
async fn live_rejection_and_final_disconnect_leave_checkpoint_cold() {
    for stage in 0..4 {
        let lab = Lab::new();
        let mut scan = lab.scan(T).await;
        let (mut s, mut p) = pair(&lab).await;
        let (result, _) = tokio::join!(lab.run(&mut s, &mut scan, 256), async move {
            let l = read(&mut p).await;
            if stage != 0 {
                send(&mut p, json!(["EOSE", l[1]])).await;
                let h = read(&mut p).await;
                if stage >= 2 {
                    send(&mut p, json!(["EOSE", h[1]])).await;
                }
                if stage == 3 {
                    return;
                }
            }
            send(&mut p, json!(["CLOSED", l[1], "blocked:"])).await;
        });
        assert!(result.is_err());
        assert_eq!(lab.scan(T + 1).await.checkpoint, None);
    }
}
#[tokio::test]
async fn live_auth_precedes_history_and_disconnect_leaves_live() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    let (mut s, mut p) = pair(&lab).await;
    let (result, _) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
        let l = read(&mut p).await;
        send(&mut p, json!(["CLOSED", l[1], "auth-required:"])).await;
        send(&mut p, json!(["AUTH", "nonce"])).await;
        let signed = read(&mut p).await;
        assert_eq!(signed[1]["pubkey"], hex::encode([7; 32]));
        assert_eq!(
            signed[1]["tags"][0][1],
            format!("ws://{}/", p.get_ref().local_addr().unwrap())
        );
        send(&mut p, json!(["OK", "auth", true, ""])).await;
        assert_eq!(live(&mut p).await, l);
        let h = read(&mut p).await;
        send(&mut p, json!(["EOSE", h[1]])).await;
        barrier(&mut p).await;
    });
    result.unwrap();
    assert_eq!(s.state(), State::Live);
    drop(p);
    assert!(s.listen(&lab, &lab.input()).await.is_err());
    assert_eq!(s.state(), State::Backoff);
}
#[tokio::test]
async fn rejected_page_and_silent_lower_cap_still_split() {
    for cap in [None, Some(2)] {
        let lab = Lab::new();
        let mut scan = lab.scan(T).await;
        let (mut s, mut p) = pair(&lab).await;
        let input = lab.input();
        let (result, _) = tokio::join!(
            s.catch_up(
                &mut scan,
                &lab.store,
                Limits {
                    slots: 2,
                    bytes: 8192,
                    page: if cap.is_some() { 256 } else { 2 },
                    suspect_cap: cap
                },
                &lab,
                &input
            ),
            async {
                live(&mut p).await;
                let h = read(&mut p).await;
                let mut malformed = event(T);
                malformed["tags"] = json!([["p", hex::encode([7; 32])], ["extra"]]);
                for _ in 0..2 {
                    send(&mut p, json!(["EVENT", h[1], malformed])).await;
                }
                send(&mut p, json!(["EOSE", h[1]])).await;
                for i in 0..2 {
                    assert_eq!(read(&mut p).await[0], "CLOSE");
                    let page = read(&mut p).await;
                    assert_eq!(page[0], "REQ");
                    if i == 0 {
                        let t = page[2]["since"].as_u64().unwrap() + 1;
                        send(&mut p, json!(["EVENT", page[1], event(t)])).await;
                    }
                    send(&mut p, json!(["EOSE", page[1]])).await;
                }
                barrier(&mut p).await;
            }
        );
        result.unwrap();
        assert_eq!(lab.calls.load(Ordering::SeqCst), 1);
        assert_eq!(scan.checkpoint, Some(T));
    }
}
#[tokio::test]
async fn reset_invalidates_stalled_checkpoint_rename() {
    let mut lab = Lab::new();
    let mut scan = lab.scan(T).await;
    scan.page_done(&lab.store, 0, 256, false).await.unwrap();
    let mut store = lab.store.clone();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let entered = std::sync::Mutex::new(Some(entered));
    let (go, wait) = std::sync::mpsc::channel();
    let wait = std::sync::Mutex::new(wait);
    store.before_rename = Some(std::sync::Arc::new(move || {
        entered.lock().unwrap().take().unwrap().send(()).unwrap();
        wait.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
    }));
    let task = tokio::spawn(async move { scan.commit(&store).await });
    ready.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    lab.pool
        .reset(ConnectorMode::TorRequired, 2, "lab".into())
        .await;
    go.send(()).unwrap();
    // Inspect the original partition through a fresh pool after the worker drains.
    lab.pool = relay_pool::RelayPool::new(ConnectorMode::Direct, 1, "lab".into());
    assert_eq!(lab.scan(T + 1).await.checkpoint, None);
}
#[tokio::test]
async fn terminal_wins_against_stale_snapshots() {
    let lab = Lab::new();
    for delivered in [false, true] {
        let item = [u8::from(delivered); 16];
        let mut s = Schedule::new(["a".into()], 1, T + 100000);
        s.persist(&lab.store, item).await.unwrap();
        let mut stale = s.clone();
        if delivered {
            s.authenticated_receipt()
        } else {
            s.cancel()
        }
        s.persist(&lab.store, item).await.unwrap();
        let mut copy = stale.clone();
        let (a, b) = tokio::join!(
            stale.persist(&lab.store, item),
            copy.persist(&lab.store, item)
        );
        assert!(a.is_err() && b.is_err());
        let mut restored = Schedule::restore(&lab.store, item).await.unwrap();
        restored.authenticated_receipt();
        assert_eq!(
            restored.status(T),
            if delivered {
                Status::Delivered
            } else {
                Status::Expired
            }
        );
        assert!(restored.due(T).is_empty());
    }
}
#[test]
fn independent_receipt_deadlines_coalesce_offline() {
    let mut s = Schedule::new(["a".into()], 1, T + 1_000_000);
    s.begin("a", "id".into(), 1, T, true).unwrap();
    s.result("a", "id", 1, T, Outcome::Accepted, 0);
    assert_eq!(s.probe(T + 1800), Some(Probe::Query));
    for t in [9000, 30600, 52200, 73800] {
        assert_eq!(s.probe(T + t - 1), None);
        assert_eq!(s.probe(T + t), Some(Probe::QueryAndRedeliver));
    }
    assert_eq!(s.probe(T + 800000), Some(Probe::QueryAndRedeliver));
    assert_eq!(s.probe(T + 800000), None);
    assert_eq!(s.probe(T + 821599), None);
    assert_eq!(s.probe(T + 821600), Some(Probe::QueryAndRedeliver));
}

#[tokio::test]
async fn scarce_turns_rotate_even_when_one_batch_splits() {
    let lab = Lab::new();
    let mut requests = vec![];
    for turn in 0..4 {
        let mut scan = Scan::begin(
            &lab.store,
            Partition {
                relay: "relay".into(),
                keys: (0..64).map(|x| [x; 32]).collect(),
                mode: ConnectorMode::Direct,
                generation: 1,
                key_mode: "pair".into(),
            },
            lab.pool.token(),
            T + turn,
            true,
            false,
            8192,
        )
        .await
        .unwrap();
        let (mut s, mut p) = pair(&lab).await;
        let (res, ()) = tokio::join!(lab.run(&mut s, &mut scan, 1), async {
            let l = live(&mut p).await;
            assert_eq!(l[2]["#p"][0], hex::encode([(turn % 2 * 32) as u8; 32]));
            let h = read(&mut p).await;
            if turn == 0 {
                send(&mut p, json!(["EVENT",h[1],{"kind":1}])).await;
            }
            send(&mut p, json!(["EOSE", h[1]])).await;
            requests.push(h[2].clone());
            assert_eq!(read(&mut p).await[0], "CLOSE");
        });
        assert!(res.is_err());
        assert_eq!(s.state(), State::Degraded);
        assert_eq!(scan.checkpoint, None);
    }
    assert_eq!(requests[2]["since"], requests[0]["since"]);
    assert_eq!(requests[3]["until"], requests[0]["until"]);
    assert_eq!(
        requests[2]["until"].as_u64().unwrap() + 1,
        requests[3]["since"]
    );
    assert_ne!(requests[0]["#p"], requests[1]["#p"]);
}
#[tokio::test]
async fn auth_scope_and_policy_lifecycle() {
    struct Wrong(bool);
    impl NostrSigner for Wrong {
        fn pubkey(&self) -> [u8; 32] {
            if self.0 { [7; 32] } else { [9; 32] }
        }
        async fn sign(&self, mut v: Value) -> Result<Value> {
            assert!(self.0);
            v["pubkey"] = json!(hex::encode([9; 32]));
            v["id"] = json!("wrong");
            Ok(v)
        }
    }
    let lab = Lab::new();
    let input = lab.input();
    for mismatch in [false, true] {
        let (mut s, mut p) = pair(&lab).await;
        let signer = Wrong(mismatch);
        let (r, ()) = tokio::join!(s.publish(event(T), &signer, &input), async {
            read(&mut p).await;
            send(&mut p, json!(["AUTH", "c"])).await;
            assert!(!matches!(p.next().await, Some(Ok(Message::Text(_)))));
        });
        assert!(r.is_err());
        assert_eq!(s.state(), State::Backoff);
    }
    let (mut s, mut p) = pair(&lab).await;
    let (r, ()) = tokio::join!(s.publish(event(T), &lab, &input), async {
        read(&mut p).await;
        send(&mut p, json!(["AUTH", "c"])).await;
        read(&mut p).await;
        send(&mut p, json!(["OK", "auth", false, "blocked:"])).await;
    });
    assert!(r.is_err());
    assert_eq!(s.state(), State::NeedsExchange);
    let (c, mut peer) = connection(&lab).await;
    s.reconnect(c);
    assert_eq!(s.state(), State::Connecting);
    let (r, ()) = tokio::join!(s.publish(event(T), &lab, &input), async {
        read(&mut peer).await;
        send(&mut peer, json!(["OK", "wrap", true, ""])).await;
    });
    assert_eq!(r.unwrap(), Reply::Accepted);
    s.pause();
    assert_eq!(s.state(), State::Paused);
    assert!(s.listen(&lab, &input).await.is_err());
    s.off();
    assert_eq!(s.state(), State::Off);
    assert!(s.publish(event(T), &lab, &input).await.is_err());
}
#[tokio::test]
async fn silent_discard_readback_does_not_finish_item() {
    let lab = Lab::new();
    let input = lab.input();
    let (mut s, mut p) = pair(&lab).await;
    let mut scan = lab.scan(T).await;
    let mut item = Schedule::new(["a".into()], 1, T + 10000);
    item.begin("a", "wrap".into(), 1, T, true).unwrap();
    tokio::join!(
        async {
            assert_eq!(
                s.publish(event(T), &lab, &input).await.unwrap(),
                Reply::Accepted
            );
            item.result("a", "wrap", 1, T, Outcome::Accepted, 0);
            lab.run(&mut s, &mut scan, 256).await.unwrap();
        },
        async {
            assert_eq!(read(&mut p).await[1], event(T));
            send(&mut p, json!(["OK", "wrap", true, ""])).await;
            live(&mut p).await;
            let h = read(&mut p).await;
            assert_eq!(h[2]["#p"][0], event(T)["tags"][0][1]);
            send(&mut p, json!(["EOSE", h[1]])).await;
            barrier(&mut p).await;
        }
    );
    assert_eq!(lab.calls.load(Ordering::SeqCst), 0);
    assert_eq!(item.status(T + 1), Status::WaitingForRecipient);
    assert_eq!(item.probe(T + 1800), Some(Probe::Query));
    assert_eq!(item.probe(T + 9000), Some(Probe::QueryAndRedeliver));
    item.authenticated_receipt();
    assert_eq!(item.status(T + 9001), Status::Delivered);
}
#[tokio::test]
async fn crash_after_endpoint_commit_recovers_without_dispatch() {
    struct Endpoint(Store, AtomicUsize);
    impl IngressDispatcher for Endpoint {
        async fn completed(&self, _: &Pending) -> Result<bool> {
            self.0
                .update("endpoint".into(), |done: &mut bool| Ok(*done))
                .await
        }
        async fn dispatch(&self, _: &Pending) -> Result<Delivery> {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0
                .update("endpoint".into(), |done: &mut bool| {
                    *done = true;
                    Ok(())
                })
                .await?;
            bail!("power loss after endpoint commit")
        }
    }
    let lab = Lab::new();
    let endpoint = Endpoint(lab.store.clone(), AtomicUsize::new(0));
    assert!(lab.journal.ingest(work(1), T, &endpoint).await.is_err());
    let restarted = WorkJournal::new(Store::new(&lab.dir, [1; 32]));
    restarted.recover(&endpoint).await.unwrap();
    assert_eq!(endpoint.1.load(Ordering::SeqCst), 1);
    assert_eq!(
        restarted.ingest(work(1), T, &endpoint).await.unwrap(),
        Disposition::Repeated
    );
}
#[tokio::test]
async fn dispatcher_can_reenter_and_recovery_cannot_double_claim() {
    struct Reentrant<'a>(&'a Lab);
    impl IngressDispatcher for Reentrant<'_> {
        async fn completed(&self, _: &Pending) -> Result<bool> {
            Ok(false)
        }
        async fn dispatch(&self, _: &Pending) -> Result<Delivery> {
            let lab = self.0;
            let mut other = work(2);
            other.message = [2; 16];
            other.packet = [2; 16];
            let concurrent = WorkJournal::new(lab.store.clone());
            let (a, b, c) = tokio::join!(
                lab.journal.ingest(other, T, lab),
                lab.journal.recover(lab),
                concurrent.recover(lab)
            );
            assert_eq!(a?, Disposition::Applied);
            assert!(b.is_ok() && c.is_ok());
            Ok(Delivery::Delivered)
        }
    }
    let lab = Lab::new();
    let r = tokio::time::timeout(
        Duration::from_secs(3),
        lab.journal.ingest(work(1), T, &Reentrant(&lab)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(r, Disposition::Applied);
    assert_eq!(lab.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn full_journal_pauses_history_and_retains_pending_and_replay() {
    struct Interrupted;
    impl IngressDispatcher for Interrupted {
        async fn completed(&self, _: &Pending) -> Result<bool> {
            Ok(false)
        }
        async fn dispatch(&self, _: &Pending) -> Result<Delivery> {
            bail!("interrupted")
        }
    }
    for (bytes, records) in [(256, 50000), (32 * 1024 * 1024, 3)] {
        let lab = Lab::new();
        let small = WorkJournal::new(lab.store.limited(bytes, records));
        let mut scan = lab.scan(T).await;
        let (mut s, mut p) = pair(&lab).await;
        let input = Ingress {
            journal: &small,
            ..lab.input()
        };
        let (r, ()) = tokio::join!(
            s.catch_up(
                &mut scan,
                &lab.store,
                Limits {
                    slots: 2,
                    bytes: 8192,
                    page: 256,
                    suspect_cap: None
                },
                &lab,
                &input
            ),
            async {
                live(&mut p).await;
                let h = read(&mut p).await;
                send(&mut p, json!(["EVENT", h[1], event(T)])).await;
            }
        );
        assert_eq!(r.unwrap_err().to_string(), "storage full");
        assert_eq!(lab.scan(T + 1).await.checkpoint, None);
        assert_eq!(lab.calls.load(Ordering::SeqCst), 0);
        assert!(lab.journal.ingest(work(1), T, &Interrupted).await.is_err());
        let mut second = work(2);
        second.message = [2; 16];
        second.packet = [2; 16];
        assert_eq!(
            small
                .ingest(second, T + HORIZON + 1, &lab)
                .await
                .unwrap_err()
                .to_string(),
            "storage full"
        );
        lab.journal.recover(&lab).await.unwrap();
        assert_eq!(
            lab.journal.ingest(work(1), T + 1, &lab).await.unwrap(),
            Disposition::Repeated
        );
        assert_eq!(lab.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn real_crypto_loopback_end_to_end_and_forwarding_trap() {
    use super::core_adapter::{CoreAuthSigner, CoreEventVerifier, PeerRoute};
    use pathweft_core::{
        Envelope, Identity, Payload,
        internet::{carrier, keys, nip59, records::Body},
    };
    use tokio::sync::Mutex as AsyncMutex;
    use zeroize::Zeroizing;

    struct CollectingDispatcher {
        dispatched: AsyncMutex<Vec<([u8; 32], Envelope)>>,
    }
    impl IngressDispatcher for CollectingDispatcher {
        async fn completed(&self, pending: &Pending) -> Result<bool> {
            let guard = self.dispatched.lock().await;
            Ok(guard.iter().any(|(id, _)| *id == pending.work.outer))
        }
        async fn dispatch(&self, pending: &Pending) -> Result<Delivery> {
            let envelope: Envelope = serde_json::from_str(&pending.work.replay)?;
            self.dispatched
                .lock()
                .await
                .push((pending.work.outer, envelope));
            Ok(Delivery::Delivered)
        }
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    static NOW_CELL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    NOW_CELL.store(now, Ordering::SeqCst);
    fn current_test_now() -> u64 {
        NOW_CELL.load(Ordering::SeqCst)
    }
    let alice = std::sync::Arc::new(Identity::generate().unwrap());
    let bob = std::sync::Arc::new(Identity::generate().unwrap());
    let carol = Identity::generate().unwrap();

    let alice_master = keys::TransportMasterSecret::restore(&[0x11; 32]);
    let bob_master = keys::TransportMasterSecret::restore(&[0x22; 32]);
    let (alice_rx_secret, alice_rx_pub) = alice_master
        .derive(alice.id(), keys::Purpose::Pairwise(bob.id()), 1)
        .unwrap();
    let (bob_rx_secret, bob_rx_pub) = bob_master
        .derive(bob.id(), keys::Purpose::Pairwise(alice.id()), 1)
        .unwrap();

    let alice_envelope = alice
        .seal(
            bob.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "hello over internet".into(),
            },
        )
        .unwrap();
    let alice_carrier = carrier::encode_carrier(&alice_envelope).unwrap();
    let good_gift = nip59::wrap(
        &alice_rx_secret,
        &bob_rx_pub,
        &Body::Data(alice_carrier),
        now,
    )
    .unwrap();
    let good_event: Value = parse(good_gift.event_json().unwrap().as_bytes()).unwrap();
    let good_id = good_event["id"].as_str().unwrap().to_owned();

    // Forwarding trap addressed to Carol even with remaining_hops=16, wrapped inside Bob's outer inbox.
    let mut trap_envelope = alice
        .seal(
            carol.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "transit trap".into(),
            },
        )
        .unwrap();
    trap_envelope.remaining_hops = 16;
    let trap_carrier = carrier::encode_carrier(&trap_envelope).unwrap();
    let trap_gift = nip59::wrap(
        &alice_rx_secret,
        &bob_rx_pub,
        &Body::Data(trap_carrier),
        now,
    )
    .unwrap();
    let trap_event: Value = parse(trap_gift.event_json().unwrap().as_bytes()).unwrap();

    // Step 1: Alice publishes over loopback relay requiring real BIP-340 NIP-42 AUTH.
    let pub_lab = Lab::new();
    let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r1 = ApprovedRelay::lab(l1.local_addr().unwrap().port());
    let (c1, mut p1) = tokio::join!(
        DirectConnector.connect(&r1, alice_rx_pub, pub_lab.pool.token()),
        async {
            tokio_tungstenite::accept_async(l1.accept().await.unwrap().0)
                .await
                .unwrap()
        }
    );
    let mut pub_session = Session::new(c1.unwrap());
    let alice_signer = CoreAuthSigner::new(Zeroizing::new(*alice_rx_secret)).unwrap();
    let pub_input = Ingress {
        verifier: &pub_lab,
        journal: &pub_lab.journal,
        dispatcher: &pub_lab,
        clock: current_test_now,
    };
    let (pub_reply, ()) = tokio::join!(
        pub_session.publish(good_event.clone(), &alice_signer, &pub_input),
        async {
            let cmd = read(&mut p1).await;
            assert_eq!(cmd[0], "EVENT");
            send(&mut p1, json!(["AUTH", "alice-challenge"])).await;
            send(&mut p1, json!(["OK", good_id, false, "auth-required:"])).await;
            let auth = read(&mut p1).await;
            assert_eq!(auth[0], "AUTH");
            let verified_pk =
                nip59::verify_auth(&auth[1].to_string(), &r1.url, "alice-challenge", now).unwrap();
            assert_eq!(verified_pk, alice_rx_pub);
            send(
                &mut p1,
                json!(["OK", auth[1]["id"].as_str().unwrap(), true, ""]),
            )
            .await;
            assert_eq!(read(&mut p1).await, cmd);
            send(&mut p1, json!(["OK", good_id, true, ""])).await;
        }
    );
    assert_eq!(pub_reply.unwrap(), Reply::Accepted);

    let mut sched = Schedule::new([r1.url.clone(), "wss://b.example/".into()], 1, now + 90000);
    sched.begin(&r1.url, good_id.clone(), 1, now, true).unwrap();
    sched.result(&r1.url, &good_id, 1, now, Outcome::Accepted, 0);
    // Relay OK means waiting for recipient, never Delivered.
    assert_eq!(sched.status(now), Status::WaitingForRecipient);

    // Step 2: Bob receives good_event + forwarding trap via CoreEventVerifier & CoreAuthSigner.
    let recv_lab = Lab::new();
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r2 = ApprovedRelay::lab(l2.local_addr().unwrap().port());
    let (c2, mut p2) = tokio::join!(
        DirectConnector.connect(&r2, bob_rx_pub, recv_lab.pool.token()),
        async {
            tokio_tungstenite::accept_async(l2.accept().await.unwrap().0)
                .await
                .unwrap()
        }
    );
    let mut recv_session = Session::new(c2.unwrap());
    let bob_signer = CoreAuthSigner::new(Zeroizing::new(*bob_rx_secret)).unwrap();
    let mut verifier = CoreEventVerifier::new(bob.clone());
    verifier
        .add_route(PeerRoute {
            receiving_secret: Zeroizing::new(*bob_rx_secret),
            sender_transport_key: alice_rx_pub,
            sender_public_key: alice.public_key(),
        })
        .unwrap();
    let dispatcher = CollectingDispatcher {
        dispatched: AsyncMutex::new(Vec::new()),
    };
    let mut scan = Scan::begin(
        &recv_lab.store,
        Partition {
            relay: r2.url.clone(),
            keys: vec![bob_rx_pub],
            mode: ConnectorMode::Direct,
            generation: 1,
            key_mode: "pair".into(),
        },
        recv_lab.pool.token(),
        now,
        true,
        false,
        8192,
    )
    .await
    .unwrap();
    let recv_input = Ingress {
        verifier: &verifier,
        journal: &recv_lab.journal,
        dispatcher: &dispatcher,
        clock: current_test_now,
    };

    let (catch_res, ()) = tokio::join!(
        recv_session.catch_up(
            &mut scan,
            &recv_lab.store,
            Limits {
                slots: 2,
                bytes: 8192,
                page: 256,
                suspect_cap: None,
            },
            &bob_signer,
            &recv_input,
        ),
        async {
            let live_req = live(&mut p2).await;
            let hist_req = read(&mut p2).await;
            send(&mut p2, json!(["AUTH", "bob-challenge"])).await;
            send(&mut p2, json!(["CLOSED", hist_req[1], "auth-required:"])).await;
            let auth = read(&mut p2).await;
            assert_eq!(auth[0], "AUTH");
            let pk =
                nip59::verify_auth(&auth[1].to_string(), &r2.url, "bob-challenge", now).unwrap();
            assert_eq!(pk, bob_rx_pub);
            send(
                &mut p2,
                json!(["OK", auth[1]["id"].as_str().unwrap(), true, ""]),
            )
            .await;
            assert_eq!(read(&mut p2).await, hist_req);
            send(&mut p2, json!(["EVENT", hist_req[1], trap_event])).await;
            send(&mut p2, json!(["EVENT", hist_req[1], good_event])).await;
            send(&mut p2, json!(["EVENT", live_req[1], good_event])).await;
            send(&mut p2, json!(["EOSE", hist_req[1]])).await;
            barrier(&mut p2).await;
        }
    );
    catch_res.unwrap();
    let got = dispatcher.dispatched.lock().await;
    assert_eq!(got.len(), 1);
    let opened = bob.open(alice.public_key(), &got[0].1).unwrap();
    assert_eq!(
        opened,
        Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: "hello over internet".into(),
        }
    );
    // Authentic Pathweft receipt sent back from Bob to Alice moves schedule to Delivered.
    let receipt_env = bob
        .seal(
            alice.public_key(),
            Payload::Receipt {
                message_id: alice_envelope.id,
            },
        )
        .unwrap();
    let receipt_carrier = carrier::encode_carrier(&receipt_env).unwrap();
    let receipt_gift = nip59::wrap(
        &bob_rx_secret,
        &alice_rx_pub,
        &Body::Data(receipt_carrier),
        now,
    )
    .unwrap();
    let receipt_event: Value = parse(receipt_gift.event_json().unwrap().as_bytes()).unwrap();
    let mut alice_verifier = CoreEventVerifier::new(alice.clone());
    alice_verifier
        .add_route(PeerRoute {
            receiving_secret: Zeroizing::new(*alice_rx_secret),
            sender_transport_key: bob_rx_pub,
            sender_public_key: bob.public_key(),
        })
        .unwrap();
    let verified_receipt = alice_verifier
        .verify(receipt_event, now)
        .await
        .unwrap()
        .expect("verified receipt");
    let decoded_receipt: Envelope = serde_json::from_str(&verified_receipt.replay).unwrap();
    assert_eq!(
        alice.open(bob.public_key(), &decoded_receipt).unwrap(),
        Payload::Receipt {
            message_id: alice_envelope.id,
        }
    );
    sched.authenticated_receipt();
    assert_eq!(sched.status(now), Status::Delivered);
}

#[tokio::test]
async fn unauthenticated_envelope_cannot_poison_dedup() {
    use super::core_adapter::{CoreEventVerifier, PeerRoute};
    use pathweft_core::{
        DEFAULT_HOPS, Envelope, Identity, Payload, VERSION,
        internet::{carrier, keys, nip59, records::Body},
    };
    use std::sync::Arc;
    use tokio::sync::Mutex as AsyncMutex;
    use zeroize::Zeroizing;

    struct CollectingDispatcher {
        dispatched: AsyncMutex<Vec<Pending>>,
    }
    impl IngressDispatcher for CollectingDispatcher {
        async fn completed(&self, pending: &Pending) -> Result<bool> {
            let guard = self.dispatched.lock().await;
            Ok(guard.iter().any(|p| p.work.outer == pending.work.outer))
        }
        async fn dispatch(&self, pending: &Pending) -> Result<Delivery> {
            self.dispatched.lock().await.push(pending.clone());
            Ok(Delivery::Delivered)
        }
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let alice = Arc::new(Identity::generate().unwrap());
    let bob = Arc::new(Identity::generate().unwrap());
    let alice_master = keys::TransportMasterSecret::restore(&[0x31; 32]);
    let bob_master = keys::TransportMasterSecret::restore(&[0x41; 32]);
    let (alice_rx_secret, alice_rx_pub) = alice_master
        .derive(alice.id(), keys::Purpose::Pairwise(bob.id()), 1)
        .unwrap();
    let (bob_rx_secret, bob_rx_pub) = bob_master
        .derive(bob.id(), keys::Purpose::Pairwise(alice.id()), 1)
        .unwrap();

    let authentic = alice
        .seal(
            bob.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "real payload".into(),
            },
        )
        .unwrap();
    let forged = Envelope {
        version: VERSION,
        id: authentic.id,
        source: alice.id(),
        destination: bob.id(),
        remaining_hops: 16,
        nonce: [0x55; 24],
        ciphertext: vec![0xaa; 32],
    };
    let forged_gift = nip59::wrap(
        &alice_rx_secret,
        &bob_rx_pub,
        &Body::Data(carrier::encode_carrier(&forged).unwrap()),
        now,
    )
    .unwrap();
    let forged_event: Value = parse(forged_gift.event_json().unwrap().as_bytes()).unwrap();

    let bad_nested = Envelope {
        version: VERSION,
        id: authentic.id,
        source: alice.id(),
        destination: bob.id(),
        remaining_hops: DEFAULT_HOPS,
        nonce: [0x66; 24],
        ciphertext: vec![0xbb; 32],
    };
    let wrapped_bad_nested = alice
        .seal(bob.public_key(), Payload::Redelivery { packet: bad_nested })
        .unwrap();
    let wrapped_bad_gift = nip59::wrap(
        &alice_rx_secret,
        &bob_rx_pub,
        &Body::Data(carrier::encode_carrier(&wrapped_bad_nested).unwrap()),
        now,
    )
    .unwrap();
    let wrapped_bad_event: Value =
        parse(wrapped_bad_gift.event_json().unwrap().as_bytes()).unwrap();

    let good_gift = nip59::wrap(
        &alice_rx_secret,
        &bob_rx_pub,
        &Body::Data(carrier::encode_carrier(&authentic).unwrap()),
        now,
    )
    .unwrap();
    let good_event: Value = parse(good_gift.event_json().unwrap().as_bytes()).unwrap();

    let mut verifier = CoreEventVerifier::new(bob.clone());
    verifier
        .add_route(PeerRoute {
            receiving_secret: Zeroizing::new(*bob_rx_secret),
            sender_transport_key: alice_rx_pub,
            sender_public_key: alice.public_key(),
        })
        .unwrap();

    let lab = Lab::new();
    let disp = CollectingDispatcher {
        dispatched: AsyncMutex::new(Vec::new()),
    };
    assert!(verifier.verify(forged_event, now).await.unwrap().is_none());
    assert!(
        verifier
            .verify(wrapped_bad_event, now)
            .await
            .unwrap()
            .is_none()
    );
    let work = verifier
        .verify(good_event, now)
        .await
        .unwrap()
        .expect("authentic packet accepted after forged attempts");
    assert_eq!(
        lab.journal.ingest(work, now, &disp).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(disp.dispatched.lock().await.len(), 1);
}

#[tokio::test]
async fn redelivery_deduplicates_inner_message_and_rejects_disallowed_payloads() {
    use super::core_adapter::{CoreEventVerifier, PeerRoute};
    use pathweft_core::{
        Identity, Payload,
        internet::{carrier, keys, nip59, records::Body},
    };
    use std::sync::Arc;
    use tokio::sync::Mutex as AsyncMutex;
    use zeroize::Zeroizing;

    struct CollectingDispatcher {
        dispatched: AsyncMutex<Vec<Pending>>,
    }
    impl IngressDispatcher for CollectingDispatcher {
        async fn completed(&self, pending: &Pending) -> Result<bool> {
            let guard = self.dispatched.lock().await;
            Ok(guard.iter().any(|p| p.work.outer == pending.work.outer))
        }
        async fn dispatch(&self, pending: &Pending) -> Result<Delivery> {
            self.dispatched.lock().await.push(pending.clone());
            Ok(Delivery::Delivered)
        }
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let alice = Arc::new(Identity::generate().unwrap());
    let bob = Arc::new(Identity::generate().unwrap());
    let carol = Identity::generate().unwrap();
    let alice_master = keys::TransportMasterSecret::restore(&[0x32; 32]);
    let bob_master = keys::TransportMasterSecret::restore(&[0x42; 32]);
    let (alice_rx_secret, alice_rx_pub) = alice_master
        .derive(alice.id(), keys::Purpose::Pairwise(bob.id()), 1)
        .unwrap();
    let (bob_rx_secret, bob_rx_pub) = bob_master
        .derive(bob.id(), keys::Purpose::Pairwise(alice.id()), 1)
        .unwrap();

    let mut verifier = CoreEventVerifier::new(bob.clone());
    verifier
        .add_route(PeerRoute {
            receiving_secret: Zeroizing::new(*bob_rx_secret),
            sender_transport_key: alice_rx_pub,
            sender_public_key: alice.public_key(),
        })
        .unwrap();

    let wrap_env = |env: &pathweft_core::Envelope| -> Value {
        let gift = nip59::wrap(
            &alice_rx_secret,
            &bob_rx_pub,
            &Body::Data(carrier::encode_carrier(env).unwrap()),
            now,
        )
        .unwrap();
        parse(gift.event_json().unwrap().as_bytes()).unwrap()
    };

    let original = alice
        .seal(
            bob.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "deliver once".into(),
            },
        )
        .unwrap();
    let redelivery1 = alice
        .seal(
            bob.public_key(),
            Payload::Redelivery {
                packet: original.clone(),
            },
        )
        .unwrap();
    let redelivery2 = alice
        .seal(
            bob.public_key(),
            Payload::Redelivery {
                packet: original.clone(),
            },
        )
        .unwrap();
    assert_ne!(redelivery1.id, original.id);
    assert_ne!(redelivery2.id, redelivery1.id);

    let w1 = verifier
        .verify(wrap_env(&original), now)
        .await
        .unwrap()
        .unwrap();
    let w2 = verifier
        .verify(wrap_env(&redelivery1), now)
        .await
        .unwrap()
        .unwrap();
    let w3 = verifier
        .verify(wrap_env(&redelivery2), now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(w1.packet, *original.id.as_bytes());
    assert_eq!(w1.message, *original.id.as_bytes());
    assert_eq!(w2.packet, *redelivery1.id.as_bytes());
    assert_eq!(w2.message, *original.id.as_bytes());
    assert_eq!(w3.packet, *redelivery2.id.as_bytes());
    assert_eq!(w3.message, *original.id.as_bytes());

    let lab1 = Lab::new();
    let disp1 = CollectingDispatcher {
        dispatched: AsyncMutex::new(Vec::new()),
    };
    assert_eq!(
        lab1.journal.ingest(w1.clone(), now, &disp1).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(
        lab1.journal
            .ingest(w2.clone(), now + 10, &disp1)
            .await
            .unwrap(),
        Disposition::Repeated
    );
    assert_eq!(
        lab1.journal.ingest(w3, now + 61, &disp1).await.unwrap(),
        Disposition::Recovery
    );
    let entries1 = disp1.dispatched.lock().await;
    assert_eq!(entries1.iter().filter(|p| !p.receipt_only).count(), 1);
    assert_eq!(entries1.iter().filter(|p| p.receipt_only).count(), 1);

    // Reverse arrival order: redelivery arrives first, original arrives later.
    let lab2 = Lab::new();
    let disp2 = CollectingDispatcher {
        dispatched: AsyncMutex::new(Vec::new()),
    };
    assert_eq!(
        lab2.journal.ingest(w2, now, &disp2).await.unwrap(),
        Disposition::Applied
    );
    assert_eq!(
        lab2.journal.ingest(w1, now + 10, &disp2).await.unwrap(),
        Disposition::Repeated
    );
    assert_eq!(disp2.dispatched.lock().await.len(), 1);

    // A delivery check message sent before a session exists passes, first and redelivered (D-94):
    // dropping it here loses it, because the relay has already accepted it.
    let check = alice
        .seal(
            bob.public_key(),
            Payload::AppText {
                sent_at_ms: 0,
                channel: crate::node::check::check_channel(),
                text: "on".into(),
            },
        )
        .unwrap();
    let redelivered_check = alice
        .seal(
            bob.public_key(),
            Payload::Redelivery {
                packet: check.clone(),
            },
        )
        .unwrap();
    for env in [&check, &redelivered_check] {
        let work = verifier
            .verify(wrap_env(env), now)
            .await
            .unwrap()
            .expect("a check message passes the internet filter");
        assert_eq!(work.message, *check.id.as_bytes());
    }

    // Disallowed personal/group/app payloads and invalid nested redeliveries are rejected.
    let app_text = alice
        .seal(
            bob.public_key(),
            Payload::AppText {
                sent_at_ms: 0,
                channel: "app.chat".parse().unwrap(),
                text: "disallowed app channel".into(),
            },
        )
        .unwrap();
    let receipt = alice
        .seal(
            bob.public_key(),
            Payload::Receipt {
                message_id: original.id,
            },
        )
        .unwrap();
    let redelivered_receipt = alice
        .seal(bob.public_key(), Payload::Redelivery { packet: receipt })
        .unwrap();
    let nested_redelivery = alice
        .seal(
            bob.public_key(),
            Payload::Redelivery {
                packet: redelivery1,
            },
        )
        .unwrap();
    let wrong_recipient = alice
        .seal(
            carol.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "for carol".into(),
            },
        )
        .unwrap();
    let redelivered_wrong_recipient = alice
        .seal(
            bob.public_key(),
            Payload::Redelivery {
                packet: wrong_recipient,
            },
        )
        .unwrap();

    let redelivered_app_text = alice
        .seal(
            bob.public_key(),
            Payload::Redelivery {
                packet: app_text.clone(),
            },
        )
        .unwrap();
    for env in [
        app_text,
        redelivered_app_text,
        redelivered_receipt,
        nested_redelivery,
        redelivered_wrong_recipient,
    ] {
        assert!(
            verifier
                .verify(wrap_env(&env), now)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn a_group_invitation_needs_internet_groups_and_is_never_redelivered() {
    use super::core_adapter::{CoreEventVerifier, PeerRoute};
    use pathweft_core::{
        Identity, Payload,
        group_invite::{Invitation, InvitationKind},
        internet::{carrier, keys, nip59, records::Body},
    };
    use std::sync::Arc;
    use zeroize::Zeroizing;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let alice = Arc::new(Identity::generate().unwrap());
    let bob = Arc::new(Identity::generate().unwrap());
    let alice_master = keys::TransportMasterSecret::restore(&[0x51; 32]);
    let bob_master = keys::TransportMasterSecret::restore(&[0x61; 32]);
    let (alice_rx_secret, alice_rx_pub) = alice_master
        .derive(alice.id(), keys::Purpose::Pairwise(bob.id()), 1)
        .unwrap();
    let (bob_rx_secret, bob_rx_pub) = bob_master
        .derive(bob.id(), keys::Purpose::Pairwise(alice.id()), 1)
        .unwrap();
    let mut verifier = CoreEventVerifier::new(bob.clone());
    verifier
        .add_route(PeerRoute {
            receiving_secret: Zeroizing::new(*bob_rx_secret),
            sender_transport_key: alice_rx_pub,
            sender_public_key: alice.public_key(),
        })
        .unwrap();
    let wrap_env = |env: &pathweft_core::Envelope| -> Value {
        let gift = nip59::wrap(
            &alice_rx_secret,
            &bob_rx_pub,
            &Body::Data(carrier::encode_carrier(env).unwrap()),
            now,
        )
        .unwrap();
        parse(gift.event_json().unwrap().as_bytes()).unwrap()
    };
    let invite = Invitation::sign(
        &alice,
        bob.public_key(),
        alice.id(),
        uuid::Uuid::new_v4(),
        InvitationKind::Offer,
        &[0; 41],
        None,
    )
    .unwrap();
    let plain = alice
        .seal(bob.public_key(), Payload::GroupInvitation(invite))
        .unwrap();
    // Off: refused. On: accepted.
    assert!(
        verifier
            .verify(wrap_env(&plain), now)
            .await
            .unwrap()
            .is_none()
    );
    verifier.internet_groups = true;
    assert!(
        verifier
            .verify(wrap_env(&plain), now)
            .await
            .unwrap()
            .is_some()
    );
    // Inside a Redelivery it is refused either way.
    let redelivery = alice
        .seal(bob.public_key(), Payload::Redelivery { packet: plain })
        .unwrap();
    for internet_groups in [true, false] {
        verifier.internet_groups = internet_groups;
        assert!(
            verifier
                .verify(wrap_env(&redelivery), now)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn established_live_auth_recovery_invalidates_scan_and_recovers() {
    // Subcases A & B: both CLOSED->AUTH and AUTH->CLOSED orderings during split history.
    for closed_first in [true, false] {
        let lab = Lab::new();
        let mut scan = lab.scan(T).await;
        let (mut s, mut p) = pair(&lab).await;
        let (result, _) = tokio::join!(lab.run(&mut s, &mut scan, 1), async {
            let l1 = live(&mut p).await;
            let h1 = read(&mut p).await;
            send(&mut p, json!(["EVENT", h1[1], event(T - 10)])).await;
            send(&mut p, json!(["EOSE", h1[1]])).await;
            assert_eq!(read(&mut p).await, json!(["CLOSE", h1[1]]));

            let h2 = read(&mut p).await;
            assert!(h2[2]["until"].as_u64().unwrap() < h1[2]["until"].as_u64().unwrap());
            if closed_first {
                send(&mut p, json!(["CLOSED", l1[1], "auth-required:"])).await;
                send(&mut p, json!(["AUTH", "reauth-1"])).await;
            } else {
                send(&mut p, json!(["AUTH", "reauth-1"])).await;
                send(&mut p, json!(["CLOSED", l1[1], "auth-required:"])).await;
            }
            let auth = read(&mut p).await;
            assert_eq!(auth[0], "AUTH");
            assert_eq!(auth[1]["pubkey"], hex::encode([7; 32]));
            assert_eq!(auth[1]["tags"][1][1], "reauth-1");
            send(&mut p, json!(["OK", "auth", true, ""])).await;

            assert_eq!(read(&mut p).await, json!(["CLOSE", h2[1]]));
            let l2 = live(&mut p).await;
            assert_ne!(l2[1], l1[1]);
            let h3 = read(&mut p).await;
            assert_eq!(h3[2]["since"], h1[2]["since"]);
            assert_eq!(h3[2]["until"], h1[2]["until"]);
            send(&mut p, json!(["EOSE", h3[1]])).await;
            barrier(&mut p).await;
        });
        result.unwrap();
        assert_eq!(s.state(), State::Live);
        assert_eq!(scan.checkpoint, Some(T));
        assert_eq!(lab.calls.load(Ordering::SeqCst), 1);
    }

    // Subcase C: disconnect after re-auth restart leaves checkpoint cold.
    {
        let lab = Lab::new();
        let mut scan = lab.scan(T).await;
        let (mut s, mut p) = pair(&lab).await;
        let (result, _) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
            let l1 = live(&mut p).await;
            let h1 = read(&mut p).await;
            send(&mut p, json!(["CLOSED", l1[1], "auth-required:"])).await;
            send(&mut p, json!(["AUTH", "reauth-drop"])).await;
            read(&mut p).await;
            send(&mut p, json!(["OK", "auth", true, ""])).await;
            assert_eq!(read(&mut p).await, json!(["CLOSE", h1[1]]));
            live(&mut p).await;
            read(&mut p).await;
        });
        assert!(result.is_err());
        assert_eq!(s.state(), State::Backoff);
        assert_eq!(lab.scan(T + 1).await.checkpoint, None);
    }

    // Subcase D: CLOSED auth-required on established live sub during listen degrades
    // after re-auth and recovers via fresh catch_up on the same authenticated socket.
    {
        let lab = Lab::new();
        let mut scan = lab.scan(T).await;
        let (mut s, mut p) = pair(&lab).await;
        let l1_id = std::sync::Mutex::new(String::new());
        let (res1, ()) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
            let l1 = live(&mut p).await;
            *l1_id.lock().unwrap() = l1[1].as_str().unwrap().to_owned();
            let h1 = read(&mut p).await;
            send(&mut p, json!(["EOSE", h1[1]])).await;
            barrier(&mut p).await;
        });
        res1.unwrap();
        assert_eq!(s.state(), State::Live);
        let l1_sub = l1_id.into_inner().unwrap();

        let input = lab.input();
        let (listen_res, ()) = tokio::join!(s.listen(&lab, &input), async {
            send(&mut p, json!(["CLOSED", l1_sub, "auth-required:"])).await;
            send(&mut p, json!(["AUTH", "reauth-listen"])).await;
            let auth = read(&mut p).await;
            assert_eq!(auth[0], "AUTH");
            assert_eq!(auth[1]["tags"][1][1], "reauth-listen");
            send(&mut p, json!(["OK", "auth", true, ""])).await;
        });
        assert_eq!(listen_res.unwrap(), Reply::LiveReauth);
        assert_eq!(s.state(), State::Degraded);

        let mut scan2 = lab.scan(T + 10).await;
        let (res2, ()) = tokio::join!(lab.run(&mut s, &mut scan2, 256), async {
            live(&mut p).await;
            let h2 = read(&mut p).await;
            send(&mut p, json!(["EOSE", h2[1]])).await;
            barrier(&mut p).await;
        });
        res2.unwrap();
        assert_eq!(s.state(), State::Live);
        assert_eq!(scan2.checkpoint, Some(T + 10));
    }
}

#[tokio::test]
async fn live_batch_refusal_subdivides_persists_cap_and_marks_singletons() {
    // Subcase A: A live-only limit persists across restarts while history stays wide.
    {
        let lab = Lab::new();
        let keys: Vec<Key> = (0..8).map(|i| [i + 1; 32]).collect();
        let partition = || Partition {
            relay: "wss://relay.example/".into(),
            keys: keys.clone(),
            mode: ConnectorMode::Direct,
            generation: 1,
            key_mode: "pair".into(),
        };
        let mut scan = Scan::begin(
            &lab.store,
            partition(),
            lab.pool.token(),
            T,
            true,
            false,
            8192,
        )
        .await
        .unwrap();
        let (mut s, mut p) = pair(&lab).await;
        let input = lab.input();
        let mut hist_sizes = Vec::new();
        let (res, ()) = tokio::join!(
            s.catch_up(
                &mut scan,
                &lab.store,
                Limits {
                    slots: 6,
                    bytes: 8192,
                    page: 256,
                    suspect_cap: None,
                },
                &lab,
                &input,
            ),
            async {
                while let Some(Ok(msg)) = p.next().await {
                    match msg {
                        Message::Ping(_) => break,
                        Message::Text(text) => {
                            let req = parse(text.as_bytes()).unwrap();
                            if req[0] != "REQ" {
                                continue;
                            }
                            let n = req[2]["#p"].as_array().unwrap().len();
                            let is_hist = req[2].get("until").is_some();
                            if !is_hist && n > 2 {
                                send(&mut p, json!(["CLOSED", req[1], "restricted: max 2 keys"]))
                                    .await;
                            } else {
                                if is_hist {
                                    hist_sizes.push(n);
                                }
                                send(&mut p, json!(["EOSE", req[1]])).await;
                            }
                        }
                        _ => {}
                    }
                }
                p.flush().await.unwrap();
            }
        );
        res.unwrap();
        assert_eq!(s.state(), State::Live);
        assert_eq!(scan.checkpoint, Some(T));
        assert_eq!(scan.max_keys, 2);
        assert_eq!(hist_sizes, vec![8]);

        let scan2 = Scan::begin(
            &lab.store,
            partition(),
            lab.pool.token(),
            T + 100,
            true,
            false,
            8192,
        )
        .await
        .unwrap();
        assert_eq!(scan2.max_keys, 2);
        assert_eq!(scan2.live.len(), 4);
        assert_eq!(scan2.pending.len(), 1);
        assert!(scan2.live.iter().all(|page| page.keys.len() == 2));
        assert_eq!(scan2.pending[0].keys.len(), 8);

        // Daily full reconcile clears learned cap so lifted limits can recover.
        let scan3 = Scan::begin(
            &lab.store,
            partition(),
            lab.pool.token(),
            T + 86400,
            true,
            true,
            8192,
        )
        .await
        .unwrap();
        assert_eq!(scan3.max_keys, 32);
        assert_eq!(scan3.live.len(), 1);
        assert_eq!(scan3.live[0].keys.len(), 8);
    }

    // Subcase B: single blocked key in an 8-key partition does not shrink max_keys
    // to 1, leaves healthy keys synced, and recovers full coverage once unblocked.
    {
        let lab = Lab::new();
        let keys: Vec<Key> = (0..8).map(|i| [0x10 + i; 32]).collect();
        let k0 = keys[0];
        let k1 = keys[1];
        let partition = || Partition {
            relay: "wss://relay.example/".into(),
            keys: keys.clone(),
            mode: ConnectorMode::Direct,
            generation: 1,
            key_mode: "pair".into(),
        };
        let mut scan = Scan::begin(
            &lab.store,
            partition(),
            lab.pool.token(),
            T,
            true,
            false,
            8192,
        )
        .await
        .unwrap();
        let (mut s, mut p) = pair(&lab).await;
        let input = lab.input();
        let mut ev_k1 = event(T);
        ev_k1["tags"] = json!([["p", hex::encode(k1)]]);
        let (res, ()) = tokio::join!(
            s.catch_up(
                &mut scan,
                &lab.store,
                Limits {
                    slots: 5,
                    bytes: 8192,
                    page: 256,
                    suspect_cap: None,
                },
                &lab,
                &input,
            ),
            async {
                while let Some(Ok(msg)) = p.next().await {
                    match msg {
                        Message::Ping(_) => break,
                        Message::Text(text) => {
                            let req = parse(text.as_bytes()).unwrap();
                            if req[0] != "REQ" {
                                continue;
                            }
                            let tags = req[2]["#p"].as_array().unwrap();
                            let k0_hex = hex::encode(k0);
                            let k1_hex = hex::encode(k1);
                            if tags.iter().any(|v| v.as_str() == Some(k0_hex.as_str())) {
                                send(&mut p, json!(["CLOSED", req[1], "blocked:"])).await;
                            } else {
                                if req[2].get("until").is_some()
                                    && tags.iter().any(|v| v.as_str() == Some(k1_hex.as_str()))
                                {
                                    send(&mut p, json!(["EVENT", req[1], ev_k1])).await;
                                }
                                send(&mut p, json!(["EOSE", req[1]])).await;
                            }
                        }
                        _ => {}
                    }
                }
                p.flush().await.unwrap();
            }
        );
        assert!(res.is_err());
        assert_eq!(s.state(), State::Degraded);
        assert_eq!(scan.checkpoint, None);
        assert_eq!(scan.unavailable, vec![k0]);
        assert_eq!(scan.max_keys, 32);
        assert_eq!(lab.calls.load(Ordering::SeqCst), 1);

        let mut scan2 = Scan::begin(
            &lab.store,
            partition(),
            lab.pool.token(),
            T + 100,
            true,
            false,
            8192,
        )
        .await
        .unwrap();
        assert_eq!(scan2.max_keys, 32);
        assert_eq!(scan2.live.len(), 1);
        assert_eq!(scan2.live[0].keys.len(), 8);
        let (mut s2, mut p2) = pair(&lab).await;
        let (res2, ()) = tokio::join!(
            s2.catch_up(
                &mut scan2,
                &lab.store,
                Limits {
                    slots: 5,
                    bytes: 8192,
                    page: 256,
                    suspect_cap: None,
                },
                &lab,
                &input,
            ),
            async {
                while let Some(Ok(msg)) = p2.next().await {
                    match msg {
                        Message::Ping(_) => break,
                        Message::Text(text) => {
                            let req = parse(text.as_bytes()).unwrap();
                            if req[0] == "REQ" {
                                send(&mut p2, json!(["EOSE", req[1]])).await;
                            }
                        }
                        _ => {}
                    }
                }
                p2.flush().await.unwrap();
            }
        );
        res2.unwrap();
        assert_eq!(s2.state(), State::Live);
        assert_eq!(scan2.checkpoint, Some(T + 100));
    }

    // Subcase C: refusal of the only singleton fails closed into Backoff.
    {
        let lab = Lab::new();
        let k0 = [0x20; 32];
        let mut scan = Scan::begin(
            &lab.store,
            Partition {
                relay: "wss://relay.example/".into(),
                keys: vec![k0],
                mode: ConnectorMode::Direct,
                generation: 1,
                key_mode: "pair".into(),
            },
            lab.pool.token(),
            T,
            true,
            false,
            8192,
        )
        .await
        .unwrap();
        let (mut s, mut p) = pair(&lab).await;
        let input = lab.input();
        let (res, ()) = tokio::join!(
            s.catch_up(
                &mut scan,
                &lab.store,
                Limits {
                    slots: 4,
                    bytes: 8192,
                    page: 256,
                    suspect_cap: None,
                },
                &lab,
                &input,
            ),
            async {
                let req = read(&mut p).await;
                send(&mut p, json!(["CLOSED", req[1], "blocked:"])).await;
            }
        );
        assert!(res.is_err());
        assert_eq!(s.state(), State::Backoff);
        assert_eq!(scan.unavailable, vec![k0]);
        assert_eq!(scan.checkpoint, None);
        assert_eq!(scan.max_keys, 32);
    }

    // Subcase D: live refusal switches to constrained mode and learns max_keys across turns.
    {
        let lab = Lab::new();
        let keys: Vec<Key> = (0..4).map(|i| [0x30 + i; 32]).collect();
        let partition = || Partition {
            relay: "wss://relay.example/".into(),
            keys: keys.clone(),
            mode: ConnectorMode::Direct,
            generation: 1,
            key_mode: "pair".into(),
        };
        let input = lab.input();
        let mut learned = 0;
        for turn in 0..3u64 {
            let mut scan = Scan::begin(
                &lab.store,
                partition(),
                lab.pool.token(),
                T + turn * 10,
                true,
                false,
                8192,
            )
            .await
            .unwrap();
            let (mut s, mut p) = pair(&lab).await;
            let (res, ()) = tokio::join!(
                s.catch_up(
                    &mut scan,
                    &lab.store,
                    Limits {
                        slots: 2,
                        bytes: 8192,
                        page: 256,
                        suspect_cap: None,
                    },
                    &lab,
                    &input,
                ),
                async {
                    let mut l_small = read(&mut p).await;
                    if turn < 2 {
                        assert_eq!(l_small[2]["#p"].as_array().unwrap().len(), 4);
                        send(
                            &mut p,
                            json!(["CLOSED", l_small[1], "restricted: max 2 keys"]),
                        )
                        .await;
                        l_small = read(&mut p).await;
                    }
                    assert!(l_small[2].get("until").is_none());
                    assert_eq!(l_small[2]["#p"].as_array().unwrap().len(), 2);
                    send(&mut p, json!(["EOSE", l_small[1]])).await;

                    let h = read(&mut p).await;
                    assert!(h[2].get("until").is_some());
                    let h_len = h[2]["#p"].as_array().unwrap().len();
                    if h_len > 2 {
                        assert_eq!(turn, 0);
                        send(&mut p, json!(["CLOSED", h[1], "restricted: max 2 keys"])).await;
                    } else {
                        assert!(turn > 0);
                        send(&mut p, json!(["EOSE", h[1]])).await;
                        assert_eq!(read(&mut p).await, json!(["CLOSE", h[1]]));
                    }
                }
            );
            assert!(res.is_err());
            assert_eq!(s.state(), State::Degraded);
            assert_eq!(scan.checkpoint, None);
            learned = scan.max_keys;
        }
        assert_eq!(learned, 2);

        let scan4 = Scan::begin(
            &lab.store,
            partition(),
            lab.pool.token(),
            T + 30,
            true,
            false,
            8192,
        )
        .await
        .unwrap();
        assert_eq!(scan4.max_keys, 2);
        assert_eq!(scan4.live.len(), 2);
        assert!(scan4.live.iter().all(|page| page.keys.len() == 2));
        assert!(scan4.pending.iter().all(|page| page.keys.len() == 2));
    }
}

mod relay_audit;

async fn two_key_scan(lab: &Lab, now: u64) -> Scan {
    Scan::begin(
        &lab.store,
        Partition {
            relay: "wss://relay.example/".into(),
            keys: vec![[1; 32], [2; 32]],
            mode: ConnectorMode::Direct,
            generation: 1,
            key_mode: "pair".into(),
        },
        lab.pool.token(),
        now,
        true,
        false,
        8192,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn live_split_retries_the_unaccepted_half_first() -> Result<()> {
    let lab = Lab::new();
    let mut scan = two_key_scan(&lab, T).await;
    scan.live_refused(&lab.store, 0).await?;
    assert_eq!(scan.live[0].keys, vec![[1; 32]]);
    assert_eq!(scan.live[1].keys, vec![[2; 32]]);
    scan.live_accepted(&lab.store, 0).await?;

    let mut next = two_key_scan(&lab, T + 1).await;
    next.live_refused(&lab.store, 0).await?;
    assert_eq!(next.live[0].keys, vec![[2; 32]]);
    assert_eq!(next.live[1].keys, vec![[1; 32]]);
    Ok(())
}

#[test]
fn old_shared_limit_no_longer_narrows_live() -> Result<()> {
    let mut old = serde_json::to_value(Scan::default())?;
    let fields = old.as_object_mut().unwrap();
    fields.remove("live_max_keys");
    fields.remove("history_max_keys");
    old["max_keys"] = json!(1);
    old["checkpoint"] = json!(T);
    old["cursor"] = json!(3);
    let scan: Scan = serde_json::from_value(old)?;
    assert_eq!(scan.checkpoint, Some(T));
    assert_eq!(scan.cursor, 3);
    assert_eq!(scan.max_keys, 32);
    // The old shared value was the lower of both sides: never too wide for history.
    assert_eq!(serde_json::to_value(scan)?["history_max_keys"], 1);
    Ok(())
}

#[tokio::test]
async fn rate_limiting_does_not_split_live_or_history_filters() {
    for (history, reason) in [
        (false, "rate-limited: slow down"),
        (true, "rate-limited: slow down"),
        (false, "error: too many concurrent REQs"),
        (true, "error: too many concurrent REQs"),
        (false, "error: too many concurrent subscriptions"),
    ] {
        let lab = Lab::new();
        let mut scan = two_key_scan(&lab, T).await;
        let (mut s, mut p) = pair(&lab).await;
        let (result, ()) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
            if history {
                live(&mut p).await;
            }
            let req = read(&mut p).await;
            send(&mut p, json!(["CLOSED", req[1], reason])).await;
        });
        assert_eq!(result.unwrap_err().to_string(), "read rate limited");
        assert_eq!(scan.live.len(), 1);
        assert_eq!(scan.pending.len(), 1);
        assert_eq!(scan.max_keys, 32);
    }
}

#[tokio::test]
async fn a_new_run_can_learn_a_lower_live_limit() -> Result<()> {
    let lab = Lab::new();
    let mut scan = two_key_scan(&lab, T).await;
    scan.live_accepted(&lab.store, 0).await?;
    let mut scan = two_key_scan(&lab, T + 1).await;
    scan.live_refused(&lab.store, 0).await?;
    scan.live_accepted(&lab.store, 0).await?;
    scan.live_accepted(&lab.store, 1).await?;
    assert_eq!(scan.max_keys, 1);
    assert_eq!(scan.pending.len(), 1);
    let mut next = two_key_scan(&lab, T + 2).await;
    assert_eq!(next.live.len(), 2);
    assert_eq!(next.pending[0].keys.len(), 2);
    next.rotate(&lab.store).await?;
    next.restart(&lab.store, T + 3, 8192).await?;
    assert_eq!(next.live[0].keys, vec![[2; 32]]);
    assert_eq!(next.pending[0].keys.len(), 2);
    Ok(())
}

#[tokio::test]
async fn history_can_have_a_lower_limit_than_live() -> Result<()> {
    let lab = Lab::new();
    let mut scan = two_key_scan(&lab, T).await;
    scan.live_accepted(&lab.store, 0).await?;
    scan.refused(&lab.store).await?;
    for _ in 0..2 {
        scan.page_done(&lab.store, 0, 256, false).await?;
    }
    let mut next = two_key_scan(&lab, T + 1).await;
    assert_eq!(next.pending.len(), 2);
    assert_eq!(next.live[0].keys.len(), 2);
    next.rotate(&lab.store).await?;
    next.restart(&lab.store, T + 2, 8192).await?;
    assert_eq!(next.pending[0].keys, vec![[2; 32]]);
    assert_eq!(next.live[0].keys.len(), 2);
    Ok(())
}

#[tokio::test]
async fn singleton_live_refusal_ends_the_turn_with_an_error() {
    let lab = Lab::new();
    let mut scan = lab.scan(T).await;
    scan.max_keys = 1;
    let (mut s, mut p) = pair(&lab).await;
    let (result, sent) = tokio::join!(lab.run(&mut s, &mut scan, 256), async {
        let req = read(&mut p).await;
        let sent = tokio::time::Instant::now();
        send(&mut p, json!(["CLOSED", req[1], "restricted: blocked"])).await;
        sent
    });
    assert!(result.is_err());
    // No pause after the last page: the turn ends at once.
    assert!(sent.elapsed() < Duration::from_secs(1));
}
