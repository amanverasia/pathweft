//! Level 2 (spec section 5): full runs through a local iroh relay server on
//! 127.0.0.1, in this crate's own workspace. Run by hand before each merge
//! of the trial crate; never links into the shipped build.

use iroh::test_utils::run_relay_server;
use iroh::{EndpointAddr, RelayMap, RelayUrl, SecretKey};
use pathweft_iroh_trial::{IrohRunner, Limits, TestNet, test_relay_net};
use pathweft_node::{
    DirectMeasured, DirectNetKind, DirectNetworkFacts, DirectReadySignal, DirectRunRequest,
    DirectRunner, DirectRunnerOutcome, DirectVerdict,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

const RUN: &str = "00112233445566778899aabbccddeeff";

fn limits() -> Limits {
    Limits {
        dns: Duration::from_secs(2),
        bind: Duration::from_secs(2),
        online_total: Duration::from_secs(10),
        dial: Duration::from_secs(6),
        wait_caller: Duration::from_secs(10),
        handshake: Duration::from_secs(3),
        measure: Duration::from_millis(2000),
        echo: Duration::from_millis(100),
        last_echo_wait: Duration::from_secs(1),
        verdicts: Duration::from_secs(2),
        close_wait: Duration::from_secs(1),
        ep_close: Duration::from_secs(1),
        sample: Duration::from_millis(25),
        slot_wait: Duration::from_millis(500),
        ..Limits::default()
    }
}

fn secret(n: u8) -> [u8; 32] {
    [n; 32]
}

fn facts() -> DirectNetworkFacts {
    DirectNetworkFacts {
        kind: DirectNetKind::Mobile,
        metered: false,
        roaming: false,
        vpn: false,
        captive: false,
        validated: true,
        internet_chat: true,
        mobile_data_allowed: true,
        operator: None,
        v4: true,
        v6: false,
        network: 0,
    }
}

fn req(runner: &IrohRunner, own: [u8; 32], peer_secret: [u8; 32]) -> DirectRunRequest {
    DirectRunRequest {
        run: RUN.to_owned(),
        peer_key: runner.public_key(&peer_secret),
        own_secret: zeroize::Zeroizing::new(own),
        facts: facts(),
    }
}

fn relay_runner(map: RelayMap, url: RelayUrl, clear_ip: bool, lim: Limits) -> IrohRunner {
    IrohRunner::with_test_net(TestNet {
        relay: Some((
            map,
            url,
            Some(iroh::tls::CaTlsConfig::insecure_skip_verify()),
        )),
        peer_ip: None,
        allow_ip_caller: false,
        clear_ip_transports: clear_ip,
        idle_timeout: None,
        limits: lim,
        fault: None,
        ..TestNet::default()
    })
}

fn word(o: &DirectRunnerOutcome) -> &'static str {
    match o {
        DirectRunnerOutcome::Measured(_) => "measured",
        DirectRunnerOutcome::DialFailed => "dialfailed",
        DirectRunnerOutcome::NobodyConnected => "nobody",
        DirectRunnerOutcome::PeerStopped => "peerstopped",
        DirectRunnerOutcome::RelayDown => "relaydown",
        DirectRunnerOutcome::Error => "error",
    }
}

fn ready() -> (DirectReadySignal, tokio::sync::oneshot::Receiver<()>) {
    DirectReadySignal::new(Arc::new(Notify::new()))
}

fn measured(o: &DirectRunnerOutcome) -> &DirectMeasured {
    match o {
        DirectRunnerOutcome::Measured(m) => m,
        other => panic!("expected Measured, got {}", word(other)),
    }
}

// R1: full run through the relay, ends direct.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r1_full_run_direct() {
    let (map, url, _server) = run_relay_server().await.expect("relay server");
    let ans = relay_runner(map.clone(), url.clone(), false, limits());
    let ask = relay_runner(map, url, false, limits());
    let a_sec = secret(101);
    let b_sec = secret(102);
    let (sig, _rx) = ready();
    let af = ans.answer(req(&ans, a_sec, b_sec), sig);
    let bf = ask.dial(req(&ask, b_sec, a_sec));
    let (a, b) = tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(af, bf) })
        .await
        .expect("run timed out");
    for (label, o) in [("answerer", &a), ("asker", &b)] {
        let m = measured(o);
        assert_eq!(m.verdict, DirectVerdict::Direct, "{label}");
        assert_eq!(m.peer_verdict, Some(DirectVerdict::Direct), "{label}");
    }
}

