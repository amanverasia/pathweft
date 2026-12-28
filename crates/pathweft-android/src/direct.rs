//! iroh trial (D-97), step 3: the Android side of the runner.
//!
//! Shipped builds create the one process-wide runner at node start and hand
//! it to the node. They have three operations, what the switch and its page
//! need (step 4): `direct_status`, `direct_set` and `direct_test_now`. The
//! app calls them only while `DirectTrial.SHOWN` (DirectCheck.kt) is true.
//! Every other `direct_*` operation below exists only under the
//! `direct-test` cargo feature, which a release refuses (build script and
//! `check_release.py`). With that feature the runner stays absent
//! until `direct_test_relay` installs a local test relay, so test builds
//! never contact the shipped relay either (decision 7).
#[cfg(feature = "direct-test")]
use anyhow::ensure;
use anyhow::{Context, Result, bail};
use pathweft_iroh_trial::IrohRunner;
#[cfg(feature = "direct-test")]
use pathweft_node::{
    DirectNetKind, DirectNetworkFacts, DirectOperator, DirectPath, DirectReadySignal,
    DirectRunRequest, DirectRunnerOutcome, DirectVerdict,
};
use pathweft_node::{DirectRunner, Response};
use serde::Deserialize;
#[cfg(feature = "direct-test")]
use serde_json::{Value, json};
#[cfg(feature = "direct-test")]
use std::net::IpAddr;
#[cfg(feature = "direct-test")]
use std::panic::AssertUnwindSafe;
use std::panic::UnwindSafe;
#[cfg(feature = "direct-test")]
use std::path::Path;
use std::sync::Arc;
#[cfg(feature = "direct-test")]
use std::sync::Mutex;
#[cfg(not(feature = "direct-test"))]
use std::sync::OnceLock;
#[cfg(feature = "direct-test")]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(panic = "abort")]
compile_error!("the iroh trial and the JNI boundary need unwinding");

/// None when it cannot be made: the app then runs as before, without the trial.
#[cfg_attr(feature = "direct-test", allow(dead_code))]
pub(super) fn create(
    make: impl FnOnce() -> Arc<dyn DirectRunner> + UnwindSafe,
) -> Option<Arc<dyn DirectRunner>> {
    std::panic::catch_unwind(make).ok()
}

/// The runner for a bridge: in tests, the injected fake when one is set.
pub(super) fn runner_for(bridge: &super::Bridge) -> Option<Arc<dyn DirectRunner>> {
    #[cfg(test)]
    if bridge.direct_runner_absent {
        return None;
    }
    #[cfg(test)]
    if let Some(runner) = &bridge.direct_runner {
        return Some(runner.clone());
    }
    #[cfg(not(test))]
    let _ = bridge;
    runner()
}

#[cfg(not(feature = "direct-test"))]
pub(super) fn runner() -> Option<Arc<dyn DirectRunner>> {
    static RUNNER: OnceLock<Option<Arc<dyn DirectRunner>>> = OnceLock::new();
    RUNNER
        .get_or_init(|| create(|| Arc::new(IrohRunner::new()) as Arc<dyn DirectRunner>))
        .clone()
}

#[cfg(feature = "direct-test")]
static TEST_RUNNER: Mutex<Option<Arc<dyn DirectRunner>>> = Mutex::new(None);

/// None until `direct_test_relay` was called.
#[cfg(feature = "direct-test")]
pub(super) fn runner() -> Option<Arc<dyn DirectRunner>> {
    TEST_RUNNER
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

#[cfg(feature = "direct-test")]
fn set_test_runner(runner: Option<Arc<dyn DirectRunner>>) {
    *TEST_RUNNER.lock().unwrap_or_else(|p| p.into_inner()) = runner;
}

// --- the switch (every build) -----------------------------------------------

/// What the switch and its page need. Errors are fixed words: nothing from the
/// node or iroh is passed on.
pub(super) fn switch_dispatch(
    bridge: &mut super::Bridge,
    operation: &str,
    payload: &str,
) -> Result<Response> {
    match operation {
        "direct_status" => {
            let host = bridge.host.as_ref().context("node is stopped")?;
            Ok(Response::success(host.node.direct_status()))
        }
        "direct_set" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Request {
                on: bool,
            }
            let request: Request =
                serde_json::from_str(payload).context("invalid direct request")?;
            let host = bridge.host.as_ref().context("node is stopped")?;
            let answer = host
                .runtime
                .block_on(host.node.direct_set(request.on))
                .map_err(|_| anyhow::anyhow!("direct set failed"))?;
            Ok(Response::success(answer))
        }
        // D-122: turns the switch on once for a person who never chose.
        "direct_default_on" => {
            let host = bridge.host.as_ref().context("node is stopped")?;
            let answer = host
                .runtime
                .block_on(host.node.direct_default_on())
                .map_err(|_| anyhow::anyhow!("direct set failed"))?;
            Ok(Response::success(answer))
        }
        "direct_test_now" => {
            let host = bridge.host.as_ref().context("node is stopped")?;
            Ok(Response::success(
                host.runtime.block_on(host.node.direct_test_now()),
            ))
        }
        _ => bail!("unknown native operation"),
    }
}

