//! Baseline reproduction and measurement tests for E-118 and E-126 slow BLE link bugs.
use super::*;
use crate::protected::{AdapterAttach, AdapterRole};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::Instant;

async fn start_ble_peer(peer: &mut Peer, contacts: &[&Peer]) {
    let config = Config {
        name: peer.name.clone(),
        identity: peer.dir.0.join("identity.json"),
        control_socket: peer.dir.0.join("control.sock"),
        listen: peer.addr,
        relay: true,
        contacts: contacts.iter().map(|p| p.key).collect(),
        routes: Vec::new(),
        links: Vec::new(),
        discovery: true,
        powered: false,
        mailbox: None,
        pickup: None,
        mailbox_route: None,
        mailbox_route_contacts: Vec::new(),
        feeds: None,
        forward_secrecy: true,
        strict_contacts: Vec::new(),

        public_relay: false,
        adapter_socket: Some(peer.dir.0.join("adapter.sock")),
        nearby: false,
    };
    let events = peer.events.clone();
    peer.node = Some(
        Node::start(config, Arc::new(move |v| events.lock().unwrap().push(v)))
            .await
            .unwrap(),
    );
}

type Trace = Arc<Mutex<Vec<(Instant, &'static str, usize)>>>;

struct SlowPipe {
    a_to_b_bytes: Arc<AtomicUsize>,
    b_to_a_bytes: Arc<AtomicUsize>,
    a_to_b_delivered: Arc<AtomicUsize>,
    b_to_a_delivered: Arc<AtomicUsize>,
    a_to_b_peak_backlog: Arc<AtomicUsize>,
    b_to_a_peak_backlog: Arc<AtomicUsize>,
    rate_a_to_b: Arc<AtomicU64>,
    rate_b_to_a: Arc<AtomicU64>,
    trace: Option<Trace>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl SlowPipe {
    fn set_rate(&self, bps: u64) {
        self.rate_a_to_b.store(bps, Ordering::Relaxed);
        self.rate_b_to_a.store(bps, Ordering::Relaxed);
    }

    fn reset_peaks(&self) {
        self.a_to_b_peak_backlog.store(0, Ordering::Relaxed);
        self.b_to_a_peak_backlog.store(0, Ordering::Relaxed);
    }

    fn total_bytes(&self) -> usize {
        self.a_to_b_bytes.load(Ordering::Relaxed) + self.b_to_a_bytes.load(Ordering::Relaxed)
    }

    fn snap(&self) -> (usize, usize) {
        (
            self.a_to_b_bytes.load(Ordering::Relaxed),
            self.b_to_a_bytes.load(Ordering::Relaxed),
        )
    }

    fn clear_trace(&self) {
        if let Some(t) = &self.trace {
            t.lock().unwrap().clear();
        }
    }

    fn take_trace(&self) -> Vec<(Instant, &'static str, usize)> {
        self.trace
            .as_ref()
            .map(|t| std::mem::take(&mut *t.lock().unwrap()))
            .unwrap_or_default()
    }

    fn abort(self) {
        for task in self.tasks {
            task.abort();
        }
    }
}

/// Connect two peers over their `adapter.sock` as a Bluetooth link, with a buffered rate-limited
/// pipe (simulating LocalSocket + Android L2CAP TX queue). `rate_bps == 0` means unlimited speed.
async fn slow_kind_pipe(
    a: &Peer,
    b: &Peer,
    slot: &str,
    kind: DiscoveryLinkKind,
    with_trace: bool,
) -> SlowPipe {
    slow_kind_pipe_roles(a, b, slot, kind, with_trace, true).await
}

async fn slow_kind_pipe_roles(
    a: &Peer,
    b: &Peer,
    slot: &str,
    kind: DiscoveryLinkKind,
    with_trace: bool,
    a_initiates: bool,
) -> SlowPipe {
    let connect = |peer: &Peer, role: AdapterRole| {
        let path = peer.dir.0.join("adapter.sock");
        let slot = slot.to_owned();
        async move {
            let mut stream = UnixStream::connect(path).await.unwrap();
            let body = serde_json::to_vec(&AdapterAttach {
                adapter: 1,
                role,
                kind,
                slot,
                expected_peer: None,
                transport: None,
            })
            .unwrap();
            stream.write_u32(body.len() as u32).await.unwrap();
            stream.write_all(&body).await.unwrap();
            stream
        }
    };
    let (left_role, right_role) = if a_initiates {
        (AdapterRole::Initiator, AdapterRole::Responder)
    } else {
        (AdapterRole::Responder, AdapterRole::Initiator)
    };
    let left = connect(a, left_role).await;
    let right = connect(b, right_role).await;
    let (left_rd, left_wr) = left.into_split();
    let (right_rd, right_wr) = right.into_split();

    let a_to_b_bytes = Arc::new(AtomicUsize::new(0));
    let b_to_a_bytes = Arc::new(AtomicUsize::new(0));
    let a_to_b_delivered = Arc::new(AtomicUsize::new(0));
    let b_to_a_delivered = Arc::new(AtomicUsize::new(0));
    let a_to_b_peak_backlog = Arc::new(AtomicUsize::new(0));
    let b_to_a_peak_backlog = Arc::new(AtomicUsize::new(0));
    let rate_a_to_b = Arc::new(AtomicU64::new(0));
    let rate_b_to_a = Arc::new(AtomicU64::new(0));
    let trace: Option<Trace> = with_trace.then(Arc::default);

    let spawn_dir = |mut rd: tokio::net::unix::OwnedReadHalf,
                     mut wr: tokio::net::unix::OwnedWriteHalf,
                     dir_label: &'static str,
                     bytes_out: Arc<AtomicUsize>,
                     delivered_out: Arc<AtomicUsize>,
                     peak_out: Arc<AtomicUsize>,
                     rate: Arc<AtomicU64>,
                     trace: Option<Trace>| {
        let queue = Arc::new(Mutex::new(VecDeque::<u8>::new()));
        let wake = Arc::new(Notify::new());
        let q_rd = queue.clone();
        let w_rd = wake.clone();
        let reader = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = rd.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                bytes_out.fetch_add(n, Ordering::Relaxed);
                if let Some(t) = &trace {
                    t.lock().unwrap().push((Instant::now(), dir_label, n));
                }
                let len = {
                    let mut q = q_rd.lock().unwrap();
                    q.extend(&buf[..n]);
                    q.len()
                };
                peak_out.fetch_max(len, Ordering::Relaxed);
                w_rd.notify_one();
            }
        });
        let writer = tokio::spawn(async move {
            // Drain in small 250-byte BLE-sized chunks at `rate_bps` (or full speed when 0).
            const CHUNK: usize = 250;
            loop {
                let chunk: Vec<u8> = {
                    let mut q = queue.lock().unwrap();
                    let bps = rate.load(Ordering::Relaxed);
                    let take = if bps == 0 {
                        q.len().min(4096)
                    } else {
                        q.len().min(CHUNK)
                    };
                    q.drain(..take).collect()
                };
                if chunk.is_empty() {
                    wake.notified().await;
                    continue;
                }
                let bps = rate.load(Ordering::Relaxed);
                if let Some(delay_us) = (chunk.len() as u64)
                    .saturating_mul(1_000_000)
                    .checked_div(bps)
                {
                    sleep(Duration::from_micros(delay_us.max(1_000))).await;
                }
                if wr.write_all(&chunk).await.is_err() {
                    break;
                }
                delivered_out.fetch_add(chunk.len(), Ordering::Relaxed);
            }
        });
        (reader, writer)
    };

    let (r1, w1) = spawn_dir(
        left_rd,
        right_wr,
        "a->b",
        a_to_b_bytes.clone(),
        a_to_b_delivered.clone(),
        a_to_b_peak_backlog.clone(),
        rate_a_to_b.clone(),
        trace.clone(),
    );
    let (r2, w2) = spawn_dir(
        right_rd,
        left_wr,
        "b->a",
        b_to_a_bytes.clone(),
        b_to_a_delivered.clone(),
        b_to_a_peak_backlog.clone(),
        rate_b_to_a.clone(),
        trace.clone(),
    );

    SlowPipe {
        a_to_b_bytes,
        b_to_a_bytes,
        a_to_b_delivered,
        b_to_a_delivered,
        a_to_b_peak_backlog,
        b_to_a_peak_backlog,
        rate_a_to_b,
        rate_b_to_a,
        trace,
        tasks: vec![r1, w1, r2, w2],
    }
}

async fn slow_ble_pipe(a: &Peer, b: &Peer, slot: &str, with_trace: bool) -> SlowPipe {
    slow_kind_pipe(a, b, slot, DiscoveryLinkKind::Ble, with_trace).await
}

async fn wait_quiet(pipe: &SlowPipe, quiet_for: Duration, max_wait: Duration) {
    let deadline = Instant::now() + max_wait;
    let mut last = (
        pipe.a_to_b_bytes.load(Ordering::Relaxed),
        pipe.b_to_a_bytes.load(Ordering::Relaxed),
        pipe.a_to_b_delivered.load(Ordering::Relaxed),
        pipe.b_to_a_delivered.load(Ordering::Relaxed),
    );
    let mut quiet_since = Instant::now();
    while Instant::now() < deadline {
        sleep(Duration::from_millis(20)).await;
        let cur = (
            pipe.a_to_b_bytes.load(Ordering::Relaxed),
            pipe.b_to_a_bytes.load(Ordering::Relaxed),
            pipe.a_to_b_delivered.load(Ordering::Relaxed),
            pipe.b_to_a_delivered.load(Ordering::Relaxed),
        );
        if cur != last {
            last = cur;
            quiet_since = Instant::now();
        } else if quiet_since.elapsed() >= quiet_for {
            return;
        }
    }
}

/// Send one text and wait for its receipt, so both sides have used the route before the test.
async fn prime_route(a: &Peer, b: &Peer) {
    let id = queue_text_sized(a, b.id, "prime".into())
        .await
        .expect("prime queued");
    wait_delivered(a, id, Duration::from_secs(15)).await;
}