// R2: ends relay when one side has no IP transports.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r2_forced_relay() {
    let (map, url, _server) = run_relay_server().await.expect("relay server");
    let ans = relay_runner(map.clone(), url.clone(), false, limits());
    let ask = relay_runner(map, url, true, limits());
    let a_sec = secret(103);
    let b_sec = secret(104);
    let (sig, _rx) = ready();
    let af = ans.answer(req(&ans, a_sec, b_sec), sig);
    let bf = ask.dial(req(&ask, b_sec, a_sec));
    let (a, b) = tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(af, bf) })
        .await
        .expect("run timed out");
    for (label, o) in [("answerer", &a), ("asker", &b)] {
        let m = measured(o);
        assert_eq!(m.verdict, DirectVerdict::Relay, "{label}");
        assert_eq!(m.peer_verdict, Some(DirectVerdict::Relay), "{label}");
        assert_eq!(m.path, None, "{label}");
        assert!(m.rtt_direct_ms.is_none(), "{label}");
    }
}

// R3: wrong key through relay never answered; right one still gets in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_wrong_key_through_relay() {
    let (map, url, _server) = run_relay_server().await.expect("relay server");
    let ans = relay_runner(map.clone(), url.clone(), false, limits());
    let a_sec = secret(105);
    let b_sec = secret(106);
    let third_sec = secret(107);
    let (sig, mut rx) = ready();
    let ans = Arc::new(ans);
    let af = {
        let r = ans.clone();
        tokio::spawn(async move { r.answer(req(&r, a_sec, b_sec), sig).await })
    };
    // Wait until the answerer is online at the relay (ready signal).
    tokio::time::timeout(Duration::from_secs(15), &mut rx)
        .await
        .expect("ready not signalled")
        .expect("ready channel");
    // Third endpoint with the wrong key dials through the relay.
    let raw = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .secret_key(SecretKey::from_bytes(&third_sec))
        .alpns(vec![pathweft_iroh_trial::ALPN.to_vec()])
        .relay_mode(iroh::RelayMode::Custom(map.clone()))
        .ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify())
        .bind()
        .await
        .expect("raw bind");
    let peer = iroh::EndpointId::from_bytes(SecretKey::from_bytes(&a_sec).public().as_bytes())
        .expect("peer");
    let addr = EndpointAddr::new(peer).with_relay_url(url.clone());
    let attempt = tokio::time::timeout(
        Duration::from_secs(3),
        raw.connect(addr, pathweft_iroh_trial::ALPN),
    )
    .await;
    assert!(
        !matches!(attempt, Ok(Ok(_))),
        "wrong key through relay must not connect"
    );
    drop(raw);
    // The right asker still gets in on the same answerer run.
    let ask = relay_runner(map, url, false, limits());
    let bf = ask.dial(req(&ask, b_sec, a_sec));
    let (a, b) = tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(af, bf) })
        .await
        .expect("run timed out");
    let a = a.expect("answerer join");
    assert_eq!(measured(&a).verdict, DirectVerdict::Direct);
    assert_eq!(measured(&b).verdict, DirectVerdict::Direct);
}