// --- test-only operations (direct-test feature) -----------------------------

#[cfg(feature = "direct-test")]
const TEST_BUILD_MARKER: &str = "pathweft-direct-test-build";

#[cfg(feature = "direct-test")]
struct RelayParams {
    url: String,
    quic_port: u16,
    cert: Vec<u8>,
}

#[cfg(feature = "direct-test")]
static RELAY_PARAMS: Mutex<Option<RelayParams>> = Mutex::new(None);

#[cfg(feature = "direct-test")]
struct ProbeState {
    done: bool,
    result: Option<Value>,
}

#[cfg(feature = "direct-test")]
static PROBE: Mutex<Option<ProbeState>> = Mutex::new(None);

#[cfg(feature = "direct-test")]
fn probe_lock() -> std::sync::MutexGuard<'static, Option<ProbeState>> {
    PROBE.lock().unwrap_or_else(|p| p.into_inner())
}

/// Refuse any relay URL whose host is not a local one.
#[cfg(feature = "direct-test")]
fn relay_host_ok(url: &str) -> bool {
    // Any '@' refuses the URL: `https://localhost:1@example.com/` would
    // otherwise look local here while the real host is example.com.
    if url.contains('@') {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', ':', '#', '?']).next().unwrap_or("");
    matches!(host, "10.0.2.2" | "127.0.0.1" | "localhost")
}

#[cfg(feature = "direct-test")]
fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || text.len() > 8192 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let val = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut i = 0;
    while i < bytes.len() {
        out.push((val(bytes[i])? << 4) | val(bytes[i + 1])?);
        i += 2;
    }
    Some(out)
}