async fn setup_pair(slot: &str, with_trace: bool) -> (Peer, Peer, SlowPipe) {
    let (mut a, mut b) = (Peer::new("A_slow"), Peer::new("B_slow"));
    start_ble_peer(&mut b, &[&a]).await;
    start_ble_peer(&mut a, &[&b]).await;
    let pipe = slow_ble_pipe(&a, &b, slot, with_trace).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    timeout(Duration::from_secs(15), async {
        while a.node().status()["hello_received"] == 0 || b.node().status()["hello_received"] == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("hellos exchanged");
    prime_route(&a, &b).await;
    wait_quiet(&pipe, Duration::from_millis(500), Duration::from_secs(5)).await;
    (a, b, pipe)
}

async fn queue_text_sized(a: &Peer, to: NodeId, text: String) -> Result<Uuid, String> {
    let reply = a
        .node()
        .request(Request::Queue {
            to,
            message: text,
            ttl_ms: 600_000,
            channel: None,
            reply: None,
        })
        .await;
    if reply.ok {
        Ok(serde_json::from_value(reply.result.unwrap()["message_id"].clone()).unwrap())
    } else {
        Err(reply.error.unwrap_or_else(|| "unknown error".into()))
    }
}

fn make_512(index: usize) -> String {
    let prefix = format!("piece-{index:02}:");
    let text = format!("{prefix}{}", "x".repeat(512 - prefix.len()));
    assert_eq!(text.len(), 512);
    text
}

fn is_delivered(a: &Peer, id: Uuid) -> bool {
    let id_str = id.to_string();
    a.node().state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["message_id"] == id_str && e["state"] == "delivered")
}

async fn wait_delivered(a: &Peer, id: Uuid, max_wait: Duration) {
    timeout(max_wait, async {
        while !is_delivered(a, id) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("message {id} not delivered in {max_wait:?}"));
}

fn route_summary(peer: &Peer, dest: NodeId) -> String {
    let Some(rt) = peer.node().state.discovery.as_ref() else {
        return "no_discovery".into();
    };
    let path = rt.engine.lock().unwrap().path(dest);
    match path {
        None => "none".into(),
        Some(p) => {
            let slot = rt
                .target(p.link)
                .map(|(_, label)| label)
                .unwrap_or_else(|| format!("link({})", p.link.0));
            format!("{slot} hops=({},{})", p.hops.0, p.hops.1)
        }
    }
}

fn format_bursts(trace: &[(Instant, &'static str, usize)]) -> String {
    if trace.is_empty() {
        return "[]".into();
    }
    let t0 = trace[0].0;
    let mut bursts: Vec<(u128, &'static str, usize)> = Vec::new();
    for &(ts, dir, n) in trace {
        let ms = ts.duration_since(t0).as_millis();
        if let Some(last) = bursts.last_mut()
            && last.1 == dir
            && ms.saturating_sub(last.0) <= 20
        {
            last.2 += n;
        } else {
            bursts.push((ms, dir, n));
        }
    }
    let parts: Vec<String> = bursts
        .iter()
        .map(|(ms, dir, n)| format!("{dir}:{n}B@{ms}ms"))
        .collect();
    format!("[{}]", parts.join(", "))
}

fn pct(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[derive(Default)]
struct EventSnap {
    originated: usize,
    route_invalidated: usize,
    route_found: usize,
    receipt_request_sent: usize,
    redelivery_sent: usize,
    b_received: usize,
    b_duplicates: u64,
    c_forwarded: u64,
}

impl EventSnap {
    fn take(a: &Peer, b: &Peer, c: Option<&Peer>) -> Self {
        Self {
            originated: a.events_named("originated").len(),
            route_invalidated: a.events_named("route_invalidated").len(),
            route_found: a.events_named("route_found").len(),
            receipt_request_sent: a.events_named("receipt_request_sent").len(),
            redelivery_sent: a.events_named("redelivery_sent").len(),
            b_received: b.events_named("text_received").len(),
            b_duplicates: b.node().status()["duplicates"].as_u64().unwrap(),
            c_forwarded: c
                .map(|p| p.node().status()["forwarded"].as_u64().unwrap())
                .unwrap_or(0),
        }
    }
}

fn read_outbox_packet(a: &Peer, id: Uuid) -> Envelope {
    let raw = fs::read(a.dir.0.join("control.sock.outbox.json")).unwrap();
    let doc: Value = serde_json::from_slice(&raw).unwrap();
    let id_str = id.to_string();
    let entry = doc["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["message_id"] == id_str || e["packet"]["id"] == id_str)
        .expect("outbox entry not found");
    serde_json::from_value(entry["packet"].clone()).unwrap()
}

/// Measurement 1: exact protected BLE wire bytes per frame type.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_wire_sizes() {
    let (mut a, mut b, pipe) = setup_pair("ble:wiresize", true).await;
    // Also check node's steady-state quietness before measuring.
    eprintln!(
        "WIRE_SETUP route_a_to_b={} forward_secrecy={} powered=false",
        route_summary(&a, b.id),
        a.node().status()["forward_secrecy"]
    );

    // 1. Short text ("hello 01") first-flight + Receipt back.
    wait_quiet(&pipe, Duration::from_millis(400), Duration::from_secs(3)).await;
    pipe.clear_trace();
    let before = pipe.snap();
    let id_short = queue_text_sized(&a, b.id, "hello 01".into()).await.unwrap();
    wait_delivered(&a, id_short, Duration::from_secs(5)).await;
    wait_quiet(&pipe, Duration::from_millis(300), Duration::from_secs(3)).await;
    let after = pipe.snap();
    let trace = pipe.take_trace();
    eprintln!(
        "WIRE short_text(\"hello 01\"): a_to_b={} b_to_a={} total={} bursts={}",
        after.0 - before.0,
        after.1 - before.1,
        (after.0 - before.0) + (after.1 - before.1),
        format_bursts(&trace)
    );

    // 2. 512-byte text first-flight + Receipt back.
    pipe.clear_trace();
    let before = pipe.snap();
    let id_512 = queue_text_sized(&a, b.id, make_512(0)).await.unwrap();
    wait_delivered(&a, id_512, Duration::from_secs(5)).await;
    wait_quiet(&pipe, Duration::from_millis(300), Duration::from_secs(3)).await;
    let after = pipe.snap();
    let trace = pipe.take_trace();
    eprintln!(
        "WIRE text_512: a_to_b={} b_to_a={} total={} bursts={}",
        after.0 - before.0,
        after.1 - before.1,
        (after.0 - before.0) + (after.1 - before.1),
        format_bursts(&trace)
    );

    // 3. Actual ReceiptRequest (query) + Receipt back on an intact route.
    // Drop only the first receipt at B so B saves the message and answers the ReceiptRequest.
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(30_000);
    let rx_base = b.events_named("text_received").len();
    *b.node().state.crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
    let id_query = queue_text_sized(&a, b.id, "query-01".into()).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while b.events_named("text_received").len() == rx_base {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B received query-01");
    wait_quiet(&pipe, Duration::from_millis(300), Duration::from_secs(2)).await;
    // Mark Unconfirmed via outbox API without running Input::Invalidate, then call recover_receipt.
    a.node().state.outbox.lock().unwrap().set_receipt_wait_ms(1);
    let now_q = outbox::now_ms().unwrap();
    a.node().state.outbox.lock().unwrap().ready(now_q).unwrap();
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(30_000);
    // Measure exact ReceiptRequest + Receipt back directly via recover_receipt on the intact route.
    let q_base = a.events_named("receipt_request_sent").len();
    pipe.clear_trace();
    let before = pipe.snap();
    a.node()
        .state
        .recover_receipt(b.id, id_query, pathweft_core::DEFAULT_HOPS, now_q, None)
        .await
        .unwrap();
    wait_delivered(&a, id_query, Duration::from_secs(5)).await;
    wait_quiet(&pipe, Duration::from_millis(300), Duration::from_secs(3)).await;
    let after = pipe.snap();
    let trace = pipe.take_trace();
    eprintln!(
        "WIRE receipt_request+receipt (intact route): a_to_b={} b_to_a={} total={} queries={} bursts={}",
        after.0 - before.0,
        after.1 - before.1,
        (after.0 - before.0) + (after.1 - before.1),
        a.events_named("receipt_request_sent").len() - q_base,
        format_bursts(&trace)
    );

    // 4. Actual Redelivery of a short text ("hello 02") + Receipt back on an intact route.
    let rx_base = b.events_named("text_received").len();
    *b.node().state.crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
    let id_rs = queue_text_sized(&a, b.id, "hello 02".into()).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while b.events_named("text_received").len() == rx_base {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B received hello 02");
    wait_quiet(&pipe, Duration::from_millis(300), Duration::from_secs(2)).await;
    let short_env = read_outbox_packet(&a, id_rs);
    a.node().state.outbox.lock().unwrap().set_receipt_wait_ms(1);
    let now_rs = outbox::now_ms().unwrap();
    a.node().state.outbox.lock().unwrap().ready(now_rs).unwrap();
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(30_000);
    let r_base = a.events_named("redelivery_sent").len();
    pipe.clear_trace();
    let before = pipe.snap();
    a.node()
        .state
        .redeliver(b.id, id_rs, short_env.clone(), now_rs, None)
        .await
        .unwrap();
    wait_delivered(&a, id_rs, Duration::from_secs(5)).await;
    wait_quiet(&pipe, Duration::from_millis(300), Duration::from_secs(3)).await;
    let after = pipe.snap();
    let trace = pipe.take_trace();
    eprintln!(
        "WIRE redelivery_short(\"hello 02\")+receipt (env_json={}B): a_to_b={} b_to_a={} total={} redeliveries={} bursts={}",
        serde_json::to_vec(&short_env).unwrap().len(),
        after.0 - before.0,
        after.1 - before.1,
        (after.0 - before.0) + (after.1 - before.1),
        a.events_named("redelivery_sent").len() - r_base,
        format_bursts(&trace)
    );

    // 5. Actual Redelivery of a 512-byte text + Receipt back on an intact route.
    let rx_base = b.events_named("text_received").len();
    *b.node().state.crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
    let id_r512 = queue_text_sized(&a, b.id, make_512(1)).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while b.events_named("text_received").len() == rx_base {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B received 512B text");
    wait_quiet(&pipe, Duration::from_millis(300), Duration::from_secs(2)).await;
    let env_512 = read_outbox_packet(&a, id_r512);
    a.node().state.outbox.lock().unwrap().set_receipt_wait_ms(1);
    let now_r512 = outbox::now_ms().unwrap();
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .ready(now_r512)
        .unwrap();
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(30_000);
    let r_base = a.events_named("redelivery_sent").len();
    pipe.clear_trace();
    let before = pipe.snap();
    a.node()
        .state
        .redeliver(b.id, id_r512, env_512.clone(), now_r512, None)
        .await
        .unwrap();
    wait_delivered(&a, id_r512, Duration::from_secs(5)).await;
    wait_quiet(&pipe, Duration::from_millis(300), Duration::from_secs(3)).await;
    let after = pipe.snap();
    let trace = pipe.take_trace();
    eprintln!(
        "WIRE redelivery_512+receipt (env_json={}B): a_to_b={} b_to_a={} total={} redeliveries={} bursts={}",
        serde_json::to_vec(&env_512).unwrap().len(),
        after.0 - before.0,
        after.1 - before.1,
        (after.0 - before.0) + (after.1 - before.1),
        a.events_named("redelivery_sent").len() - r_base,
        format_bursts(&trace)
    );

    // 6. Baseline first-recovery behavior via timer (Input::Invalidate -> Want -> Req/Route -> Redelivery).
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(800);
    let q_base = a.events_named("receipt_request_sent").len();
    let r_base = a.events_named("redelivery_sent").len();
    let rf_base = a.events_named("route_found").len();
    let rx_base = b.events_named("text_received").len();
    *b.node().state.crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
    let id_timer = queue_text_sized(&a, b.id, "timer-01".into()).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while b.events_named("text_received").len() == rx_base {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B received timer-01");
    wait_quiet(&pipe, Duration::from_millis(250), Duration::from_secs(2)).await;
    pipe.clear_trace();
    let before = pipe.snap();
    wait_delivered(&a, id_timer, Duration::from_secs(6)).await;
    wait_quiet(&pipe, Duration::from_millis(300), Duration::from_secs(3)).await;
    let after = pipe.snap();
    let trace = pipe.take_trace();
    eprintln!(
        "WIRE timer_first_recovery(\"timer-01\"): a_to_b={} b_to_a={} total={} queries={} redeliveries={} route_found={} bursts={}",
        after.0 - before.0,
        after.1 - before.1,
        (after.0 - before.0) + (after.1 - before.1),
        a.events_named("receipt_request_sent").len() - q_base,
        a.events_named("redelivery_sent").len() - r_base,
        a.events_named("route_found").len() - rf_base,
        format_bursts(&trace)
    );

    // 7. Same timer_first_recovery for 512-byte text.
    let q_base = a.events_named("receipt_request_sent").len();
    let r_base = a.events_named("redelivery_sent").len();
    let rf_base = a.events_named("route_found").len();
    let rx_base = b.events_named("text_received").len();
    *b.node().state.crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
    let id_timer512 = queue_text_sized(&a, b.id, make_512(2)).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while b.events_named("text_received").len() == rx_base {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B received timer-512");
    wait_quiet(&pipe, Duration::from_millis(250), Duration::from_secs(2)).await;
    pipe.clear_trace();
    let before = pipe.snap();
    wait_delivered(&a, id_timer512, Duration::from_secs(6)).await;
    wait_quiet(&pipe, Duration::from_millis(300), Duration::from_secs(3)).await;
    let after = pipe.snap();
    let trace = pipe.take_trace();
    eprintln!(
        "WIRE timer_first_recovery(512B): a_to_b={} b_to_a={} total={} queries={} redeliveries={} route_found={} bursts={}",
        after.0 - before.0,
        after.1 - before.1,
        (after.0 - before.0) + (after.1 - before.1),
        a.events_named("receipt_request_sent").len() - q_base,
        a.events_named("redelivery_sent").len() - r_base,
        a.events_named("route_found").len() - rf_base,
        format_bursts(&trace)
    );

    pipe.abort();
    a.stop().await;
    b.stop().await;
}

async fn run_e118_case(label: &str, rate_bps: u64, receipt_wait_ms: u64, max_wait: Duration) {
    let (mut a, mut b, pipe) = setup_pair(&format!("ble:{label}"), false).await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(receipt_wait_ms);
    let base_bytes = pipe.snap();
    pipe.reset_peaks();
    let base_ev = EventSnap::take(&a, &b, None);
    let base_redel_len = a.events_named("redelivery_sent").len();

    pipe.set_rate(rate_bps);
    let start = Instant::now();
    let mut ids = Vec::new();
    for i in 0..9 {
        ids.push(queue_text_sized(&a, b.id, make_512(i)).await.unwrap());
    }

    let mut delivered_at: Vec<Option<Duration>> = vec![None; 9];
    while start.elapsed() < max_wait && delivered_at.iter().any(Option::is_none) {
        let entries = a.node().state.outbox.lock().unwrap().list()["entries"]
            .as_array()
            .unwrap()
            .clone();
        for (i, id) in ids.iter().enumerate() {
            if delivered_at[i].is_none()
                && entries
                    .iter()
                    .any(|e| e["message_id"] == id.to_string() && e["state"] == "delivered")
            {
                delivered_at[i] = Some(start.elapsed());
            }
        }
        sleep(Duration::from_millis(50)).await;
    }

    let end_bytes = pipe.snap();
    let a_to_b = end_bytes.0 - base_bytes.0;
    let b_to_a = end_bytes.1 - base_bytes.1;
    let peak_a_to_b = pipe.a_to_b_peak_backlog.load(Ordering::Relaxed);
    let peak_b_to_a = pipe.b_to_a_peak_backlog.load(Ordering::Relaxed);
    let end_ev = EventSnap::take(&a, &b, None);

    let redel_events = a.events_named("redelivery_sent");
    let mut copies_per_text: HashMap<String, usize> =
        ids.iter().map(|id| (id.to_string(), 1)).collect();
    for ev in &redel_events[base_redel_len..] {
        if let Some(mid) = ev["details"]["message_id"].as_str()
            && let Some(cnt) = copies_per_text.get_mut(mid)
        {
            *cnt += 1;
        }
    }
    let total_copies: usize = copies_per_text.values().sum();
    let max_copies = copies_per_text.values().copied().max().unwrap_or(0);
    let avg_copies = total_copies as f64 / ids.len() as f64;

    let done_count = delivered_at.iter().filter(|d| d.is_some()).count();
    let times: Vec<String> = delivered_at
        .iter()
        .map(|d| d.map_or_else(|| "pending".into(), |t| format!("{:.2}s", t.as_secs_f64())))
        .collect();
    let per_text_copies: Vec<usize> = ids
        .iter()
        .map(|id| copies_per_text[&id.to_string()])
        .collect();

    let final_entries = a.node().state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .clone();
    let mut sum_queries = 0u64;
    let mut sum_redel = 0u64;
    let mut err_summary = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let id_str = id.to_string();
        if let Some(e) = final_entries.iter().find(|e| e["message_id"] == id_str) {
            let q = e["receipt_queries"].as_u64().unwrap_or(0);
            let r = e["redeliveries"].as_u64().unwrap_or(0);
            sum_queries += q;
            sum_redel += r;
            if q > 0 || r > 0 || e["last_error"].is_string() {
                err_summary.push(format!(
                    "{i}(q={q},r={r},err={},qerr={})",
                    e["last_error"], e["last_query_error"]
                ));
            }
        }
    }

    eprintln!(
        "E118[{label}] rate_bps={rate_bps} receipt_wait_ms={receipt_wait_ms} \
delivered={done_count}/9 elapsed={:.2}s route_end={} \
a_to_b_bytes={a_to_b} b_to_a_bytes={b_to_a} \
peak_backlog_bytes={peak_a_to_b} (b->a peak={peak_b_to_a}) \
originated={} route_invalidated={} route_found={} \
receipt_request_sent={} redelivery_sent={} \
outbox_q={sum_queries} outbox_r={sum_redel} \
copies_avg={avg_copies:.2} copies_max={max_copies} copies_each={per_text_copies:?} \
b_received={} b_duplicates={} \
times={times:?} \
entry_errs=[{}]",
        start.elapsed().as_secs_f64(),
        route_summary(&a, b.id),
        end_ev.originated - base_ev.originated,
        end_ev.route_invalidated - base_ev.route_invalidated,
        end_ev.route_found - base_ev.route_found,
        end_ev.receipt_request_sent - base_ev.receipt_request_sent,
        end_ev.redelivery_sent - base_ev.redelivery_sent,
        end_ev.b_received - base_ev.b_received,
        end_ev.b_duplicates - base_ev.b_duplicates,
        err_summary.join(", "),
    );

    pipe.abort();
    a.stop().await;
    b.stop().await;
}

/// Measurement 2: E-118 baseline reproduction (real-scale 1.5 KB/s and 10x-scaled 15 KB/s).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn repro_e118_baseline() {
    run_e118_case("10x_15000bps", 15_000, 1_000, Duration::from_secs(20)).await;
    run_e118_case("real_1500bps", 1_500, 10_000, Duration::from_secs(90)).await;
}

struct CaseBConfig {
    label: &'static str,
    total_texts: usize,
    send_interval: Duration,
    receipt_wait_ms: u64,
    phase1_ab_bps: u64,
    phase1_ac_bps: u64,
    phase1_bc_bps: u64,
    switch_at: usize,
    phase2_ab_bps: u64,
    phase2_ac_bps: u64,
    phase2_bc_bps: u64,
    settle_timeout: Duration,
}

async fn setup_triangle() -> (Peer, Peer, Peer, SlowPipe, SlowPipe, SlowPipe) {
    let (mut a, mut b, mut c) = (Peer::new("A_tri"), Peer::new("B_tri"), Peer::new("C_tri"));
    start_ble_peer(&mut c, &[]).await;
    start_ble_peer(&mut b, &[&a]).await;
    start_ble_peer(&mut a, &[&b]).await;

    let ab = slow_ble_pipe(&a, &b, "ble:ab", false).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    timeout(Duration::from_secs(15), async {
        while a.node().status()["hello_received"] == 0 || b.node().status()["hello_received"] == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("A-B hellos");
    prime_route(&a, &b).await;

    let ac = slow_ble_pipe(&a, &c, "ble:ac", false).await;
    let bc = slow_ble_pipe(&b, &c, "ble:bc", false).await;
    a.wait_bound(2).await;
    b.wait_bound(2).await;
    c.wait_bound(2).await;
    wait_quiet(&ab, Duration::from_millis(400), Duration::from_secs(4)).await;
    wait_quiet(&ac, Duration::from_millis(400), Duration::from_secs(4)).await;
    wait_quiet(&bc, Duration::from_millis(400), Duration::from_secs(4)).await;
    (a, b, c, ab, ac, bc)
}

async fn run_case_b1(cfg: CaseBConfig) {
    let (mut a, mut b, mut c, ab, ac, bc) = setup_triangle().await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(cfg.receipt_wait_ms);

    let base_ab = ab.total_bytes();
    let base_ac = ac.total_bytes();
    let base_bc = bc.total_bytes();
    let base_ev = EventSnap::take(&a, &b, Some(&c));
    let route_before = route_summary(&a, b.id);

    ab.set_rate(cfg.phase1_ab_bps);
    ac.set_rate(cfg.phase1_ac_bps);
    bc.set_rate(cfg.phase1_bc_bps);

    let start = Instant::now();
    let mut queued: Vec<(usize, Uuid, Instant)> = Vec::new();
    let mut delivered_ms: HashMap<Uuid, u64> = HashMap::new();
    let mut refused = 0usize;
    let mut route_points: Vec<String> = Vec::new();
    let sample_at: &[usize] = &[5, 19, 25, 40, 55];

    let poll_delivered =
        |a: &Peer, queued: &[(usize, Uuid, Instant)], delivered_ms: &mut HashMap<Uuid, u64>| {
            let entries = a.node().state.outbox.lock().unwrap().list()["entries"]
                .as_array()
                .unwrap()
                .clone();
            for &(_, id, q_at) in queued {
                if !delivered_ms.contains_key(&id)
                    && entries
                        .iter()
                        .any(|e| e["message_id"] == id.to_string() && e["state"] == "delivered")
                {
                    delivered_ms.insert(id, q_at.elapsed().as_millis() as u64);
                }
            }
        };

    for i in 0..cfg.total_texts {
        if i == cfg.switch_at {
            ab.set_rate(cfg.phase2_ab_bps);
            ac.set_rate(cfg.phase2_ac_bps);
            bc.set_rate(cfg.phase2_bc_bps);
        }
        let target_at = start + cfg.send_interval * (i as u32);
        while Instant::now() < target_at {
            poll_delivered(&a, &queued, &mut delivered_ms);
            sleep(Duration::from_millis(15)).await;
        }
        let text = format!("text-{i:02}");
        match queue_text_sized(&a, b.id, text).await {
            Ok(id) => queued.push((i, id, Instant::now())),
            Err(_) => refused += 1,
        }
        if sample_at.contains(&i) {
            route_points.push(format!("{i}:{}", route_summary(&a, b.id)));
        }
        poll_delivered(&a, &queued, &mut delivered_ms);
    }

    let settle_deadline = Instant::now() + cfg.settle_timeout;
    while Instant::now() < settle_deadline && delivered_ms.len() < queued.len() {
        poll_delivered(&a, &queued, &mut delivered_ms);
        sleep(Duration::from_millis(50)).await;
    }

    let mut all_lats: Vec<u64> = Vec::new();
    let mut first19_lats: Vec<u64> = Vec::new();
    let mut post19_lats: Vec<u64> = Vec::new();
    for &(idx, id, _) in &queued {
        if let Some(&ms) = delivered_ms.get(&id) {
            all_lats.push(ms);
            if idx < cfg.switch_at {
                first19_lats.push(ms);
            } else {
                post19_lats.push(ms);
            }
        }
    }
    all_lats.sort_unstable();
    first19_lats.sort_unstable();
    post19_lats.sort_unstable();

    let end_ev = EventSnap::take(&a, &b, Some(&c));
    let ab_bytes = ab.total_bytes() - base_ab;
    let ac_bytes = ac.total_bytes() - base_ac;
    let bc_bytes = bc.total_bytes() - base_bc;

    eprintln!(
        "E126[{}] route_start={route_before} route_end={} \
accepted={} refused={} delivered={} duplicates_on_b={} \
median_ms={} p90_ms={} max_ms={} first19_max_ms={} post19_max_ms={} \
bytes_ab={ab_bytes} bytes_ac={ac_bytes} bytes_bc={bc_bytes} \
c_forwarded={} \
originated={} route_invalidated={} route_found={} \
receipt_request_sent={} redelivery_sent={} \
routes=[{}]",
        cfg.label,
        route_summary(&a, b.id),
        queued.len(),
        refused,
        delivered_ms.len(),
        end_ev.b_duplicates - base_ev.b_duplicates,
        pct(&all_lats, 0.50),
        pct(&all_lats, 0.90),
        all_lats.last().copied().unwrap_or(0),
        first19_lats.last().copied().unwrap_or(0),
        post19_lats.last().copied().unwrap_or(0),
        end_ev.c_forwarded - base_ev.c_forwarded,
        end_ev.originated - base_ev.originated,
        end_ev.route_invalidated - base_ev.route_invalidated,
        end_ev.route_found - base_ev.route_found,
        end_ev.receipt_request_sent - base_ev.receipt_request_sent,
        end_ev.redelivery_sent - base_ev.redelivery_sent,
        route_points.join(", "),
    );

    ab.abort();
    ac.abort();
    bc.abort();
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Case B2: real-scale A↔B at 3.5 KB/s (1 text/s), C connects at text 10 while A watches /
/// triggers `Request::Network` and `Input::Look { destination: b.id }`.
async fn run_case_b2(label: &'static str, direct_look: bool) {
    let (mut a, mut b, mut c) = (Peer::new("A_b2"), Peer::new("B_b2"), Peer::new("C_b2"));
    start_ble_peer(&mut c, &[]).await;
    start_ble_peer(&mut b, &[&a]).await;
    start_ble_peer(&mut a, &[&b]).await;

    let ab = slow_ble_pipe(&a, &b, "ble:ab", false).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    timeout(Duration::from_secs(15), async {
        while a.node().status()["hello_received"] == 0 || b.node().status()["hello_received"] == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("A-B hellos");
    prime_route(&a, &b).await;
    wait_quiet(&ab, Duration::from_millis(400), Duration::from_secs(4)).await;

    let base_ab = ab.total_bytes();
    let mut base_ac = 0usize;
    let mut base_bc = 0usize;
    let base_ev = EventSnap::take(&a, &b, Some(&c));
    let route_before = route_summary(&a, b.id);

    ab.set_rate(3_500);
    let total_texts = 30usize;
    let connect_c_at = 10usize;
    let send_interval = Duration::from_secs(1);

    let start = Instant::now();
    let mut queued: Vec<(usize, Uuid, Instant)> = Vec::new();
    let mut delivered_ms: HashMap<Uuid, u64> = HashMap::new();
    let mut refused = 0usize;
    let mut ac: Option<SlowPipe> = None;
    let mut bc: Option<SlowPipe> = None;
    let mut route_points: Vec<String> = Vec::new();

    let poll_delivered =
        |a: &Peer, queued: &[(usize, Uuid, Instant)], delivered_ms: &mut HashMap<Uuid, u64>| {
            let entries = a.node().state.outbox.lock().unwrap().list()["entries"]
                .as_array()
                .unwrap()
                .clone();
            for &(_, id, q_at) in queued {
                if !delivered_ms.contains_key(&id)
                    && entries
                        .iter()
                        .any(|e| e["message_id"] == id.to_string() && e["state"] == "delivered")
                {
                    delivered_ms.insert(id, q_at.elapsed().as_millis() as u64);
                }
            }
        };

    for i in 0..total_texts {
        if i == connect_c_at {
            let p_ac = slow_ble_pipe(&a, &c, "ble:ac", false).await;
            let p_bc = slow_ble_pipe(&b, &c, "ble:bc", false).await;
            p_ac.set_rate(25_000);
            p_bc.set_rate(25_000);
            base_ac = p_ac.total_bytes();
            base_bc = p_bc.total_bytes();
            a.wait_bound(2).await;
            b.wait_bound(2).await;
            c.wait_bound(2).await;
            ac = Some(p_ac);
            bc = Some(p_bc);
        }
        if i >= connect_c_at {
            let _ = a
                .node()
                .request(Request::Network {
                    after: None,
                    contact: Some(b.id),
                    watching: true,
                    start: 0,
                })
                .await;
            if direct_look && (i == connect_c_at || i == connect_c_at + 1 || i == connect_c_at + 5)
            {
                // Queue a text first so A↔B is actively carrying traffic when the Look fires.
                let text = format!("text-{i:02}");
                match queue_text_sized(&a, b.id, text).await {
                    Ok(id) => queued.push((i, id, Instant::now())),
                    Err(_) => refused += 1,
                }
                sleep(Duration::from_millis(50)).await;
                a.node()
                    .state
                    .discover(Input::Look { destination: b.id })
                    .await;
                route_points.push(format!("{i}:{}", route_summary(&a, b.id)));
                let target_at = start + send_interval * ((i + 1) as u32);
                while Instant::now() < target_at {
                    poll_delivered(&a, &queued, &mut delivered_ms);
                    sleep(Duration::from_millis(25)).await;
                }
                continue;
            }
        }
        let target_at = start + send_interval * (i as u32);
        while Instant::now() < target_at {
            poll_delivered(&a, &queued, &mut delivered_ms);
            sleep(Duration::from_millis(25)).await;
        }
        let text = format!("text-{i:02}");
        match queue_text_sized(&a, b.id, text).await {
            Ok(id) => queued.push((i, id, Instant::now())),
            Err(_) => refused += 1,
        }
        if [5, 9, 10, 11, 12, 15, 19, 25, 29].contains(&i) {
            route_points.push(format!("{i}:{}", route_summary(&a, b.id)));
        }
        poll_delivered(&a, &queued, &mut delivered_ms);
    }

    let settle_deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < settle_deadline && delivered_ms.len() < queued.len() {
        poll_delivered(&a, &queued, &mut delivered_ms);
        sleep(Duration::from_millis(50)).await;
    }

    let mut all_lats: Vec<u64> = Vec::new();
    let mut pre_lats: Vec<u64> = Vec::new();
    let mut post_lats: Vec<u64> = Vec::new();
    for &(idx, id, _) in &queued {
        if let Some(&ms) = delivered_ms.get(&id) {
            all_lats.push(ms);
            if idx < connect_c_at {
                pre_lats.push(ms);
            } else {
                post_lats.push(ms);
            }
        }
    }
    all_lats.sort_unstable();
    pre_lats.sort_unstable();
    post_lats.sort_unstable();

    let end_ev = EventSnap::take(&a, &b, Some(&c));
    let ab_bytes = ab.total_bytes() - base_ab;
    let ac_bytes = ac.as_ref().map(|p| p.total_bytes() - base_ac).unwrap_or(0);
    let bc_bytes = bc.as_ref().map(|p| p.total_bytes() - base_bc).unwrap_or(0);

    eprintln!(
        "E126[{label}] direct_look={direct_look} route_start={route_before} route_end={} \
accepted={} refused={} delivered={} duplicates_on_b={} \
median_ms={} p90_ms={} max_ms={} pre_max_ms={} post_max_ms={} \
bytes_ab={ab_bytes} bytes_ac={ac_bytes} bytes_bc={bc_bytes} \
c_forwarded={} \
originated={} route_invalidated={} route_found={} \
receipt_request_sent={} redelivery_sent={} \
routes=[{}]",
        route_summary(&a, b.id),
        queued.len(),
        refused,
        delivered_ms.len(),
        end_ev.b_duplicates - base_ev.b_duplicates,
        pct(&all_lats, 0.50),
        pct(&all_lats, 0.90),
        all_lats.last().copied().unwrap_or(0),
        pre_lats.last().copied().unwrap_or(0),
        post_lats.last().copied().unwrap_or(0),
        end_ev.c_forwarded - base_ev.c_forwarded,
        end_ev.originated - base_ev.originated,
        end_ev.route_invalidated - base_ev.route_invalidated,
        end_ev.route_found - base_ev.route_found,
        end_ev.receipt_request_sent - base_ev.receipt_request_sent,
        end_ev.redelivery_sent - base_ev.redelivery_sent,
        route_points.join(", "),
    );

    ab.abort();
    if let Some(p) = ac {
        p.abort();
    }
    if let Some(p) = bc {
        p.abort();
    }
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Measurement 3: E-126 baseline reproductions (Case B1 scaled + symmetric + real, Case B2).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn repro_e126_baseline() {
    // B1a: 10x scaled, A-B throttled to 15 KB/s, A-C and B-C at 25 KB/s after text 19.
    run_case_b1(CaseBConfig {
        label: "B1a_10x_15_25",
        total_texts: 60,
        send_interval: Duration::from_millis(100),
        receipt_wait_ms: 1_000,
        phase1_ab_bps: 80_000,
        phase1_ac_bps: 80_000,
        phase1_bc_bps: 80_000,
        switch_at: 19,
        phase2_ab_bps: 15_000,
        phase2_ac_bps: 25_000,
        phase2_bc_bps: 25_000,
        settle_timeout: Duration::from_secs(30),
    })
    .await;

    // B1b: 10x scaled, symmetric slow links (20 KB/s each) after text 19.
    run_case_b1(CaseBConfig {
        label: "B1b_10x_sym_20",
        total_texts: 60,
        send_interval: Duration::from_millis(100),
        receipt_wait_ms: 1_000,
        phase1_ab_bps: 80_000,
        phase1_ac_bps: 80_000,
        phase1_bc_bps: 80_000,
        switch_at: 19,
        phase2_ab_bps: 20_000,
        phase2_ac_bps: 20_000,
        phase2_bc_bps: 20_000,
        settle_timeout: Duration::from_secs(30),
    })
    .await;

    // B1_real: real scale (1/s, default 10s receipt wait), A-B 1.5 KB/s, A-C/B-C 2.5 KB/s after 19.
    run_case_b1(CaseBConfig {
        label: "B1_real_1500_2500",
        total_texts: 60,
        send_interval: Duration::from_secs(1),
        receipt_wait_ms: 10_000,
        phase1_ab_bps: 8_000,
        phase1_ac_bps: 8_000,
        phase1_bc_bps: 8_000,
        switch_at: 19,
        phase2_ab_bps: 1_500,
        phase2_ac_bps: 2_500,
        phase2_bc_bps: 2_500,
        settle_timeout: Duration::from_secs(120),
    })
    .await;

    // B2a: real scale A-B at 3.5 KB/s, C connects at text 10 while A calls Request::Network.
    run_case_b2("B2a_network_watch", false).await;

    // B2b: real scale A-B at 3.5 KB/s, C connects at text 10 while A calls Input::Look during traffic.
    run_case_b2("B2b_direct_look", true).await;
}

// ---------------------------------------------------------------------------
// Fast regression tests for E-118 and E-126 (firm limits, no real-scale waits).
// The measurement cases above are kept behind #[ignore].
// ---------------------------------------------------------------------------

fn text_order_on(b: &Peer) -> Vec<String> {
    b.events_named("text_received")
        .into_iter()
        .filter_map(|e| e["details"]["text"].as_str().map(str::to_owned))
        .collect()
}

/// E-118: on a slow BLE link, texts leave in order with one copy each, no receipt queries
/// or redeliveries, and the link queue stays bounded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e118_slow_ble_link_sends_one_copy_without_piling_up() {
    let (mut a, mut b, pipe) = setup_pair("ble:e118_reg", false).await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(3_000);
    let base_bytes = pipe.snap();
    let base_rx = b.events_named("text_received").len();
    let base_ev = EventSnap::take(&a, &b, None);
    pipe.reset_peaks();
    pipe.set_rate(15_000);
    let start = Instant::now();

    let mut ids = Vec::new();
    for i in 0..9 {
        ids.push(queue_text_sized(&a, b.id, make_512(i)).await.unwrap());
    }
    timeout(Duration::from_secs(12), async {
        for id in &ids {
            wait_delivered(&a, *id, Duration::from_secs(12)).await;
        }
    })
    .await
    .expect("all nine 512-byte texts delivered");
    let elapsed = start.elapsed();
    let end_bytes = pipe.snap();
    let a_to_b = end_bytes.0 - base_bytes.0;
    let peak = pipe.a_to_b_peak_backlog.load(Ordering::Relaxed);
    let end_ev = EventSnap::take(&a, &b, None);
    let received: Vec<String> = text_order_on(&b).into_iter().skip(base_rx).collect();
    let expected: Vec<String> = (0..9).map(make_512).collect();

    assert_eq!(received, expected, "texts arrive at B in order");
    assert!(elapsed < Duration::from_secs(12), "took {elapsed:?}");
    assert_eq!(
        end_ev.redelivery_sent - base_ev.redelivery_sent,
        0,
        "no redelivery on a slow live link"
    );
    assert_eq!(
        end_ev.receipt_request_sent - base_ev.receipt_request_sent,
        0,
        "no receipt query on a slow live link"
    );
    assert_eq!(end_ev.route_invalidated - base_ev.route_invalidated, 0);
    assert_eq!(end_ev.route_found - base_ev.route_found, 0);
    assert_eq!(end_ev.b_duplicates - base_ev.b_duplicates, 0);
    assert!(peak < 16_000, "BLE queue stays bounded: peak {peak} bytes");
    assert!(
        a_to_b < 70_000,
        "one copy per text, no resend pile-up: {a_to_b} bytes A->B"
    );
    let entries = a.node().state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .clone();
    for id in &ids {
        let id_str = id.to_string();
        let e = entries
            .iter()
            .find(|e| e["message_id"] == id_str)
            .expect("entry");
        assert_eq!(e["receipt_queries"], 0, "no queries for {id}");
        assert_eq!(e["redeliveries"], 0, "no redeliveries for {id}");
        assert_eq!(e["state"], "delivered");
    }
    assert_eq!(route_summary(&a, b.id), "ble:e118_reg hops=(1,1)");
    pipe.abort();
    a.stop().await;
    b.stop().await;
}

/// E-126: a triangle with C connected stays on the direct BLE path and never relays an
/// ordinary burst through C.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e126_triangle_keeps_direct_route_and_never_relays_through_c() {
    let (mut a, mut b, mut c, ab, ac, bc) = setup_triangle().await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(1_000);
    let base_ab = ab.total_bytes();
    let base_ac = ac.total_bytes();
    let base_bc = bc.total_bytes();
    let base_ev = EventSnap::take(&a, &b, Some(&c));
    ab.set_rate(80_000);
    ac.set_rate(80_000);
    bc.set_rate(80_000);

    let mut target_at = Instant::now();
    let mut queued: Vec<(usize, Uuid, Instant)> = Vec::new();
    let mut delivered_ms: HashMap<Uuid, u64> = HashMap::new();
    let mut refused = 0usize;
    let poll_delivered =
        |a: &Peer, queued: &[(usize, Uuid, Instant)], delivered_ms: &mut HashMap<Uuid, u64>| {
            let entries = a.node().state.outbox.lock().unwrap().list()["entries"]
                .as_array()
                .unwrap()
                .clone();
            for &(_, id, q_at) in queued {
                if !delivered_ms.contains_key(&id)
                    && entries
                        .iter()
                        .any(|e| e["message_id"] == id.to_string() && e["state"] == "delivered")
                {
                    delivered_ms.insert(id, q_at.elapsed().as_millis() as u64);
                }
            }
        };
    for i in 0..60usize {
        if i == 19 {
            // Symmetric slow links: 10x-scaled 30 KB/s keeps the offered 10/s within the
            // 16-message waiting limit while still stressing a third phone in reach.
            ab.set_rate(30_000);
            ac.set_rate(30_000);
            bc.set_rate(30_000);
        }
        while Instant::now() < target_at {
            poll_delivered(&a, &queued, &mut delivered_ms);
            sleep(Duration::from_millis(10)).await;
        }
        match queue_text_sized(&a, b.id, format!("text-{i:02}")).await {
            Ok(id) => queued.push((i, id, Instant::now())),
            Err(_) => refused += 1,
        }
        // Never catch up after a stall faster than the 100 ms interval.
        let interval = Duration::from_millis(100);
        target_at = (target_at + interval).max(Instant::now() + interval);
        poll_delivered(&a, &queued, &mut delivered_ms);
    }
    timeout(Duration::from_secs(15), async {
        while delivered_ms.len() < queued.len() {
            poll_delivered(&a, &queued, &mut delivered_ms);
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("all accepted texts delivered");

    let mut max_ms = 0u64;
    for &(_, id, _) in &queued {
        max_ms = max_ms.max(*delivered_ms.get(&id).unwrap());
    }
    let end_ev = EventSnap::take(&a, &b, Some(&c));
    assert_eq!(refused, 0, "all 60 texts accepted");
    assert_eq!(delivered_ms.len(), 60, "all 60 texts delivered");
    assert_eq!(max_ms, max_ms.min(8_000), "max latency {max_ms} ms");
    assert_eq!(
        end_ev.redelivery_sent - base_ev.redelivery_sent,
        0,
        "no redeliveries"
    );
    assert_eq!(
        end_ev.receipt_request_sent - base_ev.receipt_request_sent,
        0,
        "no receipt queries"
    );
    assert_eq!(end_ev.b_received - base_ev.b_received, 60);
    assert_eq!(end_ev.b_duplicates - base_ev.b_duplicates, 0);
    assert_eq!(end_ev.c_forwarded - base_ev.c_forwarded, 0);
    let bytes_ac = ac.total_bytes() - base_ac;
    let bytes_bc = bc.total_bytes() - base_bc;
    assert!(
        bytes_ac < 4_000,
        "C link A-C only tiny control traffic: {bytes_ac}"
    );
    assert!(
        bytes_bc < 4_000,
        "C link B-C only tiny control traffic: {bytes_bc}"
    );
    assert!(
        ab.total_bytes() - base_ab > 0,
        "the direct link carried the texts"
    );
    assert_eq!(route_summary(&a, b.id), "ble:ab hops=(1,1)");
    ab.abort();
    ac.abort();
    bc.abort();
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

async fn look_during_traffic(
    rate_ab: u64,
    rate_relay: u64,
    interval: Duration,
    total: usize,
    looks: &[usize],
    receipt_wait_ms: u64,
    settle: Duration,
) {
    let (mut a, mut b, mut c, ab, ac, bc) = setup_triangle().await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(receipt_wait_ms);
    let base_ac = ac.total_bytes();
    let base_bc = bc.total_bytes();
    let base_rx = b.events_named("text_received").len();
    let base_ev = EventSnap::take(&a, &b, Some(&c));
    ab.set_rate(rate_ab);
    ac.set_rate(rate_relay);
    bc.set_rate(rate_relay);

    let start = Instant::now();
    let mut ids = Vec::new();
    let mut refused = 0usize;
    for i in 0..total {
        let target_at = start + interval * (i as u32);
        while Instant::now() < target_at {
            sleep(Duration::from_millis(10)).await;
        }
        match queue_text_sized(&a, b.id, format!("look-{i:02}")).await {
            Ok(id) => ids.push(id),
            Err(_) => refused += 1,
        }
        if looks.contains(&i) {
            sleep(Duration::from_millis(50)).await;
            a.node()
                .state
                .discover(Input::Look { destination: b.id })
                .await;
        }
    }
    timeout(Duration::from_secs(10) + settle, async {
        for id in &ids {
            wait_delivered(&a, *id, Duration::from_secs(10)).await;
        }
    })
    .await
    .expect("every accepted text delivered");
    sleep(settle).await;
    timeout(Duration::from_secs(15), async {
        while route_summary(&a, b.id) != "ble:ab hops=(1,1)" {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the direct route settles back after the Look: {}",
            route_summary(&a, b.id)
        )
    });
    let end_ev = EventSnap::take(&a, &b, Some(&c));
    assert_eq!(refused, 0, "all texts accepted");
    assert_eq!(ids.len(), total);
    let mut received: Vec<String> = text_order_on(&b).into_iter().skip(base_rx).collect();
    let mut expected: Vec<String> = (0..total).map(|i| format!("look-{i:02}")).collect();
    received.sort();
    expected.sort();
    assert_eq!(received, expected, "every text arrives once");
    assert_eq!(
        end_ev.redelivery_sent - base_ev.redelivery_sent,
        0,
        "no redeliveries during Look traffic"
    );
    assert_eq!(
        end_ev.receipt_request_sent - base_ev.receipt_request_sent,
        0,
        "no receipt queries during Look traffic"
    );
    assert_eq!(end_ev.b_duplicates - base_ev.b_duplicates, 0);
    let bytes_ac = ac.total_bytes() - base_ac;
    let bytes_bc = bc.total_bytes() - base_bc;
    // Only a few discovery/control frames may cross C; texts and receipts stay direct.
    assert!(
        end_ev.c_forwarded - base_ev.c_forwarded <= 2,
        "only a few frames through C: {}",
        end_ev.c_forwarded - base_ev.c_forwarded
    );
    assert!(bytes_ac < 8_000, "few bytes on A-C: {bytes_ac} bytes");
    assert!(bytes_bc < 8_000, "few bytes on B-C: {bytes_bc} bytes");
    assert_eq!(route_summary(&a, b.id), "ble:ab hops=(1,1)");
    ab.abort();
    ac.abort();
    bc.abort();
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// E-126: an explicit Look while the direct BLE link is carrying a frame keeps the direct
/// path, loses nothing, and does not send traffic through the third phone. Covers the
/// 10x-scaled rate and the real 3.5 KB/s rate where the direct request misses TARGET_WAIT.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e126_look_during_traffic_stays_on_direct_ble_and_not_c() {
    look_during_traffic(
        35_000,
        250_000,
        Duration::from_millis(100),
        12,
        &[3, 4, 9],
        1_000,
        Duration::from_millis(500),
    )
    .await;
    look_during_traffic(
        3_500,
        25_000,
        Duration::from_secs(1),
        8,
        &[2, 3, 6],
        3_000,
        Duration::from_millis(500),
    )
    .await;
}

async fn wait_route_direct_via(
    peer: &Peer,
    dest: NodeId,
    slot: &str,
    within: Duration,
    what: &str,
) {
    let wanted = format!("{slot} hops=(1,");
    timeout(within, async {
        while !route_summary(peer, dest).starts_with(&wanted) {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{what}: {} route is {}, wanted {wanted}...)",
            peer.name,
            route_summary(peer, dest)
        )
    });
}

async fn wait_route_two_hops_via(
    peer: &Peer,
    dest: NodeId,
    slot: &str,
    within: Duration,
    what: &str,
) {
    let wanted = format!("{slot} hops=(2,");
    timeout(within, async {
        while !route_summary(peer, dest).starts_with(&wanted) {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{what}: {} route is {}, wanted {wanted}...)",
            peer.name,
            route_summary(peer, dest)
        )
    });
}

async fn setup_e137(
    yh_kind: DiscoveryLinkKind,
    yh_slot: &str,
    initial_look_from_a: bool,
) -> (Peer, Peer, Peer, SlowPipe, SlowPipe) {
    let (mut a, mut y, mut h) = (
        Peer::new("A_e137"),
        Peer::new("Y_e137"),
        Peer::new("H_e137"),
    );
    start_ble_peer(&mut h, &[&a, &y]).await;
    start_ble_peer(&mut y, &[&a, &h]).await;
    start_ble_peer(&mut a, &[&h, &y]).await;
    let ay = slow_ble_pipe(&a, &y, "ble:ay", false).await;
    a.wait_bound(1).await;
    y.wait_bound(1).await;
    let yh = slow_kind_pipe(&y, &h, yh_slot, yh_kind, false).await;
    y.wait_bound(2).await;
    h.wait_bound(1).await;
    // Without any screen, one Look finds the contact at two hops through Y on both sides.
    let (looker, target) = if initial_look_from_a {
        (&a, h.id)
    } else {
        (&h, a.id)
    };
    looker
        .node()
        .state
        .discover(Input::Look {
            destination: target,
        })
        .await;
    wait_route_two_hops_via(&a, h.id, "ble:ay", Duration::from_secs(8), "A-H via Y").await;
    wait_route_two_hops_via(&h, a.id, yh_slot, Duration::from_secs(8), "H-A via Y").await;
    (a, y, h, ay, yh)
}

async fn open_direct_and_confirm(a: &Peer, h: &Peer, slot: &str, a_initiates: bool) -> SlowPipe {
    let ah = slow_kind_pipe_roles(a, h, slot, DiscoveryLinkKind::Ble, false, a_initiates).await;
    a.wait_bound(2).await;
    h.wait_bound(2).await;
    let a_handle = a
        .node()
        .state
        .links
        .lookup_adapter(slot, None)
        .unwrap()
        .unwrap();
    a_handle.context().confirm_contact(h.key).unwrap();
    let h_handle = h
        .node()
        .state
        .links
        .lookup_adapter(slot, None)
        .unwrap()
        .unwrap();
    h_handle.context().confirm_contact(a.key).unwrap();
    ah
}

async fn run_e137_direct_switch(yh_kind: DiscoveryLinkKind, yh_slot: &str, a_initiates: bool) {
    let (mut a, mut y, mut h, ay, yh) = setup_e137(yh_kind, yh_slot, true).await;
    let base_rx = h.events_named("text_received").len();
    let base_dup = h.node().status()["duplicates"].as_u64().unwrap();
    let mut ids = Vec::new();
    let mut expected = Vec::new();
    for i in 0..4 {
        let text = format!("e137-before-{i}");
        ids.push(queue_text_sized(&a, h.id, text.clone()).await.unwrap());
        expected.push(text);
        sleep(Duration::from_millis(30)).await;
    }
    let opened = Instant::now();
    let ah = open_direct_and_confirm(&a, &h, "ble:ah", a_initiates).await;
    for i in 4..12 {
        let text = format!("e137-after-{i}");
        ids.push(queue_text_sized(&a, h.id, text.clone()).await.unwrap());
        expected.push(text);
    }
    timeout(Duration::from_secs(15), async {
        for id in &ids {
            wait_delivered(&a, *id, Duration::from_secs(15)).await;
        }
    })
    .await
    .expect("every text delivered across the direct switch");
    wait_route_direct_via(
        &a,
        h.id,
        "ble:ah",
        Duration::from_secs(10).saturating_sub(opened.elapsed()),
        "A-H direct",
    )
    .await;
    wait_route_direct_via(
        &h,
        a.id,
        "ble:ah",
        Duration::from_secs(10).saturating_sub(opened.elapsed()),
        "H-A direct",
    )
    .await;
    assert!(
        opened.elapsed() < Duration::from_secs(10),
        "both sides direct took {:?}",
        opened.elapsed()
    );
    let mut received: Vec<String> = text_order_on(&h).into_iter().skip(base_rx).collect();
    received.sort();
    expected.sort();
    assert_eq!(
        received, expected,
        "every text arrives once, none lost or twice"
    );
    assert_eq!(
        h.node().status()["duplicates"].as_u64().unwrap() - base_dup,
        0,
        "no duplicate envelope"
    );
    ah.abort();
    ay.abort();
    yh.abort();
    a.stop().await;
    y.stop().await;
    h.stop().await;
}

/// E-137: with a 2-hop path through Y and texts running, a direct authenticated A-H link
/// makes both sides move to the direct way within 10 s without any screen open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e137_a_started_direct_link_switches_both_sides_to_direct() {
    run_e137_direct_switch(DiscoveryLinkKind::Ble, "ble:yh", true).await;
}

/// E-137: the same when H starts the direct link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e137_h_started_direct_link_switches_both_sides_to_direct() {
    run_e137_direct_switch(DiscoveryLinkKind::Ble, "ble:yh", false).await;
}

/// E-137: A-Y Bluetooth, Y-H local Wi-Fi, A-H Bluetooth; both sides still choose the direct link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e137_mixed_ble_and_wifi_path_still_switches_to_direct_ble() {
    run_e137_direct_switch(DiscoveryLinkKind::DirectWifi, "wifi:yh", true).await;
}

async fn run_e137_fallback(initial_look_from_a: bool) {
    let (mut a, mut y, mut h, ay, yh) =
        setup_e137(DiscoveryLinkKind::Ble, "ble:yh", initial_look_from_a).await;
    let base_rx = h.events_named("text_received").len();
    let mut ids = Vec::new();
    for i in 0..4 {
        ids.push(
            queue_text_sized(&a, h.id, format!("e137-relay-{i}"))
                .await
                .unwrap(),
        );
        sleep(Duration::from_millis(30)).await;
    }
    timeout(Duration::from_secs(15), async {
        for id in &ids {
            wait_delivered(&a, *id, Duration::from_secs(15)).await;
        }
    })
    .await
    .expect("texts delivered via Y before the direct link");
    let ah = open_direct_and_confirm(&a, &h, "ble:ah", true).await;
    wait_route_direct_via(&a, h.id, "ble:ah", Duration::from_secs(10), "A-H direct").await;
    wait_route_direct_via(&h, a.id, "ble:ah", Duration::from_secs(10), "H-A direct").await;
    ah.abort();
    wait_route_two_hops_via(
        &a,
        h.id,
        "ble:ay",
        Duration::from_secs(10),
        "A-H falls back via Y",
    )
    .await;
    wait_route_two_hops_via(
        &h,
        a.id,
        "ble:yh",
        Duration::from_secs(10),
        "H-A falls back via Y",
    )
    .await;
    let id = queue_text_sized(&a, h.id, "e137-after-close".into())
        .await
        .unwrap();
    wait_delivered(&a, id, Duration::from_secs(10)).await;
    let received: Vec<String> = text_order_on(&h).into_iter().skip(base_rx).collect();
    assert_eq!(
        received,
        vec![
            "e137-relay-0".to_string(),
            "e137-relay-1".to_string(),
            "e137-relay-2".to_string(),
            "e137-relay-3".to_string(),
            "e137-after-close".to_string(),
        ]
    );
    ay.abort();
    yh.abort();
    a.stop().await;
    y.stop().await;
    h.stop().await;
}

/// E-137: when the direct link closes again, the route falls back to Y, whichever side
/// originally looked for the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e137_direct_link_closing_falls_back_to_y() {
    run_e137_fallback(true).await;
    run_e137_fallback(false).await;
}

/// Lost receipt: after the first receipt is dropped, later texts keep flowing without
/// waiting for the receipt timeout, and the first text recovers with a receipt query and
/// no redelivery or route rediscovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_ble_receipt_keeps_later_texts_flowing_and_recovers_by_query() {
    let (mut a, mut b, pipe) = setup_pair("ble:lostrcpt", false).await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(1_500);
    let base_ev = EventSnap::take(&a, &b, None);
    pipe.set_rate(15_000);

    let base_rx = b.events_named("text_received").len();
    *b.node().state.crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
    let first_at = Instant::now();
    let first = queue_text_sized(&a, b.id, "lost-01".into()).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while b.events_named("text_received").len() == base_rx {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B received the first text");

    let mut later = Vec::new();
    for i in 2..=5 {
        let at = Instant::now();
        let id = queue_text_sized(&a, b.id, format!("lost-{i:02}"))
            .await
            .unwrap();
        later.push((id, at));
    }
    timeout(Duration::from_secs(8), async {
        wait_delivered(&a, first, Duration::from_secs(8)).await;
        for (id, _) in &later {
            wait_delivered(&a, *id, Duration::from_secs(10)).await;
        }
    })
    .await
    .expect("all texts delivered");
    let first_latency = first_at.elapsed();
    // The receipt wait is 1.5 s; texts 2..=5 must not sit behind the lost receipt.
    let later_max = later
        .iter()
        .map(|(_, at)| at.elapsed())
        .max()
        .unwrap_or_default();
    let end_ev = EventSnap::take(&a, &b, None);
    assert!(
        later_max < Duration::from_secs(3),
        "later texts flowed: max latency {later_max:?}"
    );
    assert!(
        first_latency < Duration::from_secs(5),
        "first text recovered by query: {first_latency:?}"
    );
    assert_eq!(
        end_ev.redelivery_sent - base_ev.redelivery_sent,
        0,
        "receipt query recovered the first text without redelivery"
    );
    assert_eq!(
        end_ev.receipt_request_sent - base_ev.receipt_request_sent,
        1,
        "exactly one receipt query"
    );
    assert_eq!(
        end_ev.route_found - base_ev.route_found,
        0,
        "the live direct route was not rediscovered"
    );
    assert_eq!(
        end_ev.route_invalidated - base_ev.route_invalidated,
        0,
        "the live direct route was not invalidated"
    );
    let order: Vec<String> = text_order_on(&b).into_iter().skip(base_rx).collect();
    assert_eq!(
        order,
        vec!["lost-01", "lost-02", "lost-03", "lost-04", "lost-05"],
        "texts arrive in order"
    );
    pipe.abort();
    a.stop().await;
    b.stop().await;
}

/// A BLE link that closes while two texts are in flight: they and a queued text still
/// deliver on a fresh link, in order, with no duplicates.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_ble_link_recovers_in_flight_and_queued_texts_in_order() {
    let (mut a, mut b, pipe) = setup_pair("ble:drop", false).await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(1_000);
    pipe.set_rate(100);
    let base_rx = b.events_named("text_received").len();

    let first = queue_text_sized(&a, b.id, "drop-01".into()).await.unwrap();
    let second = queue_text_sized(&a, b.id, "drop-02".into()).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while !a.node().state.outbox.lock().unwrap().is_in_flight(first)
            || !a.node().state.outbox.lock().unwrap().is_in_flight(second)
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("two texts in flight");
    let third = queue_text_sized(&a, b.id, "drop-03".into()).await.unwrap();

    pipe.abort();
    timeout(Duration::from_secs(5), async {
        while !a
            .events_named("adapter_link_down")
            .iter()
            .any(|e| e["details"]["slot"] == "ble:drop")
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("first link closed");
    let pipe2 = slow_ble_pipe(&a, &b, "ble:drop2", false).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;

    timeout(Duration::from_secs(15), async {
        for id in [first, second, third] {
            wait_delivered(&a, id, Duration::from_secs(15)).await;
        }
    })
    .await
    .expect("in-flight and queued texts delivered on the fresh link");
    let received: Vec<String> = text_order_on(&b).into_iter().skip(base_rx).collect();
    assert_eq!(
        received,
        vec!["drop-01", "drop-02", "drop-03"],
        "order kept across the link change"
    );
    let b_dups = b.node().status()["duplicates"].as_u64().unwrap();
    assert_eq!(b_dups, 0, "dropped frames did not arrive to duplicate");
    pipe2.abort();
    a.stop().await;
    b.stop().await;
}

/// E-127: a node pair that starts crossed (usual after link-up) straightens within 10 s and
/// texts both ways during the swap arrive once without redelivery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crossed_ble_pair_texts_during_swap_arrive_once() {
    let (mut a, mut b, pipe) = setup_pair("ble:cross", false).await;
    // Both sides search at once: two crossed answers while the shared direct route works.
    let a_look = a.node().state.discover(Input::Look { destination: b.id });
    let b_look = b.node().state.discover(Input::Look { destination: a.id });
    let _ = tokio::join!(a_look, b_look);
    timeout(Duration::from_secs(5), async {
        loop {
            let crossed = {
                let ra = a.node().state.discovery.as_ref().unwrap();
                let engine_a = ra.engine.lock().unwrap();
                let a_route = engine_a.route_label(b.id);
                let a_spare = engine_a.spare_labels().get(&b.id).copied();
                drop(engine_a);
                let rb = b.node().state.discovery.as_ref().unwrap();
                let engine_b = rb.engine.lock().unwrap();
                let b_route = engine_b.route_label(a.id);
                let b_spare = engine_b.spare_labels().get(&a.id).copied();
                matches!((a_route, b_route, a_spare, b_spare), (Some(ar), Some(br), Some(as_), Some(bs)) if ar != br && as_ == br && bs == ar)
            };
            if crossed {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("pair starts crossed");

    let base_redel_a = a.events_named("redelivery_sent").len();
    let base_redel_b = b.events_named("redelivery_sent").len();
    let base_query_a = a.events_named("receipt_request_sent").len();
    let base_query_b = b.events_named("receipt_request_sent").len();
    let mut a_ids = Vec::new();
    let mut b_ids = Vec::new();
    let mut a_texts = Vec::new();
    let mut b_texts = Vec::new();
    let start = Instant::now();
    for i in 0..8 {
        let target_at = start + Duration::from_millis(400 * i as u64);
        while Instant::now() < target_at {
            sleep(Duration::from_millis(10)).await;
        }
        if i % 2 == 0 {
            let text = format!("cross-a-{i:02}");
            a_ids.push(queue_text_sized(&a, b.id, text.clone()).await.unwrap());
            a_texts.push(text);
        } else {
            let text = format!("cross-b-{i:02}");
            b_ids.push(queue_text_sized(&b, a.id, text.clone()).await.unwrap());
            b_texts.push(text);
        }
    }
    timeout(Duration::from_secs(10), async {
        for id in &a_ids {
            wait_delivered(&a, *id, Duration::from_secs(10)).await;
        }
        for id in &b_ids {
            wait_delivered(&b, *id, Duration::from_secs(10)).await;
        }
    })
    .await
    .expect("all texts delivered during swap");
    assert_eq!(
        a.events_named("redelivery_sent").len() - base_redel_a,
        0,
        "no redelivery A"
    );
    assert_eq!(
        b.events_named("redelivery_sent").len() - base_redel_b,
        0,
        "no redelivery B"
    );
    assert_eq!(
        a.events_named("receipt_request_sent").len() - base_query_a,
        0
    );
    assert_eq!(
        b.events_named("receipt_request_sent").len() - base_query_b,
        0
    );
    let received_on_b: Vec<String> = text_order_on(&b)
        .into_iter()
        .filter(|t| t.starts_with("cross-a-"))
        .collect();
    let received_on_a: Vec<String> = text_order_on(&a)
        .into_iter()
        .filter(|t| t.starts_with("cross-b-"))
        .collect();
    assert_eq!(received_on_b, a_texts);
    assert_eq!(received_on_a, b_texts);
    assert_eq!(a.node().status()["duplicates"], 0);
    assert_eq!(b.node().status()["duplicates"], 0);
    timeout(Duration::from_secs(5), async {
        loop {
            let ra = a
                .node()
                .state
                .discovery
                .as_ref()
                .unwrap()
                .engine
                .lock()
                .unwrap()
                .route_label(b.id);
            let rb = b
                .node()
                .state
                .discovery
                .as_ref()
                .unwrap()
                .engine
                .lock()
                .unwrap()
                .route_label(a.id);
            if ra == rb && ra.is_some() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the pair ends shared");
    pipe.abort();
    a.stop().await;
    b.stop().await;
}

/// A silent blackhole on the direct link (socket open, bytes gone): the first text tries
/// a receipt query, then fails over to the healthy path through C and delivers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn silent_blackhole_direct_link_fails_over_through_third_phone() {
    let (mut a, mut b, mut c, ab, ac, bc) = setup_triangle().await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(1_000);
    let base_ev = EventSnap::take(&a, &b, Some(&c));
    let base_rx = b.events_named("text_received").len();
    // 1 byte/s: the socket stays open but nothing reaches the peer during the test.
    ab.set_rate(1);
    let start = Instant::now();
    let id = queue_text_sized(&a, b.id, "failover-01".into())
        .await
        .unwrap();
    timeout(Duration::from_secs(12), async {
        wait_delivered(&a, id, Duration::from_secs(12)).await;
    })
    .await
    .expect("text delivered after failing over");
    let elapsed = start.elapsed();
    let end_ev = EventSnap::take(&a, &b, Some(&c));
    assert!(
        elapsed < Duration::from_secs(10),
        "failover took {elapsed:?}"
    );
    assert!(
        end_ev.receipt_request_sent - base_ev.receipt_request_sent >= 1,
        "tried a receipt query before failing over"
    );
    assert!(
        end_ev.redelivery_sent - base_ev.redelivery_sent >= 1,
        "redelivered through the relay"
    );
    assert_eq!(b.events_named("text_received").len() - base_rx, 1);
    assert!(
        end_ev.c_forwarded - base_ev.c_forwarded >= 1,
        "C forwarded the text"
    );
    assert!(
        route_summary(&a, b.id).starts_with("ble:ac hops=(2,2)"),
        "route ended through C: {}",
        route_summary(&a, b.id)
    );
    ab.abort();
    ac.abort();
    bc.abort();
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// E-127 failover: after 10 s of silence on the direct BLE link, the receipt query also
/// sends a Look and the text goes again at once on the new link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn silent_blackhole_failover_sends_look_with_query() {
    let (mut a, mut b, mut c, ab, ac, bc) = setup_triangle().await;
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .set_receipt_wait_ms(10_000);
    let base_ev = EventSnap::take(&a, &b, Some(&c));
    let base_rx = b.events_named("text_received").len();
    ab.set_rate(1);
    let start = Instant::now();
    let id = queue_text_sized(&a, b.id, "failover-look".into())
        .await
        .unwrap();
    timeout(Duration::from_secs(16), async {
        wait_delivered(&a, id, Duration::from_secs(16)).await;
    })
    .await
    .expect("text delivered after failover");
    let elapsed = start.elapsed();
    let end_ev = EventSnap::take(&a, &b, Some(&c));
    assert!(
        elapsed < Duration::from_secs(13),
        "failover with Look+query took {elapsed:?}"
    );
    assert!(
        end_ev.receipt_request_sent - base_ev.receipt_request_sent >= 1,
        "sent a receipt query"
    );
    assert!(
        end_ev.redelivery_sent - base_ev.redelivery_sent >= 1,
        "sent the second copy on the new link"
    );
    assert_eq!(b.events_named("text_received").len() - base_rx, 1);
    assert!(
        route_summary(&a, b.id).starts_with("ble:ac hops=(2,2)"),
        "route ended through C: {}",
        route_summary(&a, b.id)
    );
    ab.abort();
    ac.abort();
    bc.abort();
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Ordinary fast BLE link: a burst of 20 texts delivers quickly with no recovery at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fast_ble_link_delivers_burst_without_recovery() {
    let (mut a, mut b, pipe) = setup_pair("ble:fast", false).await;
    let base_rx = b.events_named("text_received").len();
    let base_ev = EventSnap::take(&a, &b, None);
    let start = Instant::now();
    let mut ids = Vec::new();
    for i in 0..20 {
        ids.push(
            queue_text_sized(&a, b.id, format!("fast-{i:02}"))
                .await
                .unwrap(),
        );
    }
    timeout(Duration::from_secs(5), async {
        for id in &ids {
            wait_delivered(&a, *id, Duration::from_secs(5)).await;
        }
    })
    .await
    .expect("burst delivered on a fast link");
    let elapsed = start.elapsed();
    let end_ev = EventSnap::take(&a, &b, None);
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    assert_eq!(
        end_ev.redelivery_sent - base_ev.redelivery_sent,
        0,
        "no redeliveries"
    );
    assert_eq!(
        end_ev.receipt_request_sent - base_ev.receipt_request_sent,
        0,
        "no receipt queries"
    );
    assert_eq!(
        end_ev.b_duplicates - base_ev.b_duplicates,
        0,
        "no duplicates"
    );
    let expected: Vec<String> = (0..20).map(|i| format!("fast-{i:02}")).collect();
    let received: Vec<String> = text_order_on(&b).into_iter().skip(base_rx).collect();
    assert_eq!(received, expected);
    pipe.abort();
    a.stop().await;
    b.stop().await;
}

async fn queue_app_sized(a: &Peer, to: NodeId, text: String) -> Result<Uuid, String> {
    let channel: AppChannel = "org.example.chat".parse().unwrap();
    let reply = a
        .node()
        .request(Request::Queue {
            to,
            message: text,
            ttl_ms: 600_000,
            channel: Some(channel),
            reply: None,
        })
        .await;
    if reply.ok {
        Ok(serde_json::from_value(reply.result.unwrap()["message_id"].clone()).unwrap())
    } else {
        Err(reply.error.unwrap_or_else(|| "unknown error".into()))
    }
}

async fn fill_app_share(a: &Peer, b: &Peer) {
    for i in 0..16 {
        let id = queue_app_sized(a, b.id, format!("fill-app-{i:02}"))
            .await
            .unwrap();
        wait_delivered(a, id, Duration::from_secs(5)).await;
    }
}

async fn outbox_state(a: &Peer, id: Uuid) -> Option<String> {
    let entries = a.node().state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .clone();
    entries
        .iter()
        .find(|e| e["message_id"] == id.to_string())
        .and_then(|e| e["state"].as_str().map(str::to_owned))
}

/// Finding 2: a refused app text (no receipt) on a closing link holds only its own app
/// queue, not the person's texts to the same contact.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_app_text_on_closed_link_does_not_hold_personal_texts() {
    let (mut a, mut b, pipe) = setup_pair("ble:apphold", false).await;
    fill_app_share(&a, &b).await;
    let base_refused = b.events_named("inbox_app_share_full").len();
    let refused_app = queue_app_sized(&a, b.id, "refused-app".into())
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while b.events_named("inbox_app_share_full").len() == base_refused {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B refused the app text without a receipt");
    assert_eq!(
        outbox_state(&a, refused_app).await.as_deref(),
        Some("in_flight")
    );

    pipe.abort();
    timeout(Duration::from_secs(5), async {
        while !a
            .events_named("adapter_link_down")
            .iter()
            .any(|e| e["details"]["slot"] == "ble:apphold")
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("link closed");
    let pipe2 = slow_ble_pipe(&a, &b, "ble:apphold2", false).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;

    let personal = queue_text_sized(&a, b.id, "personal-after".into())
        .await
        .unwrap();
    timeout(Duration::from_secs(8), async {
        wait_delivered(&a, personal, Duration::from_secs(8)).await;
    })
    .await
    .expect("a personal text is not held by the refused app text");
    pipe2.abort();
    a.stop().await;
    b.stop().await;
}

/// Finding 2: the broken-link hold is always released once the older text has had its
/// redelivery attempt (including a refused app text that still gets no receipt).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_app_text_releases_its_own_queue_after_redelivery() {
    let (mut a, mut b, pipe) = setup_pair("ble:apphold2", false).await;
    fill_app_share(&a, &b).await;
    let base_refused = b.events_named("inbox_app_share_full").len();
    let refused_app = queue_app_sized(&a, b.id, "refused-first".into())
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while b.events_named("inbox_app_share_full").len() == base_refused {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B refused the first app text");
    assert_eq!(
        outbox_state(&a, refused_app).await.as_deref(),
        Some("in_flight")
    );
    pipe.abort();
    timeout(Duration::from_secs(5), async {
        while !a
            .events_named("adapter_link_down")
            .iter()
            .any(|e| e["details"]["slot"] == "ble:apphold2")
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("link closed");
    let pipe2 = slow_ble_pipe(&a, &b, "ble:apphold2b", false).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;

    let second = queue_app_sized(&a, b.id, "refused-second".into())
        .await
        .unwrap();
    timeout(Duration::from_secs(12), async {
        while outbox_state(&a, second).await.as_deref() == Some("queued") {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the held app text is released after the older redelivery attempt");
    pipe2.abort();
    a.stop().await;
    b.stop().await;
}

/// Finding 4: a label change to a label that was already the spare does not count as
/// "contact reached now".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn route_error_spare_fallback_does_not_count_as_reached() {
    let mut a = Peer::new("A_reached");
    let b = Peer::new("B_reached");
    a.start_with(&[&b], &[], true).await;
    let id = b.id;
    let l1 = pathweft_core::discovery::Code([1; 16]);
    let l2 = pathweft_core::discovery::Code([2; 16]);
    let mut before = HashMap::new();
    before.insert(id, (l1, false));
    let mut after = HashMap::new();
    after.insert(id, (l2, false));
    let mut before_spares = HashMap::new();
    before_spares.insert(id, l2);
    let lengths = HashMap::new();
    a.node()
        .state
        .paths_changed(&before, &after, &before_spares, &lengths);
    let reply = a
        .node()
        .request(Request::Network {
            after: None,
            contact: Some(id),
            watching: false,
            start: 0,
        })
        .await;
    let view = reply.result.unwrap();
    assert!(
        view["people"][0].get("reached_ms").is_none(),
        "a spare label becoming the route is not a fresh sign of life: {view}"
    );
    a.stop().await;
}

/// Finding 5: a flight whose BLE link handle already closed stays tracked until
/// adapter_link_down handles it, so a closing link is not missed by the prune.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_ble_link_flight_stays_until_link_down() {
    let (mut a, mut b, pipe) = setup_pair("ble:prune", false).await;
    pipe.set_rate(100);
    let id = queue_text_sized(&a, b.id, "prune-01".into()).await.unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            let found = a
                .node()
                .state
                .ble_flights
                .lock()
                .unwrap()
                .flights
                .iter()
                .any(|f| f.envelope_id == id || f.message_id == id);
            if found {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("flight tracked");
    {
        let mut tracker = a.node().state.ble_flights.lock().unwrap();
        let flight = tracker
            .flights
            .iter_mut()
            .find(|f| f.envelope_id == id || f.message_id == id)
            .unwrap();
        // A link id no adapter has: the old prune dropped it before adapter_link_down ran.
        flight.link_id = u64::MAX;
    }
    let now = outbox::now_ms().unwrap();
    let sched = a.node().state.ble_outbox_schedule(now);
    assert!(
        sched.wait_starts.contains_key(&id),
        "the in-flight text stays in the schedule until link_down handles it"
    );
    assert!(
        a.node()
            .state
            .ble_flights
            .lock()
            .unwrap()
            .flights
            .iter()
            .any(|f| f.envelope_id == id || f.message_id == id),
        "the flight was not pruned by adapter_live"
    );
    pipe.abort();
    a.stop().await;
    b.stop().await;
}

/// Finding 6: a receipt with no matching BLE flight (mailbox/internet) does not clear the
/// planned route invalidation for a waiting text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receipt_without_ble_flight_keeps_queried_route() {
    let (mut a, mut b, pipe) = setup_pair("ble:qroute", false).await;
    let label = a
        .node()
        .state
        .current_route_label(b.id)
        .expect("route label");
    let link = a.node().state.current_route_link(b.id).expect("route link");
    let waiting = Uuid::new_v4();
    a.node()
        .state
        .ble_flights
        .lock()
        .unwrap()
        .queried_routes
        .insert(
            waiting,
            QueriedRoute {
                destination: b.id,
                label,
                link,
            },
        );
    let now = outbox::now_ms().unwrap();
    a.node()
        .state
        .note_ble_flight_confirmed(Uuid::new_v4(), b.id, now);
    assert!(
        a.node()
            .state
            .ble_flights
            .lock()
            .unwrap()
            .queried_routes
            .contains_key(&waiting),
        "a receipt with no matching flight must not clear the planned invalidation"
    );
    pipe.abort();
    a.stop().await;
    b.stop().await;
}

// ---------------------------------------------------------------------------
// Extra measurements: spaced B2b, silent-blackhole failover on BLE and Wi-Fi,
// and individually runnable real/scaled cases.
// ---------------------------------------------------------------------------

async fn setup_kind_triangle(
    kind: DiscoveryLinkKind,
) -> (Peer, Peer, Peer, SlowPipe, SlowPipe, SlowPipe) {
    let (mut a, mut b, mut c) = (
        Peer::new("A_kind"),
        Peer::new("B_kind"),
        Peer::new("C_kind"),
    );
    start_ble_peer(&mut c, &[]).await;
    start_ble_peer(&mut b, &[&a]).await;
    start_ble_peer(&mut a, &[&b]).await;
    let ab = slow_kind_pipe(&a, &b, "kind:ab", kind, false).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    timeout(Duration::from_secs(15), async {
        while a.node().status()["hello_received"] == 0 || b.node().status()["hello_received"] == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("A-B hellos");
    prime_route(&a, &b).await;
    let ac = slow_kind_pipe(&a, &c, "kind:ac", kind, false).await;
    let bc = slow_kind_pipe(&b, &c, "kind:bc", kind, false).await;
    a.wait_bound(2).await;
    b.wait_bound(2).await;
    c.wait_bound(2).await;
    wait_quiet(&ab, Duration::from_millis(400), Duration::from_secs(4)).await;
    wait_quiet(&ac, Duration::from_millis(400), Duration::from_secs(4)).await;
    wait_quiet(&bc, Duration::from_millis(400), Duration::from_secs(4)).await;
    (a, b, c, ab, ac, bc)
}

async fn measure_failover(label: &str, kind: DiscoveryLinkKind) {
    let (mut a, mut b, mut c, ab, ac, bc) = setup_kind_triangle(kind).await;
    let base_ev = EventSnap::take(&a, &b, Some(&c));
    let base_rx = b.events_named("text_received").len();
    // 1 byte/s: the direct link socket stays open but carries nothing.
    ab.set_rate(1);
    let start = Instant::now();
    let id = queue_text_sized(&a, b.id, "failover-01".into())
        .await
        .unwrap();
    timeout(Duration::from_secs(45), async {
        wait_delivered(&a, id, Duration::from_secs(45)).await;
    })
    .await
    .expect("failover delivered");
    let elapsed = start.elapsed();
    let end_ev = EventSnap::take(&a, &b, Some(&c));
    eprintln!(
        "FAILOVER[{label}] elapsed_ms={} receipt_queries={} redeliveries={} route={} c_forwarded={} b_received={} bytes_ac={} bytes_bc={}",
        elapsed.as_millis(),
        end_ev.receipt_request_sent - base_ev.receipt_request_sent,
        end_ev.redelivery_sent - base_ev.redelivery_sent,
        route_summary(&a, b.id),
        end_ev.c_forwarded - base_ev.c_forwarded,
        b.events_named("text_received").len() - base_rx,
        ac.total_bytes(),
        bc.total_bytes(),
    );
    ab.abort();
    ac.abort();
    bc.abort();
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_failover_ble() {
    measure_failover("ble", DiscoveryLinkKind::Ble).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_failover_wifi() {
    measure_failover("direct_wifi", DiscoveryLinkKind::DirectWifi).await;
}

/// B2b at real scale with one Look at text 10 and the next 60 s later at text 70.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_b2b_every_60s() {
    let (mut a, mut b, mut c) = (Peer::new("A_b2s"), Peer::new("B_b2s"), Peer::new("C_b2s"));
    start_ble_peer(&mut c, &[]).await;
    start_ble_peer(&mut b, &[&a]).await;
    start_ble_peer(&mut a, &[&b]).await;
    let ab = slow_ble_pipe(&a, &b, "ble:ab", false).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    timeout(Duration::from_secs(15), async {
        while a.node().status()["hello_received"] == 0 || b.node().status()["hello_received"] == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("A-B hellos");
    prime_route(&a, &b).await;
    wait_quiet(&ab, Duration::from_millis(400), Duration::from_secs(4)).await;

    let base_ev = EventSnap::take(&a, &b, Some(&c));
    ab.set_rate(3_500);
    let total_texts = 75usize;
    let connect_c_at = 10usize;
    let send_interval = Duration::from_secs(1);
    let look_at = [connect_c_at, connect_c_at + 60];
    let start = Instant::now();
    let mut queued: Vec<(usize, Uuid, Instant)> = Vec::new();
    let mut delivered_ms: HashMap<Uuid, u64> = HashMap::new();
    let mut refused = 0usize;
    let mut ac: Option<SlowPipe> = None;
    let mut bc: Option<SlowPipe> = None;
    let mut base_ac = 0usize;
    let mut base_bc = 0usize;
    let poll_delivered =
        |a: &Peer, queued: &[(usize, Uuid, Instant)], delivered_ms: &mut HashMap<Uuid, u64>| {
            let entries = a.node().state.outbox.lock().unwrap().list()["entries"]
                .as_array()
                .unwrap()
                .clone();
            for &(_, id, q_at) in queued {
                if !delivered_ms.contains_key(&id)
                    && entries
                        .iter()
                        .any(|e| e["message_id"] == id.to_string() && e["state"] == "delivered")
                {
                    delivered_ms.insert(id, q_at.elapsed().as_millis() as u64);
                }
            }
        };
    for i in 0..total_texts {
        if i == connect_c_at {
            let p_ac = slow_ble_pipe(&a, &c, "ble:ac", false).await;
            let p_bc = slow_ble_pipe(&b, &c, "ble:bc", false).await;
            p_ac.set_rate(25_000);
            p_bc.set_rate(25_000);
            base_ac = p_ac.total_bytes();
            base_bc = p_bc.total_bytes();
            a.wait_bound(2).await;
            b.wait_bound(2).await;
            c.wait_bound(2).await;
            ac = Some(p_ac);
            bc = Some(p_bc);
        }
        let target_at = start + send_interval * (i as u32);
        while Instant::now() < target_at {
            poll_delivered(&a, &queued, &mut delivered_ms);
            sleep(Duration::from_millis(20)).await;
        }
        if i >= connect_c_at {
            let _ = a
                .node()
                .request(Request::Network {
                    after: None,
                    contact: Some(b.id),
                    watching: true,
                    start: 0,
                })
                .await;
        }
        let text = format!("text-{i:02}");
        match queue_text_sized(&a, b.id, text).await {
            Ok(id) => queued.push((i, id, Instant::now())),
            Err(_) => refused += 1,
        }
        if look_at.contains(&i) {
            sleep(Duration::from_millis(50)).await;
            a.node()
                .state
                .discover(Input::Look { destination: b.id })
                .await;
        }
        poll_delivered(&a, &queued, &mut delivered_ms);
    }
    let settle_deadline = Instant::now() + Duration::from_secs(40);
    while Instant::now() < settle_deadline && delivered_ms.len() < queued.len() {
        poll_delivered(&a, &queued, &mut delivered_ms);
        sleep(Duration::from_millis(50)).await;
    }
    let mut all_lats: Vec<u64> = delivered_ms.values().copied().collect();
    all_lats.sort_unstable();
    let end_ev = EventSnap::take(&a, &b, Some(&c));
    let bytes_ac = ac.as_ref().map(|p| p.total_bytes() - base_ac).unwrap_or(0);
    let bytes_bc = bc.as_ref().map(|p| p.total_bytes() - base_bc).unwrap_or(0);
    eprintln!(
        "E126[B2b_every_60s] accepted={} refused={} delivered={} duplicates_on_b={} median_ms={} p90_ms={} max_ms={} delivered_share={:.3} bytes_ac={} bytes_bc={} c_forwarded={} originated={} route_invalidated={} route_found={} receipt_request_sent={} redelivery_sent={} route_end={}",
        queued.len(),
        refused,
        delivered_ms.len(),
        end_ev.b_duplicates - base_ev.b_duplicates,
        pct(&all_lats, 0.50),
        pct(&all_lats, 0.90),
        all_lats.last().copied().unwrap_or(0),
        delivered_ms.len() as f64 / queued.len().max(1) as f64,
        bytes_ac,
        bytes_bc,
        end_ev.c_forwarded - base_ev.c_forwarded,
        end_ev.originated - base_ev.originated,
        end_ev.route_invalidated - base_ev.route_invalidated,
        end_ev.route_found - base_ev.route_found,
        end_ev.receipt_request_sent - base_ev.receipt_request_sent,
        end_ev.redelivery_sent - base_ev.redelivery_sent,
        route_summary(&a, b.id),
    );
    ab.abort();
    if let Some(p) = ac {
        p.abort();
    }
    if let Some(p) = bc {
        p.abort();
    }
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_e118_scaled() {
    run_e118_case("10x_15000bps", 15_000, 1_000, Duration::from_secs(20)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_e118_real() {
    run_e118_case("real_1500bps", 1_500, 10_000, Duration::from_secs(90)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_b1a() {
    run_case_b1(CaseBConfig {
        label: "B1a_10x_15_25",
        total_texts: 60,
        send_interval: Duration::from_millis(100),
        receipt_wait_ms: 1_000,
        phase1_ab_bps: 80_000,
        phase1_ac_bps: 80_000,
        phase1_bc_bps: 80_000,
        switch_at: 19,
        phase2_ab_bps: 15_000,
        phase2_ac_bps: 25_000,
        phase2_bc_bps: 25_000,
        settle_timeout: Duration::from_secs(30),
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_b1b() {
    run_case_b1(CaseBConfig {
        label: "B1b_10x_sym_20",
        total_texts: 60,
        send_interval: Duration::from_millis(100),
        receipt_wait_ms: 1_000,
        phase1_ab_bps: 80_000,
        phase1_ac_bps: 80_000,
        phase1_bc_bps: 80_000,
        switch_at: 19,
        phase2_ab_bps: 20_000,
        phase2_ac_bps: 20_000,
        phase2_bc_bps: 20_000,
        settle_timeout: Duration::from_secs(30),
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_b1_real() {
    run_case_b1(CaseBConfig {
        label: "B1_real_1500_2500",
        total_texts: 60,
        send_interval: Duration::from_secs(1),
        receipt_wait_ms: 10_000,
        phase1_ab_bps: 8_000,
        phase1_ac_bps: 8_000,
        phase1_bc_bps: 8_000,
        switch_at: 19,
        phase2_ab_bps: 1_500,
        phase2_ac_bps: 2_500,
        phase2_bc_bps: 2_500,
        settle_timeout: Duration::from_secs(120),
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_b2a() {
    run_case_b2("B2a_network_watch", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_b2b() {
    run_case_b2("B2b_direct_look", true).await;
}

// ---------------------------------------------------------------------------
// Photos on slow links: text delay with and without the largest photo, at
// 1.5, 3.5 and 25 KB/s, with two phones and with a third phone in reach.
// ---------------------------------------------------------------------------

fn photo_jpeg(total: usize) -> Vec<u8> {
    let mut bytes = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x02,
    ];
    bytes.resize(total.saturating_sub(2), 0x40);
    bytes.push(0xFF);
    bytes.push(0xD9);
    bytes
}

fn photo_parts(thumbnail_len: usize, data_len: usize) -> (String, String) {
    let thumbnail = photo_jpeg(thumbnail_len);
    let data = photo_jpeg(data_len);
    (B64.encode(&thumbnail), B64.encode(&data))
}

async fn photo_list(peer: &Peer, contact: NodeId) -> Value {
    let reply = peer
        .node()
        .request(Request::ItemList {
            contact: Some(contact),
            group: None,
            start: 0,
            limit: None,
        })
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    reply.result.unwrap()
}

fn photo_row(list: &Value, id: Option<Uuid>, own: bool) -> Option<Value> {
    list["items"].as_array()?.iter().find_map(|row| {
        if row["own"] != own {
            return None;
        }
        if let Some(id) = id
            && row["id"] != id.to_string()
        {
            return None;
        }
        Some(row.clone())
    })
}

async fn photo_wait_progress(
    peer: &Peer,
    contact: NodeId,
    id: Uuid,
    at_least: u64,
    max_wait: Duration,
) {
    timeout(max_wait, async {
        loop {
            let list = photo_list(peer, contact).await;
            if let Some(row) = photo_row(&list, Some(id), true)
                && (row["progress"].as_u64().unwrap_or(0) >= at_least || row["state"] == "sent")
            {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("photo progress {at_least} never reached on {}", peer.name));
}

async fn photo_wait_sent(peer: &Peer, contact: NodeId, id: Uuid, max_wait: Duration) {
    timeout(max_wait, async {
        loop {
            let list = photo_list(peer, contact).await;
            if photo_row(&list, Some(id), true).is_some_and(|row| row["state"] == "sent") {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("photo not sent on {}", peer.name));
}

async fn photo_wait_received(peer: &Peer, contact: NodeId, max_wait: Duration) {
    timeout(max_wait, async {
        loop {
            let list = photo_list(peer, contact).await;
            if photo_row(&list, None, false).is_some_and(|row| row["state"] == "received") {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("photo not received on {}", peer.name));
}

/// Warm sessions and the photo capability with a tiny photo at full speed, then
/// delete everything so the measurement starts with empty stores.
async fn photo_warm(a: &Peer, b: &Peer) {
    let (thumbnail, data) = photo_parts(512, 1_024);
    let reply = a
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
            None,
        )
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    let id: Uuid = reply.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    photo_wait_sent(a, b.id, id, Duration::from_secs(30)).await;
    photo_wait_received(b, a.id, Duration::from_secs(30)).await;
    for peer in [a, b] {
        let reply = peer
            .node()
            .request(Request::ItemDeleteAll { kind: None })
            .await;
        assert!(reply.ok, "{:?}", reply.error);
    }
    timeout(Duration::from_secs(10), async {
        while !photo_list(a, b.id).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
            || !photo_list(b, a.id).await["items"]
                .as_array()
                .unwrap()
                .is_empty()
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("warm photo deleted");
}

async fn photo_text_delay(a: &Peer, to: NodeId, text: String, max_wait: Duration) -> Duration {
    let started = Instant::now();
    let id = queue_text_sized(a, to, text).await.unwrap();
    timeout(max_wait, async {
        while !is_delivered(a, id) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("text {id} not delivered in {max_wait:?} on {}", a.name));
    started.elapsed()
}

fn photo_resends(a: &Peer, events_before: usize) -> (usize, usize) {
    let events = a.events_named("redelivery_sent");
    let mut ids = std::collections::HashSet::new();
    for event in &events[events_before..] {
        if let Some(id) = event["details"]["message_id"].as_str() {
            ids.insert(id.to_owned());
        }
    }
    (ids.len(), events.len() - events_before)
}

fn photo_ms(times: &[Duration]) -> (u64, u64) {
    let mut sorted: Vec<u64> = times.iter().map(|d| d.as_millis() as u64).collect();
    sorted.sort_unstable();
    if sorted.is_empty() {
        return (0, 0);
    }
    (sorted[sorted.len() / 2], *sorted.last().unwrap())
}

async fn measure_photo_case(label: &str, rate_bps: u64, third: bool) {
    let (mut a, mut b, c, ab, ac, bc) = if third {
        let (a, b, c, ab, ac, bc) = setup_triangle().await;
        (a, b, Some(c), ab, Some(ac), Some(bc))
    } else {
        let (a, b, ab) = setup_pair(&format!("photo:{label}"), false).await;
        (a, b, None, ab, None, None)
    };
    photo_warm(&a, &b).await;
    wait_quiet(&ab, Duration::from_millis(400), Duration::from_secs(10)).await;
    if let Some(pipe) = &ac {
        wait_quiet(pipe, Duration::from_millis(400), Duration::from_secs(10)).await;
    }
    if let Some(pipe) = &bc {
        wait_quiet(pipe, Duration::from_millis(400), Duration::from_secs(10)).await;
    }

    ab.set_rate(rate_bps);
    // A third phone in reach has links of the same simulated speed as the
    // direct pair, so a relay route through it is never the cheaper choice.
    if let Some(pipe) = &ac {
        pipe.set_rate(rate_bps);
    }
    if let Some(pipe) = &bc {
        pipe.set_rate(rate_bps);
    }
    let route_start = route_summary(&a, b.id);
    let base_ev = EventSnap::take(&a, &b, c.as_ref());
    let base_ac = ac.as_ref().map(SlowPipe::total_bytes).unwrap_or(0);
    let base_bc = bc.as_ref().map(SlowPipe::total_bytes).unwrap_or(0);
    let redel_before = a.events_named("redelivery_sent").len();

    // Without a photo: five 512-byte texts, one after another.
    let mut base_times = Vec::new();
    for i in 0..5 {
        base_times.push(photo_text_delay(&a, b.id, make_512(i), Duration::from_secs(180)).await);
    }
    let no_photo_ev = EventSnap::take(&a, &b, c.as_ref());
    let (no_photo_resent, no_photo_copies) = photo_resends(&a, redel_before);
    let (base_med, base_max) = photo_ms(&base_times);

    // With the largest allowed photo (200 KiB data + 6 KiB thumbnail, 69 pieces).
    let redel_photo = a.events_named("redelivery_sent").len();
    let (thumbnail, data) = photo_parts(6 * 1024, 200 * 1024);
    let started = Instant::now();
    let reply = a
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
            None,
        )
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    let photo_id: Uuid = reply.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut loaded_times = Vec::new();
    for (n, threshold) in [5_u64, 25, 45, 65, 85].into_iter().enumerate() {
        photo_wait_progress(&a, b.id, photo_id, threshold, Duration::from_secs(2_400)).await;
        loaded_times
            .push(photo_text_delay(&a, b.id, make_512(100 + n), Duration::from_secs(300)).await);
    }
    photo_wait_sent(&a, b.id, photo_id, Duration::from_secs(2_400)).await;
    photo_wait_received(&b, a.id, Duration::from_secs(60)).await;
    let photo_took = started.elapsed();
    let photo_ev = EventSnap::take(&a, &b, c.as_ref());
    let (photo_resent, photo_copies) = photo_resends(&a, redel_photo);
    let (photo_med, photo_max) = photo_ms(&loaded_times);
    let photo_ms_total = photo_took.as_millis() as u64;
    let piece_avg = photo_ms_total / 69;

    let ac_bytes = ac.as_ref().map(|p| p.total_bytes() - base_ac).unwrap_or(0);
    let bc_bytes = bc.as_ref().map(|p| p.total_bytes() - base_bc).unwrap_or(0);
    let route_end = route_summary(&a, b.id);
    eprintln!(
        "PHOTO_MEASURE[{label}] rate_bps={rate_bps} third={third} \
no_photo: median_ms={base_med} max_ms={base_max} resent_texts={no_photo_resent} \
copies={no_photo_copies} duplicates={} ; \
with_photo: median_ms={photo_med} max_ms={photo_max} resent_texts={photo_resent} \
copies={photo_copies} duplicates={} ; \
photo_ms={photo_ms_total} pieces=69 piece_avg_ms={piece_avg} \
limit_ms={} over_one_piece_ms={} \
route_start=[{route_start}] route_end=[{route_end}] \
bytes_ac={ac_bytes} bytes_bc={bc_bytes} c_forwarded={}",
        no_photo_ev.b_duplicates - base_ev.b_duplicates,
        photo_ev.b_duplicates - no_photo_ev.b_duplicates,
        base_max + piece_avg,
        photo_max.saturating_sub(base_max + piece_avg),
        photo_ev.c_forwarded - base_ev.c_forwarded,
    );

    ab.abort();
    if let Some(pipe) = ac {
        pipe.abort();
    }
    if let Some(pipe) = bc {
        pipe.abort();
    }
    a.stop().await;
    b.stop().await;
    if let Some(mut c) = c {
        c.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_photos_1500_two_phones() {
    measure_photo_case("1500_two", 1_500, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_photos_3500_two_phones() {
    measure_photo_case("3500_two", 3_500, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_photos_25000_two_phones() {
    measure_photo_case("25000_two", 25_000, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_photos_1500_three_phones() {
    measure_photo_case("1500_three", 1_500, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_photos_3500_three_phones() {
    measure_photo_case("3500_three", 3_500, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn measure_photos_25000_three_phones() {
    measure_photo_case("25000_three", 25_000, true).await;
}