// R4: direct IP caller ignored while the relay is in use.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r4_direct_caller_ignored_on_relay() {
    let (map, url, _server) = run_relay_server().await.expect("relay server");
    let ans = relay_runner(map.clone(), url.clone(), false, limits());
    let bound_rx = ans.bound_receiver();
    let a_sec = secret(108);
    let b_sec = secret(109);
    let (sig, mut rx) = ready();
    let ans = Arc::new(ans);
    let af = {
        let r = ans.clone();
        tokio::spawn(async move { r.answer(req(&r, a_sec, b_sec), sig).await })
    };
    tokio::time::timeout(Duration::from_secs(15), &mut rx)
        .await
        .expect("ready not signalled")
        .expect("ready channel");
    // The answerer's bound loopback address, reported by the test hook
    // (iroh bound port 0; no probe-and-release race).
    let pinned: std::net::SocketAddr = tokio::time::timeout(Duration::from_secs(10), bound_rx)
        .await
        .expect("bound address not reported")
        .expect("bound channel closed");
    // Counting forwarder between a raw direct caller and the answerer.
    let fwd_sock = Arc::new(
        tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("fwd"),
    );
    let fwd_addr = fwd_sock.local_addr().expect("fwd addr");
    let returned = Arc::new(AtomicUsize::new(0));
    let forwarded = Arc::new(AtomicUsize::new(0));
    {
        let sock = fwd_sock.clone();
        let ret = returned.clone();
        let fwd_count = forwarded.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 65535];
            let mut caller: Option<std::net::SocketAddr> = None;
            loop {
                let (n, src) = match sock.recv_from(&mut buf).await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                if src == pinned {
                    if let Some(c) = caller {
                        ret.fetch_add(n, Ordering::SeqCst);
                        let _ = sock.send_to(&buf[..n], c).await;
                    }
                } else {
                    caller = Some(src);
                    fwd_count.fetch_add(n, Ordering::SeqCst);
                    let _ = sock.send_to(&buf[..n], pinned).await;
                }
            }
        });
    }
    let raw = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .secret_key(SecretKey::from_bytes(&b_sec))
        .alpns(vec![pathweft_iroh_trial::ALPN.to_vec()])
        .relay_mode(iroh::RelayMode::Disabled)
        .bind_addr("127.0.0.1:0")
        .expect("bind addr")
        .bind()
        .await
        .expect("raw bind");
    let peer = iroh::EndpointId::from_bytes(SecretKey::from_bytes(&a_sec).public().as_bytes())
        .expect("peer");
    let addr = EndpointAddr::new(peer).with_ip_addr(fwd_addr);
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        raw.connect(addr, pathweft_iroh_trial::ALPN),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        forwarded.load(Ordering::SeqCst) > 0,
        "direct caller packets never reached the answerer"
    );
    assert_eq!(
        returned.load(Ordering::SeqCst),
        0,
        "direct caller got bytes back while relay in use"
    );
    drop(raw);
    let ask = relay_runner(map, url, false, limits());
    let bf = ask.dial(req(&ask, b_sec, a_sec));
    let (a, b) = tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(af, bf) })
        .await
        .expect("run timed out");
    let a = a.expect("answerer join");
    assert_eq!(measured(&a).verdict, DirectVerdict::Direct);
    assert_eq!(measured(&b).verdict, DirectVerdict::Direct);
}

// R5: relay not running; stopped while waiting and while dialling.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_relay_down_cases() {
    // (a) Relay never running: answerer never signals ready, RelayDown.
    {
        let (map, url, server) = run_relay_server().await.expect("relay server");
        drop(server);
        let mut lim = limits();
        lim.online_total = Duration::from_secs(3);
        let ans = relay_runner(map.clone(), url.clone(), false, lim);
        let (sig, mut rx) = ready();
        let out = tokio::time::timeout(
            Duration::from_secs(10),
            ans.answer(req(&ans, secret(110), secret(111)), sig),
        )
        .await
        .expect("stuck");
        assert_eq!(out, DirectRunnerOutcome::RelayDown, "{}", word(&out));
        // The signal was dropped without firing: the receiver resolves Err.
        let r = tokio::time::timeout(Duration::from_secs(2), &mut rx).await;
        assert!(
            matches!(r, Ok(Err(_))),
            "ready must not be signalled when relay is down"
        );
        let ask = relay_runner(map, url, false, lim);
        let out = tokio::time::timeout(
            Duration::from_secs(10),
            ask.dial(req(&ask, secret(111), secret(110))),
        )
        .await
        .expect("stuck");
        assert_eq!(out, DirectRunnerOutcome::RelayDown, "asker {}", word(&out));
    }
    // (b) Relay stopped while the answerer waits for the caller.
    {
        let (map, url, server) = run_relay_server().await.expect("relay server");
        let mut lim = limits();
        lim.wait_caller = Duration::from_secs(3);
        let ans = relay_runner(map, url, false, lim);
        let (sig, mut rx) = ready();
        let af = ans.answer(req(&ans, secret(112), secret(113)), sig);
        tokio::time::timeout(Duration::from_secs(10), &mut rx)
            .await
            .expect("ready not signalled")
            .expect("ready channel");
        drop(server);
        let out = tokio::time::timeout(Duration::from_secs(15), af)
            .await
            .expect("stuck");
        assert_eq!(out, DirectRunnerOutcome::RelayDown, "{}", word(&out));
    }
    // (c) Relay stopped while dialling: drop it just after the asker
    // starts (its online wait/dial then runs against a dead relay).
    {
        let (map, url, server) = run_relay_server().await.expect("relay server");
        let mut lim = limits();
        lim.dial = Duration::from_secs(4);
        lim.online_total = Duration::from_secs(3);
        let ask = relay_runner(map, url, false, lim);
        let bf = ask.dial(req(&ask, secret(115), secret(114)));
        tokio::time::sleep(Duration::from_millis(250)).await;
        drop(server);
        let out = tokio::time::timeout(Duration::from_secs(20), bf)
            .await
            .expect("stuck");
        assert_eq!(out, DirectRunnerOutcome::RelayDown, "{}", word(&out));
    }
}