#[cfg(feature = "direct-test")]
pub(super) fn dispatch(
    bridge: &mut super::Bridge,
    _directory: &Path,
    operation: &str,
    payload: &str,
) -> Result<Response> {
    match operation {
        "direct_test_relay" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Request {
                url: String,
                quic_port: u16,
                cert: String,
            }
            let request: Request =
                serde_json::from_str(payload).context("invalid direct relay request")?;
            ensure!(
                relay_host_ok(&request.url),
                "direct relay must be a local address"
            );
            let cert = hex_bytes(&request.cert).context("invalid direct relay certificate")?;
            ensure!(!cert.is_empty(), "invalid direct relay certificate");
            let net = pathweft_iroh_trial::test_relay_net(
                &request.url,
                request.quic_port,
                cert.clone(),
                pathweft_iroh_trial::Limits::default(),
            )
            .map_err(|_| anyhow::anyhow!("invalid direct relay"))?;
            let runner: Arc<dyn DirectRunner> = Arc::new(IrohRunner::with_test_net(net));
            set_test_runner(Some(runner.clone()));
            *RELAY_PARAMS.lock().unwrap_or_else(|p| p.into_inner()) = Some(RelayParams {
                url: request.url,
                quic_port: request.quic_port,
                cert,
            });
            if let Some(host) = &bridge.host {
                host.node.direct_set_runner(Some(runner));
            }
            Ok(Response::success(json!({"runner": true})))
        }
        "direct_probe" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Request {
                mode: String,
                #[serde(default)]
                expect: Vec<String>,
                #[serde(default)]
                host: String,
                #[serde(default = "default_probe_seconds")]
                seconds: u64,
            }
            fn default_probe_seconds() -> u64 {
                60
            }
            let request: Request =
                serde_json::from_str(payload).context("invalid direct probe request")?;
            ensure!(
                request.mode == "pair" || request.mode == "wait",
                "invalid direct probe mode"
            );
            let mut expect = Vec::new();
            for text in &request.expect {
                expect.push(
                    text.parse::<IpAddr>()
                        .map_err(|_| anyhow::anyhow!("invalid direct probe address"))?,
                );
            }
            let params = RELAY_PARAMS
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .map(|p| RelayParams {
                    url: p.url.clone(),
                    quic_port: p.quic_port,
                    cert: p.cert.clone(),
                })
                .context("direct relay is not set")?;
            {
                let mut state = probe_lock();
                let running = state.as_ref().is_some_and(|s| !s.done);
                ensure!(!running, "direct probe already running");
                *state = Some(ProbeState {
                    done: false,
                    result: None,
                });
            }
            let probe = ProbeRequest {
                mode: request.mode,
                expect,
                host: request.host,
                seconds: request.seconds.clamp(1, 300),
                params,
            };
            std::thread::Builder::new()
                .name("pw-direct-probe".to_owned())
                .spawn(move || {
                    let answer = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .ok()?;
                        runtime.block_on(run_probe(probe))
                    }));
                    let result = match answer {
                        Ok(Some(value)) => value,
                        _ => probe_error_result(),
                    };
                    let mut state = probe_lock();
                    *state = Some(ProbeState {
                        done: true,
                        result: Some(result),
                    });
                })
                .context("direct probe could not start")?;
            Ok(Response::success(json!({"started": true})))
        }
        "direct_probe_result" => {
            let state = probe_lock();
            match state.as_ref().filter(|s| s.done) {
                None => Ok(Response::success(json!({"done": false}))),
                Some(s) => {
                    let mut answer = json!({"done": true, "build": TEST_BUILD_MARKER});
                    if let Some(result) = &s.result
                        && let Some(object) = result.as_object()
                    {
                        answer
                            .as_object_mut()
                            .unwrap()
                            .extend(object.iter().map(|(k, v)| (k.clone(), v.clone())));
                    }
                    Ok(Response::success(answer))
                }
            }
        }
        "direct_purge" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Request {
                all: bool,
            }
            let request: Request =
                serde_json::from_str(payload).context("invalid direct purge request")?;
            Ok(Response::success(
                json!({"purged": purge_allocator(request.all)}),
            ))
        }
        _ => switch_dispatch(bridge, operation, payload),
    }
}

/// Memory measurement only (T20): ask Android's allocator to give free pages
/// back to the kernel. `all` also empties the per-thread caches (Android 14
/// and newer). False when the allocator does not know the request.
#[cfg(all(feature = "direct-test", target_os = "android"))]
fn purge_allocator(all: bool) -> bool {
    use std::ffi::c_int;
    // bionic <malloc.h>
    const M_PURGE: c_int = -101;
    const M_PURGE_ALL: c_int = -104;
    unsafe extern "C" {
        fn mallopt(param: c_int, value: c_int) -> c_int;
    }
    // SAFETY: mallopt takes two integers, is thread safe, and these two
    // requests only release memory that is already free.
    unsafe { mallopt(if all { M_PURGE_ALL } else { M_PURGE }, 0) != 0 }
}

#[cfg(all(feature = "direct-test", not(target_os = "android")))]
fn purge_allocator(_all: bool) -> bool {
    false
}

#[cfg(feature = "direct-test")]
struct ProbeRequest {
    mode: String,
    expect: Vec<IpAddr>,
    host: String,
    seconds: u64,
    params: RelayParams,
}

#[cfg(feature = "direct-test")]
fn probe_error_result() -> Value {
    json!({
        "listed": false, "looked_up": false, "ask": "error", "answer": "error",
        "path": "other", "threads_left": 0,
    })
}

#[cfg(feature = "direct-test")]
fn outcome_word(outcome: &DirectRunnerOutcome) -> &'static str {
    match outcome {
        DirectRunnerOutcome::Measured(m) => match m.verdict {
            DirectVerdict::Direct => "direct",
            DirectVerdict::Relay => "relay",
        },
        DirectRunnerOutcome::DialFailed => "dial_failed",
        DirectRunnerOutcome::NobodyConnected => "none",
        DirectRunnerOutcome::PeerStopped => "stopped",
        DirectRunnerOutcome::RelayDown => "relay_down",
        DirectRunnerOutcome::Error => "error",
    }
}

#[cfg(feature = "direct-test")]
fn path_word(outcome: &DirectRunnerOutcome) -> &'static str {
    match outcome {
        DirectRunnerOutcome::Measured(m) => match m.path {
            Some(DirectPath::V4) => "v4",
            Some(DirectPath::V6) => "v6",
            Some(DirectPath::Other) => "other",
            None => "relay",
        },
        _ => "other",
    }
}