// R6: ready signalled, but nobody dials.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r6_ready_but_nobody_dials() {
    let (map, url, _server) = run_relay_server().await.expect("relay server");
    let mut lim = limits();
    lim.wait_caller = Duration::from_millis(1500);
    let ans = relay_runner(map, url, false, lim);
    let (sig, mut rx) = ready();
    let af = ans.answer(req(&ans, secret(116), secret(117)), sig);
    tokio::time::timeout(Duration::from_secs(10), &mut rx)
        .await
        .expect("ready not signalled")
        .expect("ready channel");
    let out = tokio::time::timeout(Duration::from_secs(15), af)
        .await
        .expect("stuck");
    assert_eq!(out, DirectRunnerOutcome::DialFailed, "{}", word(&out));
}

// R7: during a run, every *connected* remote socket endpoint owned by
// this process is 127.0.0.1, and the relay's HTTPS port appears among
// them. UDP targets cannot be seen here: iroh's UDP sockets are
// unconnected, so /proc shows no remote address for them. The stronger
// whole-run proof is the `unshare -rn` run (only `lo` exists there).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r7_only_loopback_targets() {
    let (map, url, _server) = run_relay_server().await.expect("relay server");
    let https_port = url.port_or_known_default();
    let ans = relay_runner(map.clone(), url.clone(), false, limits());
    let ask = relay_runner(map, url, false, limits());
    let a_sec = secret(118);
    let b_sec = secret(119);
    let (sig, _rx) = ready();
    let ans = Arc::new(ans);
    let ask = Arc::new(ask);
    let pair = tokio::spawn(async move {
        let af = ans.answer(req(&ans, a_sec, b_sec), sig);
        let bf = ask.dial(req(&ask, b_sec, a_sec));
        tokio::join!(af, bf)
    });
    let mut saw_relay_https = false;
    let mut saw_udp_socket = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (udp_remotes, tcp_remotes, udp_locals) = read_proc_remotes();
        for r in udp_remotes.iter().chain(tcp_remotes.iter()) {
            assert!(
                r.starts_with("0100007F:") || r.starts_with("00000000000000000000000001000000:"),
                "non-loopback remote endpoint during run: {r}"
            );
        }
        if tcp_remotes.iter().any(|r| {
            let p = u16::from_str_radix(r.rsplit(':').next().unwrap_or(""), 16).unwrap_or(0);
            https_port == Some(p)
        }) {
            saw_relay_https = true;
        }
        if !udp_locals.is_empty() {
            saw_udp_socket = true;
        }
        if pair.is_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(std::time::Instant::now() < deadline, "run timed out");
    }
    let (a, b) = pair.await.expect("pair join");
    assert!(saw_relay_https, "no HTTPS relay connection observed");
    assert!(saw_udp_socket, "no owned UDP socket observed");
    assert_eq!(measured(&a).verdict, DirectVerdict::Direct);
    assert_eq!(measured(&b).verdict, DirectVerdict::Direct);
}

fn read_proc_remotes() -> (Vec<String>, Vec<String>, Vec<String>) {
    // Only sockets owned by this process (inode match via /proc/self/fd),
    // so unrelated sockets in the same network namespace do not count.
    let mut inodes: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/proc/self/fd") {
        for e in rd.flatten() {
            if let Ok(target) = std::fs::read_link(e.path()) {
                let t = target.to_string_lossy();
                if let Some(inner) = t.strip_prefix("socket:[")
                    && let Some(n) = inner.strip_suffix(']')
                {
                    inodes.push(n.to_owned());
                }
            }
        }
    }
    fn rows(path: &str, inodes: &[String]) -> Vec<(String, String)> {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        text.lines()
            .skip(1)
            .filter_map(|line| {
                let f: Vec<&str> = line.split_whitespace().collect();
                // columns: sl, local, rem, st, tx, tr, retrnsmt, uid, timeout, inode
                if f.len() > 9 && inodes.iter().any(|i| *i == f[9]) {
                    Some((f[1].to_owned(), f[2].to_owned()))
                } else {
                    None
                }
            })
            .collect()
    }
    let mut udp = rows("/proc/self/net/udp", &inodes);
    udp.extend(rows("/proc/self/net/udp6", &inodes));
    let mut tcp = rows("/proc/self/net/tcp", &inodes);
    tcp.extend(rows("/proc/self/net/tcp6", &inodes));
    let keep = |r: &String| r != "00000000:0000" && r != "00000000000000000000000000000000:0000";
    let udp_locals: Vec<String> = udp.iter().map(|(l, _)| l.clone()).collect();
    (
        udp.into_iter()
            .map(|(_, r)| r)
            .filter(|r| keep(r))
            .collect(),
        tcp.into_iter()
            .map(|(_, r)| r)
            .filter(|r| keep(r))
            .collect(),
        udp_locals,
    )
}

// R8 (finding 5): relay dies mid-measure on a relay-only run. With no IP
// path ever seen and no peer verdict, both sides must record RelayDown,
// not a counted Measured failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8_relay_dies_mid_measure() {
    let (map, url, server) = run_relay_server().await.expect("relay server");
    let mut lim = limits();
    lim.measure = Duration::from_secs(8);
    lim.echo = Duration::from_millis(200);
    lim.wait_caller = Duration::from_secs(15);
    let mk = |clear_ip: bool| {
        IrohRunner::with_test_net(TestNet {
            relay: Some((
                map.clone(),
                url.clone(),
                Some(iroh::tls::CaTlsConfig::insecure_skip_verify()),
            )),
            peer_ip: None,
            allow_ip_caller: false,
            clear_ip_transports: clear_ip,
            idle_timeout: Some(Duration::from_millis(500)),
            limits: lim,
            fault: None,
            ..TestNet::default()
        })
    };
    let ans = mk(false);
    let ask = mk(true);
    let a_sec = secret(120);
    let b_sec = secret(121);
    let (sig, mut rx) = ready();
    let af = ans.answer(req(&ans, a_sec, b_sec), sig);
    tokio::time::timeout(Duration::from_secs(15), &mut rx)
        .await
        .expect("ready not signalled")
        .expect("ready channel");
    let bf = ask.dial(req(&ask, b_sec, a_sec));
    // Let the run get well into measuring, then kill the relay.
    tokio::time::sleep(Duration::from_secs(3)).await;
    drop(server);
    let (a, b) = tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(af, bf) })
        .await
        .expect("run timed out");
    assert_eq!(a, DirectRunnerOutcome::RelayDown, "answerer {}", word(&a));
    assert_eq!(b, DirectRunnerOutcome::RelayDown, "asker {}", word(&b));
}