#[cfg(feature = "direct-test")]
fn probe_facts() -> DirectNetworkFacts {
    DirectNetworkFacts {
        kind: DirectNetKind::Mobile,
        metered: false,
        roaming: false,
        vpn: false,
        captive: false,
        validated: true,
        internet_chat: true,
        operator: Some(DirectOperator::Other),
        v4: true,
        v6: true,
        network: 0,
    }
}

/// Fresh per-probe secrets from the wall clock (test builds only; the
/// values never leave the phone and the keys are used once).
#[cfg(feature = "direct-test")]
fn probe_secrets() -> ([u8; 32], [u8; 32]) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
        ^ (std::process::id() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut state = nanos | 1;
    let mut next = move || {
        // splitmix64
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let mut a = [0u8; 32];
    let mut b = [0u8; 32];
    for chunk in a.chunks_mut(8) {
        chunk.copy_from_slice(&next().to_le_bytes()[..chunk.len()]);
    }
    for chunk in b.chunks_mut(8) {
        chunk.copy_from_slice(&next().to_le_bytes()[..chunk.len()]);
    }
    if a == b {
        b[0] ^= 1;
    }
    (a, b)
}

#[cfg(feature = "direct-test")]
async fn run_probe(request: ProbeRequest) -> Option<Value> {
    use pathweft_iroh_trial::{Limits, lookup_ok, probe_addresses, test_relay_net};
    let listed = probe_addresses(&request.expect).await;
    let looked_up = !request.host.is_empty() && lookup_ok(&request.host).await;
    let (a_secret, b_secret) = probe_secrets();
    let run = "00000000000000000000000000000001".to_owned();
    let params = &request.params;
    if request.mode == "wait" {
        let limits = Limits {
            wait_caller: Duration::from_secs(request.seconds),
            ..Limits::default()
        };
        let net =
            test_relay_net(&params.url, params.quic_port, params.cert.clone(), limits).ok()?;
        let runner = Arc::new(IrohRunner::with_test_net(net));
        let (signal, _rx) = DirectReadySignal::new(Arc::new(tokio::sync::Notify::new()));
        let req = DirectRunRequest {
            run,
            peer_key: runner.public_key(&b_secret),
            own_secret: a_secret.into(),
            facts: probe_facts(),
        };
        let answer_future = runner.answer(req, signal);
        let outcome =
            tokio::time::timeout(Duration::from_secs(request.seconds + 15), answer_future)
                .await
                .unwrap_or_else(|_| {
                    runner.stop();
                    DirectRunnerOutcome::Error
                });
        let threads_left = runner.alive();
        return Some(json!({
            "listed": listed, "looked_up": looked_up,
            "ask": "none", "answer": outcome_word(&outcome),
            "path": path_word(&outcome), "threads_left": threads_left,
        }));
    }
    let net_a = test_relay_net(
        &params.url,
        params.quic_port,
        params.cert.clone(),
        Limits::default(),
    )
    .ok()?;
    let net_b = test_relay_net(
        &params.url,
        params.quic_port,
        params.cert.clone(),
        Limits::default(),
    )
    .ok()?;
    let answerer = Arc::new(IrohRunner::with_test_net(net_a));
    let asker = Arc::new(IrohRunner::with_test_net(net_b));
    let (signal, _rx) = DirectReadySignal::new(Arc::new(tokio::sync::Notify::new()));
    let req_answer = DirectRunRequest {
        run: run.clone(),
        peer_key: asker.public_key(&b_secret),
        own_secret: a_secret.into(),
        facts: probe_facts(),
    };
    let req_ask = DirectRunRequest {
        run,
        peer_key: answerer.public_key(&a_secret),
        own_secret: b_secret.into(),
        facts: probe_facts(),
    };
    let answer_future = answerer.answer(req_answer, signal);
    let ask_future = asker.dial(req_ask);
    let (answer_outcome, ask_outcome) = tokio::join!(answer_future, ask_future);
    let threads_left = answerer.alive() + asker.alive();
    Some(json!({
        "listed": listed, "looked_up": looked_up,
        "ask": outcome_word(&ask_outcome), "answer": outcome_word(&answer_outcome),
        "path": path_word(&ask_outcome), "threads_left": threads_left,
    }))
}