// R8 variant (finding B): same relay death mid-measure but with the
// *default* QUIC idle timeout, so the connection never closes inside
// the run: the asker must excuse via the await-peer verdict deadline,
// not via a close. On the old code this recorded Measured{Relay, None}.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r8b_relay_dies_mid_measure_default_idle() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    // Relay in a child process so it can be SIGKILLed mid-measure:
    // dropping the in-process server only drains gracefully and keeps
    // serving established sessions (measured).
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_relay_server"))
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn relay child");
    let mut lines = BufReader::new(child.stdout.take().expect("child stdout")).lines();
    let hello = tokio::time::timeout(Duration::from_secs(15), lines.next_line())
        .await
        .expect("relay child silent")
        .expect("relay child read")
        .expect("relay child line");
    let mut it = hello.split_whitespace();
    let url: RelayUrl = it.next().expect("url").parse().expect("relay url");
    let quic_port: u16 = it.next().expect("quic port").parse().expect("quic port");
    let mut relay_cfg = iroh::RelayConfig::from(url.clone());
    if let Some(q) = &mut relay_cfg.quic {
        q.port = quic_port;
    }
    let map = RelayMap::from(relay_cfg);
    let mut lim = limits();
    // Long measure so the kill lands well before LAST.
    lim.measure = Duration::from_secs(20);
    lim.echo = Duration::from_secs(1);
    lim.wait_caller = Duration::from_secs(15);
    lim.verdicts = Duration::from_secs(2);
    let mk = |clear_ip: bool| {
        IrohRunner::with_test_net(TestNet {
            relay: Some((
                map.clone(),
                url.clone(),
                Some(iroh::tls::CaTlsConfig::insecure_skip_verify()),
            )),
            peer_ip: None,
            allow_ip_caller: false,
            clear_ip_transports: clear_ip,
            idle_timeout: None,
            limits: lim,
            fault: None,
            ..TestNet::default()
        })
    };
    let ans = mk(false);
    let ask = mk(true);
    let a_sec = secret(124);
    let b_sec = secret(125);
    let (sig, mut rx) = ready();
    let af = ans.answer(req(&ans, a_sec, b_sec), sig);
    tokio::time::timeout(Duration::from_secs(15), &mut rx)
        .await
        .expect("ready not signalled")
        .expect("ready channel");
    let ask = Arc::new(ask);
    let bf = {
        let r = ask.clone();
        tokio::spawn(async move { r.dial(req(&r, b_sec, a_sec)).await })
    };
    // Well into measuring (handshake+echoes done, LAST is ~20 s of
    // measure away), then kill the relay process outright.
    tokio::time::sleep(Duration::from_secs(6)).await;
    child.kill().await.expect("kill relay child");
    // The asker must excuse at its verdict deadline (measure end +
    // waits + probe), without waiting for QUIC idle to close it.
    let b = tokio::time::timeout(Duration::from_secs(45), bf)
        .await
        .expect("asker timed out")
        .expect("asker join");
    assert_eq!(b, DirectRunnerOutcome::RelayDown, "asker {}", word(&b));
    // The answerer with default idle may still be waiting for the
    // connection to close; stop it and require a prompt PeerStopped.
    ans.stop();
    let a = tokio::time::timeout(Duration::from_secs(10), af)
        .await
        .expect("answerer stuck after stop");
    assert!(
        a == DirectRunnerOutcome::RelayDown || a == DirectRunnerOutcome::PeerStopped,
        "answerer {}",
        word(&a)
    );
}

// R9 (finding 2): the probe's first attempts get no answer for over a
// second (the relay listener is gone, then a plain listener opens on
// the relay port midway through the probe window). The relay must
// still count as up (iroh status connected + probe eventually succeeds
// inside the 4 s budget), so a nobody-dials answerer records
// DialFailed, not RelayDown. The old 400 ms single-attempt probe
// recorded RelayDown here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r9_probe_late_listener() {
    let (map, url, server) = run_relay_server().await.expect("relay server");
    let https_port = url.port_or_known_default().expect("https port");
    let mut lim = limits();
    lim.wait_caller = Duration::from_secs(3);
    let ans = relay_runner(map, url, false, lim);
    let (sig, mut rx) = ready();
    let af = ans.answer(req(&ans, secret(122), secret(123)), sig);
    tokio::time::timeout(Duration::from_secs(15), &mut rx)
        .await
        .expect("ready not signalled")
        .expect("ready channel");
    let ready_at = std::time::Instant::now();
    drop(server);
    // Open a plain listener on the relay HTTPS port well inside the
    // probe window (probe starts at ~ready+3s on wait expiry; 4 s of
    // retries follow). Generous margins on both sides.
    let opener = tokio::spawn(async move {
        let until = ready_at + Duration::from_millis(4500);
        tokio::time::sleep_until(tokio::time::Instant::from_std(until)).await;
        let mut last_err = None;
        for _ in 0..50 {
            match std::net::TcpListener::bind(("127.0.0.1", https_port)) {
                Ok(l) => {
                    // Hold the listener on a detached thread and drain
                    // connects (a tokio blocking task would hang the
                    // test runtime's shutdown forever).
                    std::thread::spawn(move || {
                        for s in l.incoming() {
                            drop(s);
                        }
                    });
                    return;
                }
                Err(e) => last_err = Some(e),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("late listener never bound: {last_err:?}");
    });
    let out = tokio::time::timeout(Duration::from_secs(20), af)
        .await
        .expect("answerer stuck");
    let _ = tokio::time::timeout(Duration::from_secs(5), opener).await;
    assert_eq!(out, DirectRunnerOutcome::DialFailed, "{}", word(&out));
}

// T10 (step 3, section 6.3): a full run through android_relay's own
// certificate and test_relay_net, by address and by localhost; a
// different certificate gives relay_down. The test path really checks
// certificates (custom roots, never insecure_skip_verify).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t10_android_relay_certificate_by_address_and_name() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_android_relay"))
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn android_relay");
    let mut lines = BufReader::new(child.stdout.take().expect("child stdout")).lines();
    let hello = tokio::time::timeout(Duration::from_secs(15), lines.next_line())
        .await
        .expect("android_relay silent")
        .expect("android_relay read")
        .expect("android_relay line");
    let payload: serde_json::Value = serde_json::from_str(&hello).expect("relay payload");
    let url: String = payload["url"].as_str().expect("url").to_owned();
    let quic_port = payload["quic_port"].as_u64().expect("quic_port") as u16;
    let cert_hex = payload["cert"].as_str().expect("cert");
    let mut cert = Vec::new();
    let mut i = 0;
    while i + 1 < cert_hex.len() {
        cert.push(u8::from_str_radix(&cert_hex[i..i + 2], 16).expect("cert hex"));
        i += 2;
    }
    assert!(!cert.is_empty());
    let https_port: u16 = url
        .rsplit(':')
        .next()
        .expect("port")
        .trim_matches('/')
        .parse()
        .expect("https port");
    let cert_runner = |u: &str, c: Vec<u8>, lim: Limits| {
        IrohRunner::with_test_net(test_relay_net(u, quic_port, c, lim).expect("test relay net"))
    };
    // By address (127.0.0.1 stands in for the emulator's 10.0.2.2 here)
    // and by name (localhost, resolved through getaddrinfo).
    for (step, host_url) in [
        ("address", format!("https://127.0.0.1:{https_port}")),
        ("name", format!("https://localhost:{https_port}")),
    ] {
        let ans = Arc::new(cert_runner(&host_url, cert.clone(), limits()));
        let ask = Arc::new(cert_runner(&host_url, cert.clone(), limits()));
        let a_sec = secret(200 + step.len() as u8);
        let b_sec = secret(210 + step.len() as u8);
        let (sig, _rx) = ready();
        let af = {
            let r = ans.clone();
            tokio::spawn(async move { r.answer(req(&r, a_sec, b_sec), sig).await })
        };
        let bf = {
            let r = ask.clone();
            tokio::spawn(async move { r.dial(req(&r, b_sec, a_sec)).await })
        };
        let (a, b) = tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(af, bf) })
            .await
            .expect("run timed out");
        let a = a.expect("answerer join");
        let b = b.expect("asker join");
        for (label, outcome) in [("answerer", &a), ("asker", &b)] {
            let m = measured(outcome);
            assert!(
                m.peer_verdict.is_some(),
                "{step} {label}: verdicts were not exchanged"
            );
        }
    }
    // A different certificate is not trusted: the relay reads as down.
    // A different, well-formed certificate: verification must fail.
    let wrong = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()])
        .expect("wrong cert")
        .cert
        .der()
        .to_vec();
    let mut lim = limits();
    lim.online_total = Duration::from_secs(2);
    let ans = cert_runner(&format!("https://127.0.0.1:{https_port}"), wrong, lim);
    let (sig, _rx) = ready();
    let out = tokio::time::timeout(
        Duration::from_secs(15),
        ans.answer(req(&ans, secret(220), secret(221)), sig),
    )
    .await
    .expect("stuck");
    assert_eq!(
        out,
        DirectRunnerOutcome::RelayDown,
        "wrong cert: {}",
        word(&out)
    );
    child.kill().await.expect("kill android_relay");
}
