//! Tests for the direct-check trial (iroh trial (D-97), step 1: the rules without
//! iroh). Deleted together with `direct_check.rs`. A scripted fake runner stands in
//! for the iroh crate; clocks are injected, so no test really sleeps out a timer.
use super::*;
use crate::inbox::Scope;
use crate::node::check::{day_string, local_ms};
use crate::outbox::DeliveryState;
use crate::storage;
use pathweft_core::{Identity, PublicKey};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::{sleep, timeout};

const OWNER_SEED: [u8; 32] = [7; 32];

// --- the fake runner --------------------------------------------------------------------------------

fn measured(verdict: DirectVerdict, peer: Option<DirectVerdict>) -> DirectRunnerOutcome {
    DirectRunnerOutcome::Measured(DirectMeasured {
        verdict,
        connect_ms: Some(120),
        direct_ms: if verdict == DirectVerdict::Direct {
            Some(340)
        } else {
            None
        },
        path: Some(DirectPath::V6),
        same_lan: false,
        rtt_relay_ms: Some(90),
        rtt_direct_ms: Some(30),
        dropped_back: false,
        peer_verdict: peer,
    })
}

#[derive(Default)]
struct FakeState {
    answer_outcome: Option<DirectRunnerOutcome>,
    dial_outcome: Option<DirectRunnerOutcome>,
    answer_signal: bool,
    answer_gate: Option<Arc<AtomicBool>>,
    /// Waited on before signalling online (the post gate above is waited on after).
    answer_pre_gate: Option<Arc<AtomicBool>>,
    stop_panic: bool,
    panic_public_key: bool,
    dial_gate: Option<Arc<AtomicBool>>,
    hang_answer: bool,
    hang_dial: bool,
    panic_answer: bool,
    panic_dial: bool,
    answer_calls: usize,
    dial_calls: usize,
    dial_finished: usize,
    stop_calls: usize,
    progress: Option<DirectProgress>,
    last_run: String,
    captured_keys: Vec<String>,
    secrets_seen: Vec<String>,
    publics_seen: Vec<String>,
}

struct FakeRunner {
    state: Mutex<FakeState>,
}

impl FakeRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeState {
                answer_outcome: Some(measured(DirectVerdict::Direct, Some(DirectVerdict::Direct))),
                dial_outcome: Some(measured(DirectVerdict::Direct, Some(DirectVerdict::Direct))),
                answer_signal: true,
                ..Default::default()
            }),
        })
    }

    fn set_answer(&self, outcome: DirectRunnerOutcome, signal: bool) {
        let mut state = self.state.lock().unwrap();
        state.answer_outcome = Some(outcome);
        state.answer_signal = signal;
    }

    fn set_dial(&self, outcome: DirectRunnerOutcome) {
        self.state.lock().unwrap().dial_outcome = Some(outcome);
    }

    fn set_answer_gate(&self, gate: Arc<AtomicBool>) {
        self.state.lock().unwrap().answer_gate = Some(gate);
    }

    fn set_answer_gate_before_signal(&self, gate: Arc<AtomicBool>) {
        self.state.lock().unwrap().answer_pre_gate = Some(gate);
    }

    fn set_dial_gate(&self, gate: Arc<AtomicBool>) {
        self.state.lock().unwrap().dial_gate = Some(gate);
    }

    fn set_public_panic(&self, on: bool) {
        self.state.lock().unwrap().panic_public_key = on;
    }

    fn set_hang_answer(&self, signal: bool) {
        let mut state = self.state.lock().unwrap();
        state.hang_answer = true;
        state.answer_signal = signal;
    }

    fn set_hang_dial(&self) {
        self.state.lock().unwrap().hang_dial = true;
    }

    fn dial_finished(&self) -> usize {
        self.state.lock().unwrap().dial_finished
    }

    fn counts(&self) -> (usize, usize, usize) {
        let state = self.state.lock().unwrap();
        (state.answer_calls, state.dial_calls, state.stop_calls)
    }

    fn secrets_seen(&self) -> Vec<String> {
        self.state.lock().unwrap().secrets_seen.clone()
    }

    fn publics_seen(&self) -> Vec<String> {
        self.state.lock().unwrap().publics_seen.clone()
    }

    fn captured_keys(&self) -> Vec<String> {
        self.state.lock().unwrap().captured_keys.clone()
    }
}

async fn wait_gate(gate: &Option<Arc<AtomicBool>>) {
    if let Some(gate) = gate {
        while !gate.load(Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
    }
}

impl DirectRunner for FakeRunner {
    fn progress(&self, run: &str) -> Option<DirectProgress> {
        let state = self.state.lock().unwrap();
        state.progress.filter(|_| state.last_run == run)
    }

    fn public_key(&self, secret: &[u8; 32]) -> [u8; 32] {
        if self.state.lock().unwrap().panic_public_key {
            panic!("fake public_key panic");
        }
        // A recognisable transform, so tests can tell secret from public at a glance.
        let mut public = [0u8; 32];
        for (i, byte) in secret.iter().enumerate() {
            public[i] = byte ^ 0xA5;
        }
        let mut state = self.state.lock().unwrap();
        state.secrets_seen.push(hex::encode(secret));
        state.publics_seen.push(hex::encode(public));
        public
    }

    fn answer<'a>(
        &'a self,
        req: DirectRunRequest,
        ready: DirectReadySignal,
    ) -> Pin<Box<dyn Future<Output = DirectRunnerOutcome> + Send + 'a>> {
        let (outcome, signal, pre_gate, gate, hang, panic) = {
            let mut state = self.state.lock().unwrap();
            state.answer_calls += 1;
            state.last_run = req.run.clone();
            state.captured_keys.push(hex::encode(req.peer_key));
            state.captured_keys.push(hex::encode(*req.own_secret));
            (
                state.answer_outcome.unwrap_or(DirectRunnerOutcome::Error),
                state.answer_signal,
                state.answer_pre_gate.clone(),
                state.answer_gate.clone(),
                state.hang_answer,
                state.panic_answer,
            )
        };
        Box::pin(async move {
            if panic {
                panic!("fake runner panic");
            }
            if hang {
                if signal {
                    ready.signal();
                }
                std::future::pending::<DirectRunnerOutcome>().await
            } else {
                wait_gate(&pre_gate).await;
                if signal {
                    ready.signal();
                }
                wait_gate(&gate).await;
                outcome
            }
        })
    }

    fn dial<'a>(
        &'a self,
        req: DirectRunRequest,
    ) -> Pin<Box<dyn Future<Output = DirectRunnerOutcome> + Send + 'a>> {
        let (outcome, gate, hang, panic) = {
            let mut state = self.state.lock().unwrap();
            state.dial_calls += 1;
            state.last_run = req.run.clone();
            state.captured_keys.push(hex::encode(req.peer_key));
            state.captured_keys.push(hex::encode(*req.own_secret));
            (
                state.dial_outcome.unwrap_or(DirectRunnerOutcome::Error),
                state.dial_gate.clone(),
                state.hang_dial,
                state.panic_dial,
            )
        };
        Box::pin(async move {
            if panic {
                panic!("fake runner panic");
            }
            if hang {
                std::future::pending::<DirectRunnerOutcome>().await
            } else {
                wait_gate(&gate).await;
                self.state.lock().unwrap().dial_finished += 1;
                outcome
            }
        })
    }

    fn stop(&self) {
        let mut state = self.state.lock().unwrap();
        state.stop_calls += 1;
        if state.stop_panic {
            panic!("fake stop panic");
        }
    }
}

// --- two-node harness (mirrors check_tests) ----------------------------------------------------------

struct TestNode {
    dir: PathBuf,
    identity_path: PathBuf,
    addr: std::net::SocketAddr,
    key: PublicKey,
    id: NodeId,
    events: Arc<Mutex<Vec<Value>>>,
    node: Option<crate::node::Node>,
}

impl Drop for TestNode {
    fn drop(&mut self) {
        if let Some(node) = self.node.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
            && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        {
            let _ = tokio::task::block_in_place(|| handle.block_on(node.shutdown()));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl TestNode {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(format!("/tmp/pw-direct-{}-{name}", Uuid::new_v4().simple()));
        storage::private_directory(&dir).unwrap();
        let identity = Identity::generate().unwrap();
        let identity_path = dir.join("identity.json");
        storage::save_identity(&identity_path, &identity).unwrap();
        storage::start_fresh_node_stores(&dir.join("control.sock"), identity.id()).unwrap();
        Self {
            dir,
            identity_path,
            addr: crate::test_ports::free_loopback_addr(),
            key: identity.public_key(),
            id: identity.id(),
            events: Arc::default(),
            node: None,
        }
    }

    async fn start(&mut self, contacts: &[(PublicKey, std::net::SocketAddr)]) {
        let config = crate::node::Config {
            name: "direct-test".into(),
            identity: self.identity_path.clone(),
            control_socket: self.dir.join("control.sock"),
            listen: self.addr,
            relay: true,
            contacts: contacts.iter().map(|(key, _)| *key).collect(),
            routes: contacts
                .iter()
                .map(|(key, addr)| crate::node::Route {
                    destination: key.node_id(),
                    via: *addr,
                    expected_peer: None,
                })
                .collect(),
            links: Vec::new(),
            discovery: false,
            powered: true,
            mailbox: None,
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: true,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        let events = self.events.clone();
        self.node = Some(
            crate::node::Node::start_inner_with(
                config,
                Arc::new(move |value| events.lock().unwrap().push(value)),
                false,
                false,
                true,
                Some(Identity::from_seed(OWNER_SEED).unwrap().public_key()),
                None,
            )
            .await
            .unwrap(),
        );
    }

    async fn stop(&mut self) {
        self.node.take().unwrap().shutdown().await.unwrap();
    }

    fn node(&self) -> &crate::node::Node {
        self.node.as_ref().unwrap()
    }

    fn state(&self) -> &Arc<State> {
        &self.node().state
    }

    async fn set_on(&self, on: bool) {
        let result = self
            .node()
            .check_set(
                on,
                0,
                Some("test phone".into()),
                Some("17".into()),
                Some("0.3.16".into()),
                false,
            )
            .await
            .unwrap();
        assert_eq!(result["on"], json!(on), "{result}");
    }

    async fn pass(&self) {
        self.state().check_pass().await;
        self.state().direct_pass().await;
    }

    fn check_taking(&self, peer: NodeId) -> bool {
        let status = self.node().check_status();
        status["taking_part"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row == &json!(peer)))
    }

    fn direct_taking(&self, peer: NodeId) -> bool {
        let status = self.node().direct_status();
        status["taking_part"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row == &json!(peer)))
    }

    fn direct_rows(&self) -> Vec<Value> {
        let inner = self.state().direct.inner.lock().unwrap();
        inner
            .stored
            .rows
            .iter()
            .map(|row| {
                json!({
                    "peer": row.peer,
                    "peer_tester": row.peer_tester,
                    "run": row.run,
                    "role": row.role,
                    "by": row.by,
                    "day": row.day,
                    "result": row.result,
                    "net": row.net,
                    "verdicts": row.verdicts,
                    "reported": row.reported,
                })
            })
            .collect()
    }

    fn results(&self) -> Vec<&'static str> {
        let inner = self.state().direct.inner.lock().unwrap();
        inner
            .stored
            .rows
            .iter()
            .map(|row| match row.result {
                DirectResult::Direct => "direct",
                DirectResult::Relay => "relay",
                DirectResult::Unconfirmed => "unconfirmed",
                DirectResult::NobodyConnected => "nobody_connected",
                DirectResult::NoConnection => "no_connection",
                DirectResult::NoAnswer => "no_answer",
                DirectResult::Slept => "slept",
                DirectResult::NetworkChanged => "network_changed",
                DirectResult::RelayDown => "relay_down",
                DirectResult::Declined => "declined",
                DirectResult::Stopped => "stopped",
                DirectResult::Error => "error",
            })
            .collect()
    }

    fn direct_pending(&self) -> bool {
        self.state()
            .direct
            .runtime
            .lock()
            .unwrap()
            .pending
            .is_some()
    }

    fn direct_sent(&self, peer: NodeId, kind: &str) -> usize {
        self.state()
            .direct
            .sent_counts
            .lock()
            .unwrap()
            .get(&(peer, kind.to_owned()))
            .copied()
            .unwrap_or(0)
    }

    fn check_inbox_len(&self) -> usize {
        let channel = super::super::check::check_channel();
        self.state()
            .inbox
            .lock()
            .unwrap()
            .entries(Scope::Owner(Some(&channel)))
            .len()
    }

    /// Today's local second-of-day clock base for injected direct clocks.
    fn clock_base(&self, secs_of_day: u64) -> u64 {
        let now = crate::outbox::now_ms().unwrap();
        let day = day_string(now, 0);
        local_ms(&day, secs_of_day, 0).unwrap()
    }

    fn set_clocks(&self, wall_ms: u64, mono_ms: u64) {
        self.state().direct.set_now(wall_ms);
        self.state().direct.set_mono(mono_ms);
    }

    fn set_facts(&self, facts: DirectNetworkFacts) {
        self.node().direct_set_network_facts(facts);
    }

    fn set_runner(&self, runner: Arc<FakeRunner>) {
        self.node().direct_set_runner(Some(runner));
    }
}

fn wifi_facts() -> DirectNetworkFacts {
    DirectNetworkFacts {
        kind: DirectNetKind::Wifi,
        metered: false,
        roaming: false,
        vpn: false,
        captive: false,
        validated: true,
        internet_chat: true,
        operator: None,
        v4: true,
        v6: true,
        network: 1,
    }
}

fn mobile_facts(operator: DirectOperator) -> DirectNetworkFacts {
    DirectNetworkFacts {
        kind: DirectNetKind::Mobile,
        metered: true,
        roaming: false,
        vpn: false,
        captive: false,
        validated: true,
        internet_chat: true,
        operator: Some(operator),
        v4: true,
        v6: false,
        network: 1,
    }
}

async fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    timeout(Duration::from_secs(60), async {
        while !condition() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

async fn wait_passing(what: &str, nodes: &[&TestNode], mut condition: impl FnMut() -> bool) {
    timeout(Duration::from_secs(60), async {
        loop {
            for node in nodes {
                node.pass().await;
            }
            if condition() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

/// Run passes until both sides have `want` rows, stepping both clocks past
/// the 3 s hold once both sides' non-direct results are stamped (N2).
async fn settle_held(a: &TestNode, b: &TestNode, wall: u64, mono: u64, want: usize) {
    let (mut wall, mut mono) = (wall, mono);
    for _ in 0..400 {
        a.pass().await;
        b.pass().await;
        if a.results().len() >= want && b.results().len() >= want {
            return;
        }
        if a.direct_pending() && b.direct_pending() {
            wall += 4_000;
            mono += 4_000;
            a.set_clocks(wall, mono);
            b.set_clocks(wall, mono);
        }
        sleep(Duration::from_millis(10)).await;
    }
}

async fn pair_nodes() -> (TestNode, TestNode) {
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    b.start(&[(a.key, a.addr)]).await;
    a.start(&[(b.key, b.addr)]).await;
    (a, b)
}

/// Both delivery checks on and paired; runners and facts installed; direct on for
/// the sides asked; agreement exchanged both ways.
async fn paired_direct(
    a: &TestNode,
    b: &TestNode,
    fa: &Arc<FakeRunner>,
    fb: &Arc<FakeRunner>,
    a_on: bool,
    b_on: bool,
) {
    a.set_on(true).await;
    b.set_on(true).await;
    wait_passing("delivery pairing", &[a, b], || {
        a.check_taking(b.id) && b.check_taking(a.id)
    })
    .await;
    a.set_runner(fa.clone());
    b.set_runner(fb.clone());
    a.set_facts(wifi_facts());
    b.set_facts(wifi_facts());
    // Night on the injected direct clocks: no scheduled window can fire by itself
    // during pairing (tests that want one set their own base below).
    let night = a.clock_base(10_800);
    a.set_clocks(night, 0);
    b.set_clocks(night, 0);
    if a_on {
        a.node().direct_set(true).await.unwrap();
    }
    if b_on {
        b.node().direct_set(true).await.unwrap();
    }
    if a_on && b_on {
        wait_passing("direct pairing", &[a, b], || {
            a.direct_taking(b.id) && b.direct_taking(a.id)
        })
        .await;
    }
}

/// A raw `direct_ask` text, as a peer's pass would send it.
fn ask_text(run: &str, at_ms: u64, key_hex: &str) -> String {
    direct_wire_text(DirectWireMsg {
        kind: "direct_ask".into(),
        tester: Some("ABCDEFGH".into()),
        answer: None,
        run: Some(run.to_owned()),
        at_ms: Some(at_ms),
        key: Some(key_hex.to_owned()),
        by: Some("button".into()),
        reason: None,
        pad: None,
    })
}

fn fresh_run(seed: u8) -> String {
    hex::encode([seed; 16])
}

fn fresh_key(seed: u8) -> String {
    hex::encode([seed; 32])
}

#[tokio::test]
async fn existing_tester_not_enrolled_and_no_runner_means_unavailable() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    // Delivery pairing alone never enrolls this phone in the direct trial.
    paired_direct(&a, &b, &fa, &fb, false, false).await;
    assert!(!a.node().direct_status()["on"].as_bool().unwrap());
    // A runner is installed here, so turning on works; without one it would refuse.
    let solo = TestNode::new("solo");
    let mut solo = solo;
    solo.start(&[]).await;
    solo.set_on(true).await;
    let status = solo.node().direct_status();
    assert_eq!(status["available"], json!(false));
    assert_eq!(status["state"], json!("unavailable"));
    assert_eq!(status["on"], json!(false));
    assert!(solo.node().direct_set(true).await.is_err());
    assert_eq!(
        solo.node().direct_test_now().await["outcome"],
        json!("unavailable")
    );
    // An already-helping tester (delivery on) stays off until they turn it on.
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    assert_eq!(a.direct_sent(b.id, "direct_on"), 0);
    assert_eq!(b.direct_sent(a.id, "direct_on"), 0);
    assert!(a.results().is_empty() && b.results().is_empty());
}

#[tokio::test]
async fn turns_on_by_itself_once_and_an_off_survives_restart() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_runner(FakeRunner::new());
    // Without the delivery check nothing happens and nothing is remembered.
    assert!(a.node().direct_default_on().await.is_err());
    a.set_on(true).await;
    assert_eq!(
        a.node().direct_default_on().await.unwrap()["on"],
        json!(true)
    );
    a.node().direct_set(false).await.unwrap();
    a.stop().await;
    a.start(&[]).await;
    a.set_runner(FakeRunner::new());
    assert_eq!(
        a.node().direct_default_on().await.unwrap()["on"],
        json!(false)
    );
    // An off stays off even when its state file is gone (a failed save).
    let state = storage::state_path(&a.dir.join("control.sock"), ".check/direct").unwrap();
    std::fs::remove_file(&state).unwrap();
    a.stop().await;
    a.start(&[]).await;
    a.set_runner(FakeRunner::new());
    assert_eq!(
        a.node().direct_default_on().await.unwrap()["on"],
        json!(false)
    );
}

/// Switched off before Pathweft's very first start: the app hands the choice over once the
/// node runs, and only then asks for the turn-on that comes by itself.
#[tokio::test]
async fn an_off_chosen_before_it_was_ever_on_stays_off() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_runner(FakeRunner::new());
    a.set_on(true).await;
    a.node().direct_set(false).await.unwrap();
    for _ in 0..2 {
        assert_eq!(
            a.node().direct_default_on().await.unwrap()["on"],
            json!(false)
        );
        a.stop().await;
        a.start(&[]).await;
        a.set_runner(FakeRunner::new());
    }
    // The person can still turn it on.
    assert_eq!(a.node().direct_set(true).await.unwrap()["on"], json!(true));
}

#[tokio::test]
async fn an_off_saved_by_an_earlier_version_stays_off() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_runner(FakeRunner::new());
    a.set_on(true).await;
    a.node().direct_set(true).await.unwrap();
    a.node().direct_set(false).await.unwrap();
    // 0.3.22 left the state file and no other mark.
    let state = storage::state_path(&a.dir.join("control.sock"), ".check/direct").unwrap();
    std::fs::remove_file(state.with_file_name("direct-chosen")).unwrap();
    a.stop().await;
    a.start(&[]).await;
    a.set_runner(FakeRunner::new());
    assert_eq!(
        a.node().direct_default_on().await.unwrap()["on"],
        json!(false)
    );
}

#[tokio::test]
async fn auto_turn_on_retries_after_the_save_fails() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_runner(FakeRunner::new());
    a.set_on(true).await;
    // The turn-on's save fails after its rename (the crash window): the chosen
    // mark must not survive it, or the next start would stay off for good.
    let state = storage::state_path(&a.dir.join("control.sock"), ".check/direct").unwrap();
    storage::fail_after_rename::arm(&state);
    assert!(a.node().direct_default_on().await.is_err());
    storage::fail_after_rename::disarm(&state);
    a.stop().await;
    a.start(&[]).await;
    a.set_runner(FakeRunner::new());
    assert_eq!(
        a.node().direct_default_on().await.unwrap()["on"],
        json!(true)
    );
}

#[tokio::test]
async fn delete_my_sent_results_turns_direct_on_again_after_a_new_agreement() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_runner(FakeRunner::new());
    a.set_on(true).await;
    assert_eq!(
        a.node().direct_default_on().await.unwrap()["on"],
        json!(true)
    );
    // "Delete my sent results & close": delivery check off with deletion.
    a.node()
        .check_set(false, 0, None, None, None, true)
        .await
        .unwrap();
    assert_eq!(a.node().direct_status()["on"], json!(false));
    // A new agreement turns the delivery check on, then asks for direct again.
    a.node()
        .check_set(true, 0, None, None, None, false)
        .await
        .unwrap();
    assert_eq!(
        a.node().direct_default_on().await.unwrap()["on"],
        json!(true)
    );
    // An explicit switch-off stays off, also across a later delete-and-close.
    a.node().direct_set(false).await.unwrap();
    a.node()
        .check_set(false, 0, None, None, None, true)
        .await
        .unwrap();
    a.node()
        .check_set(true, 0, None, None, None, false)
        .await
        .unwrap();
    assert_eq!(
        a.node().direct_default_on().await.unwrap()["on"],
        json!(false)
    );
}

#[tokio::test]
async fn no_run_unless_both_agreed() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, false).await;
    // A is on, B never turned direct on: A's on reaches B but B stays off and silent.
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    assert!(!a.direct_taking(b.id));
    let outcome = a.node().direct_test_now().await;
    assert_eq!(outcome["outcome"], json!("none"));
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    assert_eq!(fa.counts().1, 0, "asker never dialled");
    assert_eq!(fb.counts().0, 0, "answerer never started");
    assert!(a.results().is_empty() && b.results().is_empty());
    // B turns on: agreement completes and the same button now runs.
    b.node().direct_set(true).await.unwrap();
    wait_passing("both agreed", &[&a, &b], || {
        a.direct_taking(b.id) && b.direct_taking(a.id)
    })
    .await;
    assert!(b.direct_sent(a.id, "direct_on") >= 1);
    a.node().direct_test_now().await;
    wait_passing("one run each", &[&a, &b], || {
        a.results() == ["direct"] && b.results() == ["direct"]
    })
    .await;
}

#[tokio::test]
async fn happy_direct_run_joins_by_run_number() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    // No answer loops: however many `direct_on`s the first exchange took (an
    // initial plus an answer each way), the counts then stop growing.
    let (a_ons, b_ons) = (
        a.direct_sent(b.id, "direct_on"),
        b.direct_sent(a.id, "direct_on"),
    );
    assert!(a_ons >= 1 && b_ons >= 1);
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    assert_eq!(a.direct_sent(b.id, "direct_on"), a_ons);
    assert_eq!(b.direct_sent(a.id, "direct_on"), b_ons);
    let outcome = a.node().direct_test_now().await;
    assert_eq!(outcome["outcome"], json!("started"));
    wait_passing("both rows direct", &[&a, &b], || {
        a.results() == ["direct"] && b.results() == ["direct"]
    })
    .await;
    let arows = a.direct_rows();
    let brows = b.direct_rows();
    assert_eq!(arows[0]["run"], brows[0]["run"], "rows join by run number");
    assert_eq!(arows[0]["role"], json!("ask"));
    assert_eq!(brows[0]["role"], json!("answer"));
    assert_eq!(arows[0]["by"], json!("button"));
    assert_eq!(arows[0]["peer"], json!(b.id));
    assert_eq!(brows[0]["peer"], json!(a.id));
    assert_eq!(fa.counts(), (0, 1, 0));
    assert_eq!(fb.counts(), (1, 0, 0));
    // Verdicts were exchanged inside the session on both sides.
    let inner = a.state().direct.inner.lock().unwrap();
    assert_eq!(inner.stored.rows[0].verdicts, Some(DirectVerdicts::Both));
    assert_eq!(inner.stored.rows[0].connect_ms, Some(120));
    drop(inner);
    // The report row carries the tester number, never a key or an address.
    let offset = a.state().check_pairs_snapshot().utc_offset_secs;
    let report_rows = a.state().direct.report_snapshot(offset);
    let text = serde_json::to_string(&report_rows[0].value).unwrap();
    assert!(
        text.contains(arows[0]["peer_tester"].as_str().unwrap()),
        "{text}"
    );
    for key in fa.captured_keys().into_iter().chain(fb.captured_keys()) {
        assert!(!text.contains(&key), "report leaked a run key");
    }
    assert!(!text.contains("127.0.0.1"));
    let days: Vec<&String> = report_rows[0].value.as_object().unwrap().keys().collect();
    for field in [
        "run", "peer", "role", "day", "at", "by", "net", "v4", "v6", "result",
    ] {
        assert!(days.iter().any(|k| *k == field), "missing {field}");
    }
    assert!(report_rows[0].value.get("operator").is_none());
    assert!(report_rows[0].value.get("peer_key").is_none());
}

#[tokio::test]
async fn relay_result_when_not_direct() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.set_dial(measured(DirectVerdict::Relay, Some(DirectVerdict::Relay)));
    fb.set_answer(
        measured(DirectVerdict::Relay, Some(DirectVerdict::Relay)),
        true,
    );
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    // Non-direct results are held 3 s (N2).
    let wall = a.state().direct_wall_ms();
    settle_held(&a, &b, wall, 0, 1).await;
    wait_passing("relay rows", &[&a, &b], || {
        a.results() == ["relay"] && b.results() == ["relay"]
    })
    .await;
}

#[tokio::test]
async fn no_connection_when_dial_fails() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.set_dial(DirectRunnerOutcome::DialFailed);
    fb.set_answer(measured(DirectVerdict::Direct, None), true);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(10_800);
    a.node().direct_test_now().await;
    for _ in 0..200 {
        a.pass().await;
        b.pass().await;
        if a.direct_pending() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    // The failed result is held 3 s for a late network report; step past it.
    a.set_clocks(base + 4_000, 4_000);
    b.set_clocks(base + 4_000, 4_000);
    wait_passing("asker no_connection", &[&a, &b], || {
        a.results() == ["no_connection"] && b.results() == ["unconfirmed"]
    })
    .await;
}

#[tokio::test]
async fn relay_down_on_both_sides() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    // Answerer side: never online, sends no ready, local relay_down row.
    fb.set_answer(DirectRunnerOutcome::RelayDown, false);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    for _ in 0..200 {
        b.pass().await;
        if b.direct_pending() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    b.set_clocks(base + 4_000, 4_000);
    wait_passing("answerer relay_down", &[&a, &b], || {
        b.results() == ["relay_down"]
    })
    .await;
    assert_eq!(b.direct_sent(a.id, "direct_ready"), 0);
    // Asker side: the 5-minute no-answer timer, then a late ready is dropped.
    a.set_clocks(base + 301_000, 301_000);
    a.pass().await;
    assert_eq!(a.results(), ["no_answer"]);
    let run = a.direct_rows()[0]["run"].as_str().unwrap().to_owned();
    a.state().direct_handle(
        b.id,
        &format!(
            "{{\"kind\":\"direct_ready\",\"run\":\"{run}\",\"key\":\"{}\"}}",
            fresh_key(9)
        ),
    );
    a.pass().await;
    assert_eq!(fa.counts().1, 0, "late ready never dialled");
    assert_eq!(a.results(), ["no_answer"]);
    // Dial side relay_down on the next run (after the pair gap).
    a.set_clocks(base + 301_000 + 181_000, 301_000 + 181_000);
    b.set_clocks(base + 301_000 + 181_000, 301_000 + 181_000);
    fb.set_answer(
        measured(DirectVerdict::Direct, Some(DirectVerdict::Direct)),
        true,
    );
    fa.set_dial(DirectRunnerOutcome::RelayDown);
    a.node().direct_test_now().await;
    for _ in 0..200 {
        a.pass().await;
        b.pass().await;
        if a.direct_pending() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    a.set_clocks(base + 301_000 + 181_000 + 4_000, 301_000 + 181_000 + 4_000);
    b.set_clocks(base + 301_000 + 181_000 + 4_000, 301_000 + 181_000 + 4_000);
    wait_passing("asker relay_down", &[&a, &b], || {
        a.results() == ["no_answer", "relay_down"]
    })
    .await;
}

#[tokio::test]
async fn declined_when_answerer_network_blocks() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let mut roaming = wifi_facts();
    roaming.roaming = true;
    b.set_facts(roaming);
    a.node().direct_test_now().await;
    wait_passing("asker declined", &[&a, &b], || a.results() == ["declined"]).await;
    assert!(b.results().is_empty(), "a decline writes no answerer row");
    assert_eq!(fb.counts().0, 0);
}

#[tokio::test]
async fn no_answer_and_answerer_hard_timer() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    // The answerer accepts but its relay never reports online: no ready ever goes out.
    fb.set_hang_answer(false);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("answerer started", || fb.counts().0 == 1).await;
    // Answerer hard cap: 3 minutes from accepting the ask.
    b.set_clocks(base + 181_000, 181_000);
    b.pass().await;
    assert_eq!(b.results(), ["error"]);
    assert!(fb.counts().2 >= 1, "runner told to stop at the hard cap");
    // Asker cap: 5 minutes with no ready.
    a.set_clocks(base + 301_000, 301_000);
    a.pass().await;
    assert_eq!(a.results(), ["no_answer"]);
}

#[tokio::test]
async fn busy_decline_while_answering() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fb.set_hang_answer(false);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("answerer busy", || fb.counts().0 == 1).await;
    // A second ask (new run number) while B's runner is busy: declined `busy`,
    // no second runner call.
    let ready_before = b.direct_sent(a.id, "direct_ready");
    b.state()
        .direct_handle(a.id, &ask_text(&fresh_run(41), base, &fresh_key(41)));
    b.pass().await;
    assert_eq!(fb.counts().0, 1);
    assert_eq!(b.direct_sent(a.id, "direct_ready"), ready_before + 1);
}

#[tokio::test]
async fn clock_skew_asks_dropped_silently() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    b.set_clocks(base, 0);
    for (seed, at_ms) in [(51u8, base + 600_000), (52u8, base - 600_000)] {
        b.state()
            .direct_handle(a.id, &ask_text(&fresh_run(seed), at_ms, &fresh_key(seed)));
    }
    for _ in 0..5 {
        b.pass().await;
    }
    assert_eq!(fb.counts().0, 0, "skewed asks never start the runner");
    assert_eq!(b.direct_sent(a.id, "direct_ready"), 0, "no reply at all");
    assert!(b.results().is_empty());
    let asks_today = {
        let inner = b.state().direct.inner.lock().unwrap();
        inner.stored.pairs[&a.id].asks_today
    };
    assert_eq!(asks_today, 0, "no counter spent");
    // An ask just inside the window is accepted.
    b.state().direct_handle(
        a.id,
        &ask_text(&fresh_run(53), base + 240_000, &fresh_key(53)),
    );
    wait_for("fresh ask accepted", || fb.counts().0 == 1).await;
}

#[tokio::test]
async fn repeated_ask_same_run_ignored() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("run done", &[&a, &b], || a.results() == ["direct"]).await;
    let run = a.direct_rows()[0]["run"].as_str().unwrap().to_owned();
    let wall = a.state().direct_wall_ms();
    let ready_before = b.direct_sent(a.id, "direct_ready");
    b.state()
        .direct_handle(a.id, &ask_text(&run, wall, &fresh_key(61)));
    for _ in 0..5 {
        b.pass().await;
    }
    assert_eq!(fb.counts().0, 1, "the repeat never reaches the runner");
    assert_eq!(b.direct_sent(a.id, "direct_ready"), ready_before);
    assert_eq!(b.results(), ["direct"]);
}

#[tokio::test]
async fn wrong_contact_and_unknown_ready_dropped() {
    // Three nodes: C is pinned by A but never pairs delivery with A.
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    let mut c = TestNode::new("C");
    c.start(&[(a.key, a.addr), (b.key, b.addr)]).await;
    b.start(&[(a.key, a.addr), (c.key, c.addr)]).await;
    a.start(&[(b.key, b.addr), (c.key, c.addr)]).await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let fc = FakeRunner::new();
    fa.set_hang_dial();
    let gate_b = Arc::new(AtomicBool::new(false));
    fb.set_answer_gate_before_signal(gate_b.clone());
    // Only A-B pair (delivery on for A and B; C stays off and unpaired).
    a.set_on(true).await;
    b.set_on(true).await;
    wait_passing("A-B delivery pairing", &[&a, &b], || {
        a.check_taking(b.id) && b.check_taking(a.id)
    })
    .await;
    a.set_runner(fa.clone());
    b.set_runner(fb.clone());
    c.set_runner(fc.clone());
    a.set_facts(wifi_facts());
    b.set_facts(wifi_facts());
    c.set_facts(wifi_facts());
    let night = a.clock_base(10_800);
    a.set_clocks(night, 0);
    b.set_clocks(night, 0);
    c.set_clocks(night, 0);
    a.node().direct_set(true).await.unwrap();
    b.node().direct_set(true).await.unwrap();
    wait_passing("A-B direct pairing", &[&a, &b], || {
        a.direct_taking(b.id) && b.direct_taking(a.id)
    })
    .await;
    a.node().direct_test_now().await;
    wait_for("B answering", || fb.counts().0 == 1).await;
    let run = {
        let runtime = a.state().direct.runtime.lock().unwrap();
        runtime.active.as_ref().map(|active| active.run.clone())
    };
    let Some(run) = run else {
        panic!("asker has no active run");
    };
    // Unknown run from the right contact: dropped.
    a.state().direct_handle(
        b.id,
        &format!(
            "{{\"kind\":\"direct_ready\",\"run\":\"{}\",\"key\":\"{}\"}}",
            fresh_run(71),
            fresh_key(71)
        ),
    );
    // Right run from the wrong contact (C, pinned but not this run's peer): dropped.
    a.state().direct_handle(
        c.id,
        &format!(
            "{{\"kind\":\"direct_ready\",\"run\":\"{run}\",\"key\":\"{}\"}}",
            fresh_key(72)
        ),
    );
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    assert_eq!(fa.counts().1, 0, "neither wrong ready dialled");
    // The genuine ready (B comes online, then answers) reaches the dial.
    gate_b.store(true, Ordering::Relaxed);
    wait_for("genuine ready dialled", || fa.counts().1 == 1).await;
}

// D-121: the status gives the real reason a press would do nothing, and the
// seconds left of the gap between two tests with one person.
#[tokio::test]
async fn status_gives_each_limit_and_the_seconds_left() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    let limit = |node: &TestNode| node.node().direct_status()["limit"].clone();
    assert_eq!(limit(&a), Value::Null);
    a.node().direct_test_now().await;
    wait_passing("first run", &[&a, &b], || {
        a.results() == ["direct"] && b.results() == ["direct"]
    })
    .await;
    let gap = |seconds: u64| json!({"kind": "gap", "peers": [b.id], "seconds": seconds});
    for (after, seconds) in [(0, 60), (20_000, 40), (59_001, 1)] {
        a.set_clocks(base + after, after);
        assert_eq!(limit(&a), gap(seconds), "after {after} ms");
    }
    a.set_clocks(base + 60_000, 60_000);
    assert_eq!(limit(&a), Value::Null, "the button comes back by itself");
    let today = day_string(base, 0);
    let counters = |asks: u32, phone: u32| {
        let mut inner = a.state().direct.inner.lock().unwrap();
        let pair = inner.stored.pairs.get_mut(&b.id).unwrap();
        pair.asks_day.clone_from(&today);
        pair.asks_today = asks;
        pair.last_ask_ms = None;
        inner.stored.phone_day.clone_from(&today);
        inner.stored.phone_runs_today = phone;
    };
    counters(49, 149);
    assert_eq!(limit(&a), Value::Null, "one test left of each day limit");
    counters(50, 149);
    assert_eq!(limit(&a), json!({"kind": "pair_day", "peers": [b.id]}));
    counters(50, 150);
    assert_eq!(limit(&a), json!({"kind": "phone_day", "peers": []}));
    a.set_clocks(base + DAY_MS, DAY_MS);
    assert_eq!(limit(&a), Value::Null, "the next day");
}

// D-121: a phone that still has the 3-minute and 20-a-day limits answers
// `limit` to an ask this phone may already send. The status names it.
#[tokio::test]
async fn refusal_by_a_phone_with_older_limits_is_named() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    assert_eq!(a.node().direct_status()["refused_by"], Value::Null);
    {
        // The other phone counts this ask as inside its own, longer gap.
        let mut inner = b.state().direct.inner.lock().unwrap();
        inner.stored.pairs.get_mut(&a.id).unwrap().last_ask_ms = Some(base);
    }
    a.node().direct_test_now().await;
    wait_passing("asker declined", &[&a, &b], || a.results() == ["declined"]).await;
    assert_eq!(fb.counts().0, 0);
    // "Test now" leaves that contact out for three minutes, past our own gap.
    let asks = a.direct_sent(b.id, "direct_ask");
    for (after, left) in [(0, 180), (60_000, 120), (179_001, 1)] {
        a.set_clocks(base + after, after);
        let status = a.node().direct_status();
        assert_eq!(
            status["limit"],
            json!({"kind": "peer", "peers": [b.id], "seconds": left}),
            "after {after} ms"
        );
        assert_eq!(status["refused_by"], json!(b.id));
        assert_eq!(status["refused_seconds"], json!(left));
        assert_eq!(a.node().direct_test_now().await["outcome"], json!("limit"));
    }
    assert_eq!(a.direct_sent(b.id, "direct_ask"), asks);
    a.set_clocks(base + 180_000, 180_000);
    b.set_clocks(base + 180_000, 180_000);
    let status = a.node().direct_status();
    assert_eq!(status["refused_by"], Value::Null);
    assert_eq!(status["limit"], Value::Null);
    assert_eq!(
        a.node().direct_test_now().await["outcome"],
        json!("started")
    );
}

// D-121: when the store is full, rows the team already has go first; unsent
// rows that are pruned are counted.
#[test]
fn a_full_store_drops_sent_rows_first_and_counts_unsent_ones() {
    let owner = Identity::generate().unwrap().id();
    let mut stored = DirectStored::fresh(owner);
    let now = 20 * DAY_MS;
    let row = |i: usize, at_ms: u64, reported: bool| -> DirectRow {
        serde_json::from_value(json!({
            "peer": owner, "peer_tester": "", "run": format!("{i:032x}"), "role": "ask",
            "by": "button", "day": "1970-01-21", "at_ms": at_ms, "net": "wifi",
            "metered": false, "operator": null, "v4": true, "v6": false, "result": "direct",
            "connect_ms": null, "direct_ms": null, "path": null, "same_lan": false,
            "rtt_relay_ms": null, "rtt_direct_ms": null, "dropped_back": false, "reported": reported,
        }))
        .unwrap()
    };
    stored.rows = (0..MAX_ROWS + 2).map(|i| row(i, now, i == 5)).collect();
    stored.prune(now);
    assert_eq!(stored.rows.len(), MAX_ROWS);
    assert!(
        stored.rows.iter().all(|row| !row.reported),
        "sent row first"
    );
    assert_eq!(stored.rows[0].run, format!("{:032x}", 1), "then the oldest");
    assert_eq!(stored.lost_rows, 1);
    // Rows over a week old: only the unsent one counts.
    stored.lost_rows = 0;
    stored.rows = vec![
        row(1, DAY_MS, true),
        row(2, DAY_MS, false),
        row(3, now, false),
    ];
    stored.prune(now);
    assert_eq!((stored.rows.len(), stored.lost_rows), (1, 1));
    let saved = serde_json::to_value(&stored).unwrap();
    assert!(
        saved.get("lost_rows").is_none(),
        "the in-memory count is not saved"
    );
}

// D-121 review: the in-memory count of reports with test rows resets when
// the phone starts again, so the saved count gates too: with four report
// numbers used today, no further report carries rows, whatever this start
// has built; with three, a full section still goes out.
#[tokio::test]
async fn a_restart_does_not_reset_the_row_report_cap() {
    let (a, _b) = pair_nodes().await;
    let now = crate::outbox::now_ms().unwrap();
    let today = day_string(now, 0);
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        for i in 0..250u64 {
            inner.stored.rows.push(DirectRow {
                peer: a.id,
                peer_tester: String::new(),
                run: format!("{i:032x}"),
                role: DirectRole::Ask,
                by: DirectBy::Schedule,
                day: today.clone(),
                at_ms: now - (250 - i) * 1000,
                net: DirectNetKind::Mobile,
                metered: true,
                operator: Some(DirectOperator::Airtel),
                v4: true,
                v6: false,
                result: DirectResult::Direct,
                connect_ms: Some(10),
                direct_ms: Some(20),
                path: Some(DirectPath::V6),
                same_lan: false,
                rtt_relay_ms: Some(30),
                rtt_direct_ms: Some(4),
                dropped_back: false,
                verdicts: Some(DirectVerdicts::Both),
                reported: false,
            });
        }
    }
    // As after a restart: this start has built nothing, but the saved count
    // for today is already four.
    assert!(
        !a.state().direct.wants_report(&today, 0, 4),
        "four numbers used: rows wait, and no row JSON is built"
    );
    assert!(
        a.state().direct.wants_report(&today, 0, 3),
        "three used: a full section still wants a report"
    );
    // Within one start the in-memory cap still holds on its own.
    for _ in 0..DIRECT_REPORTS_PER_DAY {
        a.state().direct.note_report_section(&today);
    }
    assert!(!a.state().direct.wants_report(&today, 0, 0));
}

#[tokio::test]
async fn pair_gap_limit_on_both_sides() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_passing("first run", &[&a, &b], || {
        a.results() == ["direct"] && b.results() == ["direct"]
    })
    .await;
    // Asker side: an immediate second tap is a limit, and no ask goes out.
    let asks_before = a.direct_sent(b.id, "direct_ask");
    let outcome = a.node().direct_test_now().await;
    assert_eq!(outcome["outcome"], json!("limit"));
    assert_eq!(outcome["skipped_limit"], json!(1));
    assert_eq!(a.direct_sent(b.id, "direct_ask"), asks_before);
    // Answerer side: a raw ask inside the gap is answered `limit`.
    let ready_before = b.direct_sent(a.id, "direct_ready");
    b.state()
        .direct_handle(a.id, &ask_text(&fresh_run(81), base, &fresh_key(81)));
    b.pass().await;
    assert_eq!(b.direct_sent(a.id, "direct_ready"), ready_before + 1);
    assert_eq!(fb.counts().0, 1);
    // After the gap the button works again (both clocks move together).
    a.set_clocks(base + 181_000, 181_000);
    b.set_clocks(base + 181_000, 181_000);
    assert_eq!(
        a.node().direct_test_now().await["outcome"],
        json!("started")
    );
    wait_passing("second run after the gap", &[&a, &b], || {
        a.results() == ["direct", "direct"]
    })
    .await;
}

#[tokio::test]
async fn pair_day_limit_on_both_sides() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    let today = day_string(base, 0);
    for node in [&a, &b] {
        let mut inner = node.state().direct.inner.lock().unwrap();
        let pair = inner
            .stored
            .pairs
            .get_mut(&node_peer(node, &[&a, &b]))
            .unwrap();
        pair.asks_day.clone_from(&today);
        pair.asks_today = 50;
        pair.last_ask_ms = None;
        node.state()
            .direct
            .save_locked(&node.state().identity, &mut inner);
    }
    fn node_peer(node: &TestNode, both: &[&TestNode]) -> NodeId {
        both.iter().find(|peer| peer.id != node.id).unwrap().id
    }
    assert_eq!(a.node().direct_test_now().await["outcome"], json!("limit"));
    assert_eq!(a.direct_sent(b.id, "direct_ask"), 0);
    let ready_before = b.direct_sent(a.id, "direct_ready");
    b.state()
        .direct_handle(a.id, &ask_text(&fresh_run(91), base, &fresh_key(91)));
    b.pass().await;
    assert_eq!(b.direct_sent(a.id, "direct_ready"), ready_before + 1);
    assert_eq!(fb.counts().0, 0);
}

#[tokio::test]
async fn phone_day_limit_on_both_sides() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    let today = day_string(base, 0);
    for node in [&a, &b] {
        let mut inner = node.state().direct.inner.lock().unwrap();
        inner.stored.phone_day = today.clone();
        inner.stored.phone_runs_today = 150;
        node.state()
            .direct
            .save_locked(&node.state().identity, &mut inner);
    }
    assert_eq!(a.node().direct_test_now().await["outcome"], json!("limit"));
    assert_eq!(a.direct_sent(b.id, "direct_ask"), 0);
    let ready_before = b.direct_sent(a.id, "direct_ready");
    b.state()
        .direct_handle(a.id, &ask_text(&fresh_run(95), base, &fresh_key(95)));
    b.pass().await;
    assert_eq!(b.direct_sent(a.id, "direct_ready"), ready_before + 1);
    assert_eq!(fb.counts().0, 0);
}

#[tokio::test]
async fn slept_when_wall_outruns_monotonic() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate_a = Arc::new(AtomicBool::new(false));
    let gate_b = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate_a.clone());
    fb.set_answer_gate(gate_b.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("both measuring", || {
        fa.counts().1 == 1 && fb.counts().0 == 1
    })
    .await;
    // Both phones suspend for 10 s of wall time; monotonic time barely moves.
    a.set_clocks(base + 10_000, 1_000);
    b.set_clocks(base + 10_000, 1_000);
    gate_a.store(true, Ordering::Relaxed);
    gate_b.store(true, Ordering::Relaxed);
    wait_passing("slept rows", &[&a, &b], || {
        a.results() == ["slept"] && b.results() == ["slept"]
    })
    .await;
}

#[tokio::test]
async fn dial_hard_timer_stops_hung_runner() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.set_hang_dial();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("dial started", || fa.counts().1 == 1).await;
    a.set_clocks(base + 81_000, 81_000);
    a.pass().await;
    assert_eq!(a.results(), ["error"]);
    assert!(fa.counts().2 >= 1, "hung runner was told to stop");
}

#[tokio::test]
async fn network_change_ends_run() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate_a = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate_a.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("dial measuring", || fa.counts().1 == 1).await;
    let mut roaming = wifi_facts();
    roaming.roaming = true;
    a.set_facts(roaming);
    a.pass().await;
    assert_eq!(a.results(), ["network_changed"]);
    assert!(fa.counts().2 >= 1);
    gate_a.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn runner_panic_becomes_error() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.state.lock().unwrap().panic_dial = true;
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(10_800);
    a.node().direct_test_now().await;
    for _ in 0..200 {
        a.pass().await;
        b.pass().await;
        if a.direct_pending() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    a.set_clocks(base + 4_000, 4_000);
    wait_passing("panic is an error row", &[&a, &b], || {
        a.results() == ["error"]
    })
    .await;
}

#[tokio::test]
async fn three_errors_in_a_row_stop_until_restart() {
    let (mut a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.set_dial(DirectRunnerOutcome::Error);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    for i in 0..3 {
        a.set_clocks(base + i * 181_000, i * 181_000);
        b.set_clocks(base + i * 181_000, i * 181_000);
        assert_eq!(
            a.node().direct_test_now().await["outcome"],
            json!("started"),
            "run {} should start",
            i + 1
        );
        for _ in 0..200 {
            a.pass().await;
            b.pass().await;
            if a.direct_pending() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        a.set_clocks(base + i * 181_000 + 4_000, i * 181_000 + 4_000);
        b.set_clocks(base + i * 181_000 + 4_000, i * 181_000 + 4_000);
        if i == 2 {
            // A contact still waiting for its turn when the stop comes.
            let waiting = Identity::generate().unwrap().id();
            let mut runtime = a.node().state.direct.runtime.lock().unwrap();
            runtime.test_now_queue.push_back(waiting);
        }
        wait_passing("error row", &[&a, &b], || {
            a.results().iter().filter(|r| **r == "error").count() == (i as usize) + 1
        })
        .await;
    }
    let status = a.node().direct_status();
    assert_eq!(status["error_disabled"], json!(true));
    assert_eq!(status["available"], json!(false));
    assert_eq!(status["state"], json!("error_disabled"));
    assert_eq!(status["next"], json!([]), "the queue goes with the stop");
    assert_eq!(
        a.node().direct_test_now().await["outcome"],
        json!("unavailable")
    );
    assert!(
        a.node().direct_set(true).await.is_err(),
        "still off until restart"
    );
    // Restart clears the stop; the switch itself was persisted on.
    a.stop().await;
    a.start(&[(b.key, b.addr)]).await;
    a.set_runner(fa.clone());
    a.set_facts(wifi_facts());
    let status = a.node().direct_status();
    assert_eq!(status["error_disabled"], json!(false));
    assert_eq!(status["on"], json!(true));
    assert_eq!(status["available"], json!(true));
}

#[tokio::test]
async fn off_cancels_run_sends_off_and_never_loops() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fb.set_hang_answer(false);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("answerer hung", || fb.counts().0 == 1).await;
    a.node().direct_set(false).await.unwrap();
    assert_eq!(a.results(), ["stopped"]);
    assert_eq!(a.direct_sent(b.id, "direct_off"), 1);
    assert_eq!(a.node().direct_status()["on"], json!(false));
    // B learns its peer turned off and its hung run ends as stopped.
    wait_passing("answerer stopped", &[&a, &b], || b.results() == ["stopped"]).await;
    assert!(fb.counts().2 >= 1, "answerer runner told to stop");
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    assert_eq!(
        b.direct_sent(a.id, "direct_off"),
        0,
        "an off is never answered"
    );
    assert_eq!(
        a.direct_sent(b.id, "direct_off"),
        1,
        "no second off, no loop"
    );
    // B turning off afterwards sends nothing: its only paired peer already turned
    // off and was told, exactly as the delivery check's own off behaves.
    b.node().direct_set(false).await.unwrap();
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    assert_eq!(b.direct_sent(a.id, "direct_off"), 0);
    assert_eq!(a.direct_sent(b.id, "direct_off"), 1);
}

#[tokio::test]
async fn delivery_off_forces_direct_off() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("one run", &[&a, &b], || a.results() == ["direct"]).await;
    a.set_on(false).await;
    let status = a.node().direct_status();
    assert_eq!(status["on"], json!(false));
    assert_eq!(status["delivery_on"], json!(false));
    assert_eq!(a.direct_sent(b.id, "direct_off"), 1, "peer told directly");
    // Turning delivery back on does not bring direct back.
    a.set_on(true).await;
    wait_passing("delivery re-paired", &[&a, &b], || {
        a.check_taking(b.id) && b.check_taking(a.id)
    })
    .await;
    assert_eq!(a.node().direct_status()["on"], json!(false));
}

#[tokio::test]
async fn schedule_one_ask_per_window_by_lower_tester() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    // Last second of the morning window.
    let base = a.clock_base(43_199);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    let a_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let b_tester = b.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let (asker, other, peer_id) = if a_tester < b_tester {
        (&a, &b, b.id)
    } else {
        (&b, &a, a.id)
    };
    for _ in 0..5 {
        other.pass().await;
    }
    assert_eq!(
        other.direct_sent(peer_id, "direct_ask"),
        0,
        "only the lower tester asks"
    );
    wait_passing("scheduled run", &[&a, &b], || {
        a.results() == ["direct"] && b.results() == ["direct"]
    })
    .await;
    assert_eq!(asker.direct_sent(peer_id, "direct_ask"), 1);
    let asker_rows = asker.direct_rows();
    assert_eq!(asker_rows[0]["by"], json!("schedule"));
    // The window is spent: more passes send no second scheduled ask.
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    assert_eq!(asker.direct_sent(peer_id, "direct_ask"), 1);
}

#[tokio::test]
async fn test_now_one_run_per_contact_in_turn() {
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    let mut c = TestNode::new("C");
    c.start(&[(a.key, a.addr), (b.key, b.addr)]).await;
    b.start(&[(a.key, a.addr), (c.key, c.addr)]).await;
    a.start(&[(b.key, b.addr), (c.key, c.addr)]).await;
    let (fa, fb, fc) = (FakeRunner::new(), FakeRunner::new(), FakeRunner::new());
    let gate_b = Arc::new(AtomicBool::new(false));
    let gate_c = Arc::new(AtomicBool::new(false));
    fb.set_answer_gate_before_signal(gate_b.clone());
    fc.set_answer_gate_before_signal(gate_c.clone());
    for node in [&a, &b, &c] {
        node.set_on(true).await;
    }
    wait_passing("all delivery paired", &[&a, &b, &c], || {
        a.check_taking(b.id) && a.check_taking(c.id) && b.check_taking(c.id)
    })
    .await;
    for (node, fake) in [(&a, &fa), (&b, &fb), (&c, &fc)] {
        node.set_runner(fake.clone());
        node.set_facts(wifi_facts());
    }
    let night = a.clock_base(10_800);
    for node in [&a, &b, &c] {
        node.set_clocks(night, 0);
        node.node().direct_set(true).await.unwrap();
    }
    wait_passing("A paired with both", &[&a, &b, &c], || {
        a.direct_taking(b.id) && a.direct_taking(c.id)
    })
    .await;
    let outcome = a.node().direct_test_now().await;
    assert_eq!(outcome["queued"], json!(2));
    // Queue order is by contact id; whichever answerer started first holds its gate.
    wait_for("one answerer started", || {
        fb.counts().0 + fc.counts().0 == 1
    })
    .await;
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
        c.pass().await;
    }
    assert_eq!(
        fb.counts().0 + fc.counts().0,
        1,
        "one run at a time on this phone"
    );
    let b_first = fb.counts().0 == 1;
    if b_first {
        gate_b.store(true, Ordering::Relaxed);
    } else {
        gate_c.store(true, Ordering::Relaxed);
    }
    wait_for("first contact done", || a.results().len() == 1).await;
    if b_first {
        gate_c.store(true, Ordering::Relaxed);
    } else {
        gate_b.store(true, Ordering::Relaxed);
    }
    wait_passing("both contacts tested once", &[&a, &b, &c], || {
        a.results().len() == 2 && b.results().len() == 1 && c.results().len() == 1
    })
    .await;
    assert_eq!(fa.counts().1, 2, "one dial per contact");
    let mut peers: Vec<Value> = a
        .direct_rows()
        .iter()
        .map(|row| row["peer"].clone())
        .collect();
    peers.sort_by_key(|peer| peer.to_string());
    let mut want = vec![json!(b.id), json!(c.id)];
    want.sort_by_key(|peer| peer.to_string());
    assert_eq!(peers, want);
    assert!(a.results().iter().all(|result| *result == "direct"));
}

#[tokio::test]
async fn network_facts_block_every_run_kind() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    // No facts at all (fresh runtime on a third node): waiting, no_facts.
    let mut solo = TestNode::new("solo");
    solo.start(&[]).await;
    solo.set_on(true).await;
    solo.set_runner(FakeRunner::new());
    solo.node().direct_set(true).await.unwrap();
    let status = solo.node().direct_status();
    assert_eq!(status["state"], json!("waiting"));
    assert_eq!(status["reason"], json!("no_facts"));
    let mut vpn = wifi_facts();
    vpn.vpn = true;
    let mut captive = wifi_facts();
    captive.captive = true;
    let mut unvalidated = wifi_facts();
    unvalidated.validated = false;
    let mut roaming = wifi_facts();
    roaming.roaming = true;
    let mut no_chat = wifi_facts();
    no_chat.internet_chat = false;
    let mut no_chat_roaming = wifi_facts();
    no_chat_roaming.internet_chat = false;
    no_chat_roaming.roaming = true;
    for (facts, reason) in [
        (no_chat, "internet_chat"),
        // Internet chat is checked first, ahead of every other block (C2).
        (no_chat_roaming, "internet_chat"),
        (roaming, "roaming"),
        (vpn, "vpn"),
        (captive, "captive"),
        (unvalidated, "not_validated"),
    ] {
        a.set_facts(facts);
        let status = a.node().direct_status();
        assert_eq!(status["state"], json!("waiting"), "{reason}");
        assert_eq!(status["reason"], json!(reason));
        assert_eq!(
            a.node().direct_test_now().await["outcome"],
            json!("waiting")
        );
        assert_eq!(fb.counts().0, 0, "{reason} must not start a run");
    }
    // D-121: mobile data and metered Wi-Fi count like any other network.
    let mut metered_wifi = wifi_facts();
    metered_wifi.metered = true;
    for facts in [
        mobile_facts(DirectOperator::Airtel),
        metered_wifi,
        wifi_facts(),
    ] {
        a.set_facts(facts);
        assert_eq!(a.node().direct_status()["state"], json!("ready"));
    }
}

#[tokio::test]
async fn clearing_network_facts_ends_a_run() {
    // C3/T9: taking the facts away (None) ends a running dial as
    // `network_changed`, like any other facts change.
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate_a = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate_a.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("dial measuring", || fa.counts().1 == 1).await;
    a.node().direct_set_network_facts(None);
    a.pass().await;
    assert_eq!(a.results(), ["network_changed"]);
    assert!(fa.counts().2 >= 1, "runner was told to stop");
    gate_a.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn mobile_run_reports_operator_word_only() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    // C1: the operator word is mapped in Kotlin; Rust only carries the word.
    let operator = DirectOperator::Jio;
    a.set_facts(mobile_facts(operator));
    b.set_facts(mobile_facts(operator));
    a.node().direct_test_now().await;
    wait_passing("mobile run", &[&a, &b], || a.results() == ["direct"]).await;
    let offset = a.state().check_pairs_snapshot().utc_offset_secs;
    let rows = a.state().direct.report_snapshot(offset);
    assert_eq!(rows[0].value["net"], json!("mobile"));
    assert_eq!(rows[0].value["operator"], json!("jio"));
    let text = serde_json::to_string(&rows[0].value).unwrap();
    assert!(
        !text.contains("Reliance"),
        "raw operator name never stored: {text}"
    );
}

#[tokio::test]
async fn older_peer_ignores_direct_messages() {
    // The 0.3.16 wire shape parses a direct text fine and ignores the new fields
    // and the unknown kind (its match falls through, as check.rs has always done).
    #[derive(serde::Deserialize)]
    struct OldWire {
        kind: String,
        #[allow(dead_code)]
        tester: Option<String>,
        #[allow(dead_code)]
        answer: Option<bool>,
        #[allow(dead_code)]
        seq: Option<u64>,
        #[allow(dead_code)]
        planned: Option<u64>,
        #[allow(dead_code)]
        pad: Option<String>,
    }
    let text = direct_wire_text(DirectWireMsg {
        kind: "direct_ask".into(),
        tester: Some("ABCDEFGH".into()),
        answer: None,
        run: Some(fresh_run(3)),
        at_ms: Some(123),
        key: Some(fresh_key(3)),
        by: Some("button".into()),
        reason: None,
        pad: None,
    });
    let old: OldWire = serde_json::from_str(&text).unwrap();
    assert_eq!(old.kind, "direct_ask");

    // Integration: a delivery-paired peer whose direct switch is off (the update
    // default) consumes `direct_on` silently: nothing shown, nothing answered.
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, false).await;
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    assert_eq!(
        a.direct_sent(b.id, "direct_on"),
        1,
        "A announced itself once"
    );
    assert_eq!(b.direct_sent(a.id, "direct_on"), 0);
    assert_eq!(b.direct_sent(a.id, "direct_off"), 0);
    assert_eq!(b.check_inbox_len(), 0, "never shown in the inbox");
    assert!(b.results().is_empty());
    assert!(!a.direct_taking(b.id));
}

#[tokio::test]
async fn report_unchanged_without_switch_and_capped_with_rows() {
    // Without the direct switch the report has no `direct` key at all.
    let (a, b) = pair_nodes().await;
    a.set_on(true).await;
    b.set_on(true).await;
    wait_passing("delivery pairing", &[&a, &b], || {
        a.check_taking(b.id) && b.check_taking(a.id)
    })
    .await;
    a.node().check_send_now().await;
    let last = a.node().check_status()["last_report"].clone();
    assert!(last.is_object(), "a report was built: {last}");
    assert!(
        last.get("direct").is_none(),
        "unchanged bytes without the switch"
    );
    // Stronger: the exact key set is today's, nothing added or renamed.
    let mut keys: Vec<&str> = last
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "android",
            "app",
            "day",
            "got",
            "id",
            "phone",
            "phone_events",
            "sent",
            "tester",
            "utc_offset",
            "v",
        ]
    );

    // With rows: direct section at most 16 KiB, oldest out first, total within 64 KiB.
    let fa = FakeRunner::new();
    a.set_runner(fa.clone());
    a.set_facts(wifi_facts());
    a.node().direct_set(true).await.unwrap();
    let b_tester = b.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let now = crate::outbox::now_ms().unwrap();
    let today = day_string(now, 0);
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        for i in 0..250u64 {
            inner.stored.rows.push(DirectRow {
                peer: b.id,
                peer_tester: b_tester.clone(),
                run: format!("{i:032x}"),
                role: DirectRole::Ask,
                by: DirectBy::Schedule,
                day: today.clone(),
                at_ms: now - (250 - i) * 1000,
                net: DirectNetKind::Mobile,
                metered: true,
                operator: Some(DirectOperator::Airtel),
                v4: true,
                v6: false,
                result: DirectResult::Direct,
                connect_ms: Some(10),
                direct_ms: Some(20),
                path: Some(DirectPath::V6),
                same_lan: false,
                rtt_relay_ms: Some(30),
                rtt_direct_ms: Some(4),
                dropped_back: false,
                verdicts: Some(DirectVerdicts::Both),
                reported: false,
            });
        }
        a.state()
            .direct
            .save_locked(&a.state().identity, &mut inner);
    }
    // Sealed reports pile up while nobody uploads (no tester server in
    // this fixture): once two wait, "send now" answers "waiting" and
    // builds nothing (check.rs MAX_REPORTS_WAITING_FORCED), so last_report
    // would still be the no-direct report built above and the rows would
    // look missing. That is a test-fixture race, not lost rows: unreported
    // rows stay unreported and join the next built report. Simulate the
    // uploads having drained so the forced report below is built.
    a.node().check_drain_waiting_reports_for_test();
    let outcome = a.node().check_send_now().await;
    assert_eq!(outcome["outcome"].as_str(), Some("made"), "{outcome}");
    let last = a.node().check_status()["last_report"].clone();
    let direct = last["direct"]
        .as_array()
        .expect("direct rows in the report");
    assert!(
        !direct.is_empty() && direct.len() < 250,
        "what does not fit waits"
    );
    let direct_bytes = serde_json::to_vec(&direct).unwrap().len();
    assert!(
        direct_bytes <= 16 * 1024,
        "direct section {direct_bytes} bytes"
    );
    let total = serde_json::to_vec(&last).unwrap().len();
    assert!(
        total + 48 <= 64 * 1024,
        "report stays within its present limit"
    );
    // Included rows are marked reported; trimmed rows stay for the next report.
    {
        let inner = a.state().direct.inner.lock().unwrap();
        // "Send now" runs a pass first, so two reports with rows were built:
        // the oldest rows went, in order, and the newest wait.
        let sent = inner
            .stored
            .rows
            .iter()
            .take_while(|row| row.reported)
            .count();
        assert_eq!(
            inner.stored.rows.iter().filter(|row| row.reported).count(),
            sent,
            "oldest first"
        );
        assert!(sent > direct.len() && sent < 250);
        assert_eq!(
            direct.last().unwrap()["run"],
            json!(inner.stored.rows[sent - 1].run)
        );
    }
    // Further passes the same day build the other reports: three with rows in
    // all. The day's first number went to the row-less report above, and the
    // saved-count gate (D-121 review) stops row reports at four numbers used
    // today, so four numbers stay free for other reports. (When the first
    // report of the day carries rows, as usual, four row reports fit.)
    let unsent = || {
        let inner = a.state().direct.inner.lock().unwrap();
        inner.stored.rows.iter().filter(|row| !row.reported).count()
    };
    let mut reports_with_rows = 2;
    for _ in 0..6 {
        a.node().check_drain_waiting_reports_for_test();
        let before = unsent();
        a.state().check_pass().await;
        reports_with_rows += u32::from(unsent() < before);
    }
    assert_eq!(
        reports_with_rows, 3,
        "no fourth row report, with rows waiting"
    );
    assert!(
        250 - unsent() >= 120,
        "most of a day's tests reach the team"
    );
    assert!(unsent() > 0);
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        inner.stored.lost_rows = 7;
    }
    a.node().check_drain_waiting_reports_for_test();
    a.state().check_pass().await;
    a.node().check_drain_waiting_reports_for_test();
    assert_eq!(a.node().check_send_now().await["outcome"], json!("made"));
    let report = a.node().check_status()["last_report"].clone();
    // "Send now" is not gated by the saved count (that gate is for the
    // automatic extra reports), so it may carry the rows still waiting.
    assert!(
        report["phone_events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"] == "direct_rows_dropped 7"),
        "{report}"
    );
    // Scan: fixed words only, no address, no key-shaped field, no raw operator name.
    let allowed: std::collections::BTreeSet<&str> = [
        "run",
        "peer",
        "role",
        "day",
        "at",
        "by",
        "net",
        "metered",
        "operator",
        "v4",
        "v6",
        "result",
        "verdicts",
        "connect_ms",
        "direct_ms",
        "path",
        "same_lan",
        "rtt_relay_ms",
        "rtt_direct_ms",
        "dropped_back",
    ]
    .into_iter()
    .collect();
    for row in direct {
        for field in row.as_object().unwrap().keys() {
            assert!(allowed.contains(field.as_str()), "unexpected field {field}");
        }
        assert!(matches!(row["operator"].as_str(), Some("airtel")));
        assert!(matches!(row["result"].as_str(), Some("direct")));
    }
    let text = serde_json::to_string(&last).unwrap();
    assert!(!text.contains("127.0.0.1") && !text.contains("Airtel India"));
    assert!(!text.contains("\"key\""));
}

#[tokio::test]
async fn restart_persists_store_and_damaged_store_means_off() {
    let (mut a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("one run", &[&a, &b], || a.results() == ["direct"]).await;
    // The sealed file exists beside the check store, mode 0600.
    let direct_path = storage::state_path(&a.dir.join("control.sock"), ".check/direct").unwrap();
    let meta = std::fs::metadata(&direct_path).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        meta.permissions().mode() & 0o077,
        0,
        "direct store is private"
    );
    a.stop().await;
    a.start(&[(b.key, b.addr)]).await;
    a.set_runner(fa.clone());
    a.set_facts(wifi_facts());
    let status = a.node().direct_status();
    assert_eq!(status["on"], json!(true), "the switch persisted");
    assert!(a.direct_taking(b.id), "the agreement persisted");
    assert_eq!(a.results(), ["direct"], "the row persisted");
    // Damage the file: the node still starts, the trial is off, nothing runs.
    a.stop().await;
    std::fs::write(&direct_path, b"not json").unwrap();
    a.start(&[(b.key, b.addr)]).await;
    a.set_runner(fa.clone());
    a.set_facts(wifi_facts());
    let status = a.node().direct_status();
    assert_eq!(status["damaged"], json!(true));
    assert_eq!(status["on"], json!(false));
    assert_eq!(status["available"], json!(false));
    assert!(a.node().direct_set(true).await.is_err());
    assert_eq!(
        a.node().direct_test_now().await["outcome"],
        json!("unavailable")
    );
    assert!(a.node().check_status()["available"].as_bool().unwrap());
    let _ = &b;
}

#[test]
fn missing_damaged_and_future_version_stores_open_off() {
    let identity = Identity::generate().unwrap();
    let owner = identity.id();
    // Missing file: off, not damaged.
    let dir = PathBuf::from(format!(
        "/tmp/pw-direct-missing-{}",
        Uuid::new_v4().simple()
    ));
    storage::private_directory(&dir).unwrap();
    let control = dir.join("n.sock");
    let state = DirectState::open(&control, owner, &identity);
    {
        let inner = state.inner.lock().unwrap();
        assert!(!inner.damaged && !inner.stored.on);
    }
    // Future outer version: damaged, off, no crash.
    let path = storage::state_path(&control, ".check/direct").unwrap();
    storage::private_directory(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        format!("{{\"version\":99,\"owner\":\"{owner}\",\"sealed\":\"AA==\"}}"),
    )
    .unwrap();
    let state = DirectState::open(&control, owner, &identity);
    {
        let inner = state.inner.lock().unwrap();
        assert!(inner.damaged && !inner.stored.on);
    }
    // Garbage bytes: damaged, off, no crash.
    std::fs::write(&path, b"garbage").unwrap();
    let state = DirectState::open(&control, owner, &identity);
    let inner = state.inner.lock().unwrap();
    assert!(inner.damaged && !inner.stored.on);
    drop(inner);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn status_and_events_carry_no_keys_or_addresses() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("one run", &[&a, &b], || a.results() == ["direct"]).await;
    // Events captured by the host sink hold no run key, address or tester material
    // from the direct trial (the trial emits no events of its own).
    let events = a.events.lock().unwrap();
    let text = serde_json::to_string(&*events).unwrap();
    for key in fa.captured_keys().into_iter().chain(fb.captured_keys()) {
        assert!(!text.contains(&key), "an event leaked a run key");
    }
    let status_text = serde_json::to_string(&a.node().direct_status()).unwrap();
    for key in fa.captured_keys().into_iter().chain(fb.captured_keys()) {
        assert!(!status_text.contains(&key), "status leaked a run key");
    }
    assert!(!status_text.contains("127.0.0.1"));
    drop(events);
    assert_eq!(
        a.check_inbox_len(),
        0,
        "check messages never reach the inbox view"
    );
}

// --- round 2: review findings C1-C3, H1-H7 (written first, fail on HEAD) -------------------------

#[tokio::test]
async fn sequential_turn_on_pairs_then_off_and_on_again() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    // Delivery pairing is confirmed first; only then do the direct switches move,
    // one after the other, with passes in between.
    a.set_on(true).await;
    b.set_on(true).await;
    wait_passing("delivery paired", &[&a, &b], || {
        a.check_taking(b.id) && b.check_taking(a.id)
    })
    .await;
    for node in [&a, &b] {
        node.set_runner(FakeRunner::new());
        node.set_facts(wifi_facts());
        let night = node.clock_base(10_800);
        node.set_clocks(night, 0);
    }
    a.set_runner(fa.clone());
    b.set_runner(fb.clone());
    a.node().direct_set(true).await.unwrap();
    wait_passing("A's on reached B inbox", &[&a, &b], || {
        a.direct_sent(b.id, "direct_on") == 1
    })
    .await;
    // Give the outbox worker real time to deliver and B to discard it while off.
    sleep(Duration::from_millis(600)).await;
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    assert_eq!(b.check_inbox_len(), 0);
    // B was off, so A's first on went nowhere. B turning on now must still pair:
    // B's on is not an answer, and A must answer it even though A already sent one.
    b.node().direct_set(true).await.unwrap();
    wait_passing("paired after sequential turn-on", &[&a, &b], || {
        a.direct_taking(b.id) && b.direct_taking(a.id)
    })
    .await;
    // Off and on again, same order, must pair again.
    a.node().direct_set(false).await.unwrap();
    b.node().direct_set(false).await.unwrap();
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    a.node().direct_set(true).await.unwrap();
    for _ in 0..10 {
        a.pass().await;
        b.pass().await;
    }
    b.node().direct_set(true).await.unwrap();
    wait_passing("paired after off and on again", &[&a, &b], || {
        a.direct_taking(b.id) && b.direct_taking(a.id)
    })
    .await;
}

#[tokio::test]
async fn ready_after_30s_and_90s_still_completes() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate = Arc::new(AtomicBool::new(false));
    let dial_gate = Arc::new(AtomicBool::new(false));
    fb.set_answer_gate_before_signal(gate.clone());
    fa.set_dial_gate(dial_gate.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    // First run: the answerer comes online 30 s after the ask.
    a.node().direct_test_now().await;
    wait_for("answerer started", || fb.counts().0 == 1).await;
    a.set_clocks(base + 30_000, 30_000);
    b.set_clocks(base + 30_000, 30_000);
    gate.store(true, Ordering::Relaxed);
    wait_for("dial started", || fa.counts().1 == 1).await;
    dial_gate.store(true, Ordering::Relaxed);
    wait_passing("first run direct", &[&a, &b], || {
        a.results() == ["direct"] && b.results() == ["direct"]
    })
    .await;
    // Second run: ready arrives 90 s after the ask. The dial's own 60 s budget
    // starts at the dial, not at the ask, so this must still complete.
    gate.store(false, Ordering::Relaxed);
    dial_gate.store(false, Ordering::Relaxed);
    a.set_clocks(base + 30_000 + 181_000, 30_000 + 181_000);
    b.set_clocks(base + 30_000 + 181_000, 30_000 + 181_000);
    assert_eq!(
        a.node().direct_test_now().await["outcome"],
        json!("started")
    );
    wait_for("answerer started again", || fb.counts().0 == 2).await;
    a.set_clocks(base + 30_000 + 181_000 + 90_000, 30_000 + 181_000 + 90_000);
    b.set_clocks(base + 30_000 + 181_000 + 90_000, 30_000 + 181_000 + 90_000);
    gate.store(true, Ordering::Relaxed);
    wait_for("second dial started", || fa.counts().1 == 2).await;
    assert_eq!(
        a.results(),
        ["direct"],
        "90 s of ask wait must not eat the dial budget"
    );
    dial_gate.store(true, Ordering::Relaxed);
    wait_passing("second run direct", &[&a, &b], || {
        a.results() == ["direct", "direct"]
    })
    .await;
}

#[tokio::test]
async fn three_nobody_connected_do_not_stop_either_trial() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    // B comes online and waits; A's dial always fails, so nobody reaches B.
    // The runner owns the wait and ends it as NobodyConnected (N5).
    fb.set_answer(DirectRunnerOutcome::NobodyConnected, true);
    let post = Arc::new(AtomicBool::new(false));
    fb.set_answer_gate(post.clone());
    fa.set_dial(DirectRunnerOutcome::DialFailed);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    for i in 0..3u64 {
        let t = base + i * 400_000;
        let m = i * 400_000;
        a.set_clocks(t, m);
        b.set_clocks(t, m);
        assert_eq!(
            a.node().direct_test_now().await["outcome"],
            json!("started")
        );
        for _ in 0..200 {
            a.pass().await;
            b.pass().await;
            if a.direct_pending() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        a.set_clocks(t + 4_000, m + 4_000);
        wait_passing("asker no_connection", &[&a, &b], || {
            a.results()
                .iter()
                .filter(|r| **r == "no_connection")
                .count()
                == (i as usize) + 1
        })
        .await;
        // B's waiting ends: nobody connected, three times running. The
        // runner returns at +181 s; the held result settles at +185 s.
        b.set_clocks(t + 181_000, m + 181_000);
        post.store(true, Ordering::Relaxed);
        for _ in 0..100 {
            b.pass().await;
            if b.direct_pending() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        b.set_clocks(t + 185_000, m + 185_000);
        for step in 0..100 {
            b.pass().await;
            if b.results().len() > i as usize {
                break;
            }
            if b.direct_pending() {
                // Stamped at the current clock: step past the hold.
                let at = 185_000 + (step as u64 + 1) * 4_000;
                b.set_clocks(t + at, m + at);
            }
            sleep(Duration::from_millis(10)).await;
        }
        post.store(false, Ordering::Relaxed);
        assert_eq!(
            b.results().last().copied(),
            Some("nobody_connected"),
            "run {} on the answerer",
            i + 1
        );
        assert!(
            !b.node().direct_status()["error_disabled"]
                .as_bool()
                .unwrap()
        );
    }
    assert!(
        !a.node().direct_status()["error_disabled"]
            .as_bool()
            .unwrap()
    );
}

#[tokio::test]
async fn no_periodic_direct_passes_while_off() {
    let mut solo = TestNode::new("solo");
    solo.start(&[]).await;
    solo.set_runner(FakeRunner::new());
    solo.set_facts(wifi_facts());
    // Let any startup passes settle, then count over a real second: the 250 ms
    // ticker on HEAD fires about four times; with no ticker, none fire while off.
    sleep(Duration::from_millis(300)).await;
    let before = *solo.state().direct.pass_count.lock().unwrap();
    sleep(Duration::from_secs(1)).await;
    let after = *solo.state().direct.pass_count.lock().unwrap();
    assert_eq!(
        after, before,
        "no direct pass may run periodically while off"
    );
}

#[tokio::test]
async fn verdicts_matrix_direct_relay_unconfirmed() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    // Run 1: own direct, no verdict exchanged -> unconfirmed (verdicts: own).
    fa.set_dial(measured(DirectVerdict::Direct, None));
    fb.set_answer(measured(DirectVerdict::Direct, None), true);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    settle_held(&a, &b, base, 0, 1).await;
    wait_passing("run 1 unconfirmed", &[&a, &b], || {
        a.results() == ["unconfirmed"] && b.results() == ["unconfirmed"]
    })
    .await;
    // Run 2: peer says relay -> relay (verdicts: both).
    fa.set_dial(measured(DirectVerdict::Direct, Some(DirectVerdict::Relay)));
    fb.set_answer(
        measured(DirectVerdict::Relay, Some(DirectVerdict::Direct)),
        true,
    );
    a.set_clocks(base + 181_000, 181_000);
    b.set_clocks(base + 181_000, 181_000);
    a.node().direct_test_now().await;
    settle_held(&a, &b, base + 181_000, 181_000, 2).await;
    wait_passing("run 2 relay", &[&a, &b], || {
        a.results() == ["unconfirmed", "relay"]
    })
    .await;
    // Run 3: both direct -> direct.
    fa.set_dial(measured(DirectVerdict::Direct, Some(DirectVerdict::Direct)));
    fb.set_answer(
        measured(DirectVerdict::Direct, Some(DirectVerdict::Direct)),
        true,
    );
    a.set_clocks(base + 362_000, 362_000);
    b.set_clocks(base + 362_000, 362_000);
    a.node().direct_test_now().await;
    wait_passing("run 3 direct", &[&a, &b], || {
        a.results() == ["unconfirmed", "relay", "direct"]
    })
    .await;
    let offset = a.state().check_pairs_snapshot().utc_offset_secs;
    let rows = a.state().direct.report_snapshot(offset);
    assert_eq!(rows[0].value["verdicts"], json!("own"));
    assert_eq!(rows[1].value["verdicts"], json!("both"));
    assert_eq!(rows[2].value["verdicts"], json!("both"));
}

#[tokio::test]
async fn network_change_before_failed_result_settles_wins() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate.clone());
    fa.set_dial(DirectRunnerOutcome::DialFailed);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("dial measuring", || fa.counts().1 == 1).await;
    // The dial fails at the same moment the network drops (Android reports the
    // change late): the failed result is held briefly, and the change wins.
    gate.store(true, Ordering::Relaxed);
    wait_for("dial returned", || fa.dial_finished() == 1).await;
    let mut roaming = wifi_facts();
    roaming.roaming = true;
    a.set_facts(roaming);
    a.pass().await;
    assert_eq!(a.results(), ["network_changed"]);
}

#[tokio::test]
async fn block_during_run_stops_it() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("dial measuring", || fa.counts().1 == 1).await;
    let reply = a
        .node()
        .request(crate::Request::ContactBlock { contact: b.id })
        .await;
    assert!(reply.ok, "block reply not ok");
    a.pass().await;
    assert_eq!(a.results(), ["stopped"]);
    assert!(fa.counts().2 >= 1, "runner told to stop on block");
    gate.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn off_with_failing_save_errors_instead_of_reviving() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let direct_path = storage::state_path(&a.dir.join("control.sock"), ".check/direct").unwrap();
    let dir = direct_path.parent().unwrap().to_path_buf();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let result = a.node().direct_set(false).await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        result.is_err(),
        "off must not report success when neither save nor delete works"
    );
}

#[tokio::test]
async fn explicit_off_whose_mark_fails_changes_nothing() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_runner(FakeRunner::new());
    a.set_on(true).await;
    assert_eq!(
        a.node().direct_default_on().await.unwrap()["on"],
        json!(true)
    );
    let state = storage::state_path(&a.dir.join("control.sock"), ".check/direct").unwrap();
    let chosen = state.with_file_name("direct-chosen");
    std::fs::remove_file(&chosen).unwrap();
    let dir = state.parent().unwrap().to_path_buf();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let result = a.node().direct_set(false).await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        result.is_err(),
        "the failed mark reaches the host: {result:?}"
    );
    assert_eq!(a.node().direct_status()["on"], json!(true));
    assert!(!chosen.exists(), "no mark was written");
    a.node().direct_set(false).await.unwrap();
    assert_eq!(a.node().direct_status()["on"], json!(false));
}

#[tokio::test]
async fn damaged_store_during_run_cancels_it() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("dial measuring", || fa.counts().1 == 1).await;
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        inner.damaged = true;
    }
    a.pass().await;
    let active = a.state().direct.runtime.lock().unwrap().active.clone();
    assert!(active.is_none(), "a damaged store ends the run at once");
    assert!(fa.counts().2 >= 1, "runner told to stop");
    gate.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn delivery_off_clears_rows_and_peer_sees_off() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("one run", &[&a, &b], || a.results() == ["direct"]).await;
    a.set_on(false).await;
    assert!(
        a.direct_rows().is_empty(),
        "old direct rows cleared with the tester"
    );
    wait_passing("peer sees direct_off", &[&a, &b], || {
        let inner = b.state().direct.inner.lock().unwrap();
        inner
            .stored
            .pairs
            .get(&a.id)
            .is_some_and(|pair| pair.peer_off)
    })
    .await;
}

#[tokio::test]
async fn both_tap_test_now_lower_tester_wins() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    let a_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let b_tester = b.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let (lower, higher) = if a_tester < b_tester {
        (&a, &b)
    } else {
        (&b, &a)
    };
    let (lower_fake, higher_fake) = if a_tester < b_tester {
        (&fa, &fb)
    } else {
        (&fb, &fa)
    };
    lower.node().direct_test_now().await;
    higher.node().direct_test_now().await;
    wait_passing("one joined run", &[&a, &b], || {
        lower.results().contains(&"direct") && higher.results().contains(&"direct")
    })
    .await;
    assert_eq!(lower_fake.counts().1, 1, "lower tester dialled");
    assert_eq!(
        higher_fake.counts().1,
        0,
        "higher tester yielded, never dialled"
    );
}

#[tokio::test]
async fn answerer_gap_tolerance_accepts_at_160s() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_passing("first run", &[&a, &b], || a.results() == ["direct"]).await;
    a.set_clocks(base + 160_000, 160_000);
    b.set_clocks(base + 160_000, 160_000);
    b.state().direct_handle(
        a.id,
        &ask_text(&fresh_run(161), base + 160_000, &fresh_key(161)),
    );
    for _ in 0..50 {
        b.pass().await;
        if fb.counts().0 == 2 {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fb.counts().0, 2, "160 s is inside the answerer's tolerance");
}

// D-121 review: a first ask that reaches the answerer 20 s after the asker
// sent it is stamped 20 s late, so the second ask, sent when the asker's
// minute is up, arrives 40 s after the stamp. The answerer's 30 s gap
// takes it (a 45 s gap refused it).
#[tokio::test]
async fn an_ask_40s_after_a_late_stamp_is_accepted() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_passing("first run", &[&a, &b], || a.results() == ["direct"]).await;
    {
        let mut inner = b.state().direct.inner.lock().unwrap();
        inner.stored.pairs.get_mut(&a.id).unwrap().last_ask_ms = Some(base + 20_000);
    }
    a.set_clocks(base + 60_000, 60_000);
    b.set_clocks(base + 60_000, 60_000);
    b.state().direct_handle(
        a.id,
        &ask_text(&fresh_run(162), base + 60_000, &fresh_key(162)),
    );
    for _ in 0..50 {
        b.pass().await;
        if fb.counts().0 == 2 {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        fb.counts().0,
        2,
        "40 s after the late stamp is past the answerer's 30 s gap"
    );
}

#[tokio::test]
async fn answerer_waits_three_minutes_after_ready() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let pre = Arc::new(AtomicBool::new(false));
    let post_b = Arc::new(AtomicBool::new(false));
    let gate_a = Arc::new(AtomicBool::new(false));
    fb.set_answer_gate_before_signal(pre.clone());
    fb.set_answer_gate(post_b.clone());
    fa.set_dial_gate(gate_a.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("answerer started", || fb.counts().0 == 1).await;
    // Online at +40 s, dial arrives at +210 s: inside ready + 180 s.
    a.set_clocks(base + 40_000, 40_000);
    b.set_clocks(base + 40_000, 40_000);
    pre.store(true, Ordering::Relaxed);
    wait_for("dial started", || fa.counts().1 == 1).await;
    // The asker's own dial budget runs from its dial (+40 s), so its clock only
    // reaches +90 s while the answerer's reaches +210 s (ready at +40 s).
    a.set_clocks(base + 90_000, 90_000);
    b.set_clocks(base + 210_000, 210_000);
    b.pass().await;
    assert!(
        b.results().is_empty(),
        "still waiting, inside ready + 180 s: {:?}",
        b.results()
    );
    gate_a.store(true, Ordering::Relaxed);
    post_b.store(true, Ordering::Relaxed);
    wait_passing("both direct", &[&a, &b], || {
        a.results() == ["direct"] && b.results() == ["direct"]
    })
    .await;
}

#[tokio::test]
async fn sleep_while_waiting_ready_does_not_spoil_run() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let pre = Arc::new(AtomicBool::new(false));
    fb.set_answer_gate_before_signal(pre.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("answerer started", || fb.counts().0 == 1).await;
    // A sleeps 20 s of wall time waiting for ready; monotonic barely moves.
    a.set_clocks(base + 20_000, 0);
    b.set_clocks(base + 20_000, 20_000);
    pre.store(true, Ordering::Relaxed);
    for _ in 0..100 {
        a.pass().await;
        b.pass().await;
        if !a.results().is_empty() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        a.results(),
        ["direct"],
        "sleep before the dial is not slept"
    );
}

#[tokio::test]
async fn window_due_during_run_is_not_lost_or_counted() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let pre = Arc::new(AtomicBool::new(false));
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let a_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let b_tester = b.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    // Run the mirror case from whichever side drew the lower tester number.
    let (asker, answerer, answerer_fake) = if a_tester < b_tester {
        fb.set_answer_gate_before_signal(pre.clone());
        (&a, &b, &fb)
    } else {
        fa.set_answer_gate_before_signal(pre.clone());
        (&b, &a, &fa)
    };
    let night = asker.clock_base(10_800);
    asker.set_clocks(night, 0);
    answerer.set_clocks(night, 0);
    asker.node().direct_test_now().await;
    wait_for("answerer accepted the ask", || {
        answerer_fake.counts().0 == 1
    })
    .await;
    // Move both clocks to the last second of the morning window, mid-run.
    let win = asker.clock_base(43_199);
    asker.set_clocks(win, 30_000);
    answerer.set_clocks(win, 30_000);
    for _ in 0..10 {
        asker.pass().await;
        answerer.pass().await;
    }
    let asks_during = {
        let inner = asker.state().direct.inner.lock().unwrap();
        inner.stored.pairs[&answerer.id].asks_today
    };
    assert_eq!(
        asks_during, 1,
        "attempts during a run spend no pair counter"
    );
    pre.store(true, Ordering::Relaxed);
    wait_passing("button run done", &[asker, answerer], || {
        !asker.results().is_empty()
    })
    .await;
    wait_passing("scheduled run follows", &[asker, answerer], || {
        asker.results().len() == 2 && asker.direct_rows()[1]["by"] == json!("schedule")
    })
    .await;
}

#[tokio::test]
async fn limit_replies_are_paced_under_flood() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    b.set_clocks(base, 0);
    let today = day_string(base, 0);
    {
        let mut inner = b.state().direct.inner.lock().unwrap();
        let pair = inner.stored.pairs.get_mut(&a.id).unwrap();
        pair.asks_day = today;
        pair.asks_today = 50;
        pair.last_ask_ms = None;
        b.state()
            .direct
            .save_locked(&b.state().identity, &mut inner);
    }
    let ready_before = b.direct_sent(a.id, "direct_ready");
    for seed in 171u8..174 {
        b.state()
            .direct_handle(a.id, &ask_text(&fresh_run(seed), base, &fresh_key(seed)));
    }
    for _ in 0..10 {
        b.pass().await;
    }
    assert_eq!(
        b.direct_sent(a.id, "direct_ready") - ready_before,
        1,
        "one limit reply per minute, then silence"
    );
    assert_eq!(fb.counts().0, 0);
}

#[tokio::test]
async fn network_id_change_ends_run() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("dial measuring", || fa.counts().1 == 1).await;
    // Same kind of network (Wi-Fi to Wi-Fi), new network number: still a change.
    let mut facts = wifi_facts();
    facts.network = 2;
    a.set_facts(facts);
    a.pass().await;
    assert_eq!(a.results(), ["network_changed"]);
    gate.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn removal_during_run_stops_it() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("dial measuring", || fa.counts().1 == 1).await;
    // Unpinning the contact (what a config removal does at the next start) takes
    // the contact away entirely: the run must stop at the next pass.
    a.state().contacts.write().unwrap().remove(&b.id);
    a.state().direct.wake.notify_one();
    a.pass().await;
    assert_eq!(a.results(), ["stopped"]);
    assert!(fa.counts().2 >= 1, "runner told to stop on removal");
    gate.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn node_stop_and_runner_removal_stop_the_runner() {
    let (mut a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("dial measuring", || fa.counts().1 == 1).await;
    // Removing the runner aborts and stops the call at once (M10).
    a.node().direct_set_runner(None);
    assert!(fa.counts().2 >= 1, "runner told to stop on removal");
    a.pass().await;
    assert_eq!(a.results(), ["stopped"]);
    // Node shutdown during a run stops the runner too.
    a.set_runner(fa.clone());
    gate.store(false, Ordering::Relaxed);
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    assert_eq!(
        a.node().direct_test_now().await["outcome"],
        json!("started")
    );
    wait_for("dial measuring again", || fa.counts().1 == 2).await;
    let stops_before = fa.counts().2;
    a.stop().await;
    assert!(fa.counts().2 > stops_before, "shutdown stopped the runner");
    gate.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn panicking_stop_is_caught() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate.clone());
    fa.state.lock().unwrap().stop_panic = true;
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("dial measuring", || fa.counts().1 == 1).await;
    // Turning off stops the runner; its panic must not take the node down (M11).
    a.node().direct_set(false).await.unwrap();
    assert_eq!(a.results(), ["stopped"]);
    assert_eq!(a.node().direct_status()["on"], json!(false));
    gate.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn secret_never_travels_in_any_form() {
    use base64::Engine;
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("one run", &[&a, &b], || a.results() == ["direct"]).await;
    let secrets: Vec<String> = fa
        .secrets_seen()
        .into_iter()
        .chain(fb.secrets_seen())
        .collect();
    assert!(!secrets.is_empty(), "public_key was consulted");
    for (secret, public) in fa
        .secrets_seen()
        .iter()
        .zip(fa.publics_seen().iter())
        .chain(fb.secrets_seen().iter().zip(fb.publics_seen().iter()))
    {
        assert_ne!(secret, public, "transform must differ from the secret");
    }
    // The wire carried the public keys: each side received the other's public.
    for public in fa.publics_seen() {
        assert!(fb.captured_keys().contains(&public), "B dialled A's public");
    }
    for public in fb.publics_seen() {
        assert!(fa.captured_keys().contains(&public), "A dialled B's public");
    }
    // No surface holds the secret raw, hex or base64.
    let mut surfaces: Vec<String> = Vec::new();
    for node in [&a, &b] {
        let offset = node.state().check_pairs_snapshot().utc_offset_secs;
        for row in node.state().direct.report_snapshot(offset) {
            surfaces.push(serde_json::to_string(&row.value).unwrap());
        }
        surfaces.push(serde_json::to_string(&node.node().direct_status()).unwrap());
        surfaces.push(serde_json::to_string(&node.direct_rows()).unwrap());
        surfaces.push(serde_json::to_string(&*node.events.lock().unwrap()).unwrap());
    }
    for secret_hex in &secrets {
        let bytes = hex::decode(secret_hex).unwrap();
        let forms = [
            secret_hex.clone(),
            base64::engine::general_purpose::STANDARD.encode(&bytes),
            String::from_utf8_lossy(&bytes).into_owned(),
        ];
        for surface in &surfaces {
            for form in &forms {
                if form.len() >= 4 {
                    assert!(
                        !surface.contains(form.as_str()),
                        "secret leaked as {form:?}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn peer_stopped_records_stopped_not_error() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.set_dial(DirectRunnerOutcome::PeerStopped);
    fb.set_answer(DirectRunnerOutcome::PeerStopped, true);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(10_800);
    a.node().direct_test_now().await;
    for _ in 0..200 {
        a.pass().await;
        b.pass().await;
        if a.direct_pending() && b.direct_pending() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    a.set_clocks(base + 4_000, 4_000);
    b.set_clocks(base + 4_000, 4_000);
    wait_passing("both stopped", &[&a, &b], || {
        a.results() == ["stopped"] && b.results() == ["stopped"]
    })
    .await;
    assert!(
        !a.node().direct_status()["error_disabled"]
            .as_bool()
            .unwrap()
    );
    assert!(
        !b.node().direct_status()["error_disabled"]
            .as_bool()
            .unwrap()
    );
}

#[tokio::test]
async fn never_used_trial_writes_no_file() {
    let (a, b) = pair_nodes().await;
    a.set_on(true).await;
    b.set_on(true).await;
    wait_passing("delivery paired", &[&a, &b], || {
        a.check_taking(b.id) && b.check_taking(a.id)
    })
    .await;
    a.node().check_send_now().await;
    a.set_on(false).await;
    for _ in 0..5 {
        a.pass().await;
        b.pass().await;
    }
    let path = storage::state_path(&a.dir.join("control.sock"), ".check/direct").unwrap();
    assert!(
        !path.exists(),
        "no .check/direct for people who never used the trial"
    );
}

#[tokio::test]
async fn crash_between_saves_keeps_direct_rows_unreported() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("one run", &[&a, &b], || a.results() == ["direct"]).await;
    // The check store's save fails after its rename (the crash window, M8): the
    // direct rows must not have been marked saved yet.
    let control = a.dir.join("control.sock");
    let check_path = storage::state_path(&control, ".check/state.json").unwrap();
    storage::fail_after_rename::arm(&check_path);
    let outcome = a.node().check_send_now().await;
    storage::fail_after_rename::disarm(&check_path);
    assert_eq!(outcome["outcome"], json!("unavailable"));
    let identity = storage::load_identity(&a.identity_path).unwrap();
    let reopened = DirectState::open(&control, a.id, &identity);
    let inner = reopened.inner.lock().unwrap();
    assert_eq!(inner.stored.rows.len(), 1);
    assert!(
        !inner.stored.rows[0].reported,
        "direct row survives on disk for the next report"
    );
}

#[tokio::test]
async fn restart_after_off_stays_off() {
    let (mut a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("one run", &[&a, &b], || a.results() == ["direct"]).await;
    a.node().direct_set(false).await.unwrap();
    a.stop().await;
    a.start(&[(b.key, b.addr)]).await;
    a.set_runner(fa.clone());
    a.set_facts(wifi_facts());
    let status = a.node().direct_status();
    assert_eq!(status["on"], json!(false), "off persisted across restart");
    assert_eq!(a.results(), ["direct"], "rows kept for the next report");
}

#[tokio::test]
async fn old_rows_prune_while_off() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("one run", &[&a, &b], || a.results() == ["direct"]).await;
    let old_at = a.state().direct_wall_ms() - 8 * DAY_MS;
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        let mut row = inner.stored.rows[0].clone();
        row.at_ms = old_at;
        row.run = fresh_run(201);
        inner.stored.rows.push(row);
    }
    assert_eq!(a.direct_rows().len(), 2);
    a.node().direct_set(false).await.unwrap();
    for _ in 0..3 {
        a.pass().await;
    }
    assert_eq!(a.direct_rows().len(), 1, "the 8-day row pruned while off");
    assert_eq!(a.results(), ["direct"]);
}

#[tokio::test]
async fn gap_counts_across_midnight_and_ignores_future_stamps() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    let yesterday = day_string(base - DAY_MS, 0);
    // Last ask 60 s ago but on yesterday's counter: the gap still applies.
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        let pair = inner.stored.pairs.get_mut(&b.id).unwrap();
        pair.asks_day = yesterday;
        pair.asks_today = 5;
        pair.last_ask_ms = Some(base - 59_000);
        a.state()
            .direct
            .save_locked(&a.state().identity, &mut inner);
    }
    assert_eq!(a.node().direct_test_now().await["outcome"], json!("limit"));
    // A stamp set far ahead by a clock once moved must not block for days.
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        let pair = inner.stored.pairs.get_mut(&b.id).unwrap();
        pair.asks_day = day_string(base, 0);
        pair.asks_today = 0;
        pair.last_ask_ms = Some(base + 10 * DAY_MS);
        a.state()
            .direct
            .save_locked(&a.state().identity, &mut inner);
    }
    assert_eq!(
        a.node().direct_test_now().await["outcome"],
        json!("started")
    );
    wait_passing("run after future stamp ignored", &[&a, &b], || {
        a.results() == ["direct"]
    })
    .await;
}

#[tokio::test]
async fn asks_flood_does_not_starve_ready() {
    // Three nodes: C is pinned by A but never pairs with A; A-B pair direct.
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    let mut c = TestNode::new("C");
    c.start(&[(a.key, a.addr), (b.key, b.addr)]).await;
    b.start(&[(a.key, a.addr), (c.key, c.addr)]).await;
    a.start(&[(b.key, b.addr), (c.key, c.addr)]).await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let fc = FakeRunner::new();
    let pre = Arc::new(AtomicBool::new(false));
    fb.set_answer_gate_before_signal(pre.clone());
    a.set_on(true).await;
    b.set_on(true).await;
    wait_passing("A-B delivery pairing", &[&a, &b], || {
        a.check_taking(b.id) && b.check_taking(a.id)
    })
    .await;
    for (node, fake) in [(&a, &fa), (&b, &fb), (&c, &fc)] {
        node.set_runner(fake.clone());
        node.set_facts(wifi_facts());
        let night = node.clock_base(10_800);
        node.set_clocks(night, 0);
    }
    a.node().direct_set(true).await.unwrap();
    b.node().direct_set(true).await.unwrap();
    wait_passing("A-B direct pairing", &[&a, &b], || {
        a.direct_taking(b.id) && b.direct_taking(a.id)
    })
    .await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    c.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("answerer started", || fb.counts().0 == 1).await;
    // Flood A's event queue with asks from C (over the ask cap), then let the
    // genuine ready from B arrive: separate caps mean it is still queued (Low).
    let wall = a.state().direct_wall_ms();
    for seed in 1..40u8 {
        a.state()
            .direct_handle(c.id, &ask_text(&fresh_run(seed), wall, &fresh_key(seed)));
    }
    pre.store(true, Ordering::Relaxed);
    for _ in 0..200 {
        a.pass().await;
        b.pass().await;
        if fa.counts().1 >= 1 {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(
        fa.counts().1 >= 1,
        "the ready got through despite the ask flood"
    );
}

#[tokio::test]
async fn scheduled_ask_with_full_outbox_spends_window_once() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let a_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let b_tester = b.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let (asker, answerer) = if a_tester < b_tester {
        (&a, &b)
    } else {
        (&b, &a)
    };
    // Pause the asker's outbox worker and fill its check channel to the cap.
    let (arrived, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *asker.state().outbox_worker_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
    timeout(Duration::from_secs(10), arrived.notified())
        .await
        .expect("outbox worker paused");
    let mut queued = 0;
    for i in 0..12u32 {
        let text = direct_wire_text(DirectWireMsg {
            kind: "probe".into(),
            tester: Some(
                asker.node().check_status()["tester"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            ),
            answer: None,
            run: Some(format!("{i:032x}")),
            at_ms: None,
            key: None,
            by: None,
            reason: None,
            pad: None,
        });
        if asker
            .state()
            .check_queue(answerer.id, text, 60_000)
            .await
            .is_ok()
        {
            queued += 1;
        } else {
            break;
        }
    }
    assert!(queued >= 6, "check channel filled to its cap: {queued}");
    // At the last second of the morning window the scheduled ask is attempted
    // once: the window is spent (mask set) whether the full channel refuses it
    // (counter rolled back) or a slot frees up first (ask queued). Either way
    // there is no per-pass retry with synced writes (M3).
    let win = asker.clock_base(43_199);
    asker.set_clocks(win, 0);
    answerer.set_clocks(win, 0);
    for _ in 0..5 {
        asker.pass().await;
    }
    {
        let inner = asker.state().direct.inner.lock().unwrap();
        let pair = &inner.stored.pairs[&answerer.id];
        assert_eq!(pair.sched_mask & 1, 1, "window spent on the failed attempt");
        assert!(pair.asks_today <= 1, "at most the one attempt counted");
    }
    assert!(
        asker.direct_sent(answerer.id, "direct_ask") <= 1,
        "at most one ask queued"
    );
    release.notify_one();
}

// --- round 4 (re-check of 1c0ccf4a): N1 to N8, Low items, missing/weak tests --

#[tokio::test]
async fn off_pass_and_needs_pass_never_deadlock() {
    let (a, _b) = pair_nodes().await;
    let state = a.state();
    // The needs_pass threads loop until the passes are done, so they cannot
    // finish (and stop contending) before the passes even start.
    let stop = Arc::new(AtomicBool::new(false));
    let mut threads = Vec::new();
    for _ in 0..4 {
        let state = state.clone();
        let stop = stop.clone();
        threads.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::hint::black_box(state.direct_needs_pass());
            }
        }));
    }
    // The passes run on their own thread: a deadlock there must not freeze
    // this test's runtime before it can report.
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let pass_state = state.clone();
    let pass_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            for _ in 0..300 {
                pass_state.direct_pass().await;
            }
        });
        let _ = done_tx.send(());
    });
    assert!(
        done_rx.recv_timeout(Duration::from_secs(45)).is_ok(),
        "direct passes deadlocked against needs_pass"
    );
    stop.store(true, Ordering::Relaxed);
    drop(pass_thread);
    for thread in threads {
        thread.join().unwrap();
    }
}

#[tokio::test]
async fn measured_unconfirmed_is_held_for_late_network_change() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.set_dial(measured(DirectVerdict::Relay, None));
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    for _ in 0..100 {
        a.pass().await;
        b.pass().await;
        if a.direct_pending() || !a.results().is_empty() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(
        a.direct_pending() && a.results().is_empty(),
        "a measured non-direct result is held 3 s like a failed dial (N2): {:?}",
        a.results()
    );
    let mut facts = wifi_facts();
    facts.network = 2;
    a.set_facts(facts);
    for _ in 0..5 {
        a.pass().await;
    }
    assert_eq!(a.results(), ["network_changed"]);
}

#[tokio::test]
async fn sleeping_answerer_and_asker_error_become_slept() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let post = Arc::new(AtomicBool::new(false));
    fb.set_answer_gate(post.clone());
    fb.set_answer(DirectRunnerOutcome::NobodyConnected, true);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("asker dialling", || fa.counts().1 == 1).await;
    // The answerer sleeps after ready: wall jumps 10 minutes, monotonic 10 s.
    b.set_clocks(base + 600_000, 10_000);
    post.store(true, Ordering::Relaxed);
    // Let the pass stamp the held result, then move monotonic past the hold.
    for _ in 0..20 {
        b.pass().await;
        if b.direct_pending() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    b.set_clocks(base + 600_000, 14_000);
    wait_passing("answerer settled", &[&a, &b], || !b.results().is_empty()).await;
    assert_eq!(
        b.results(),
        ["slept"],
        "sleep overrides nobody_connected (N3)"
    );
    // Second run: the asker's dial returns Error after the asker slept.
    let dial_gate = Arc::new(AtomicBool::new(false));
    fa.set_dial(DirectRunnerOutcome::Error);
    fa.set_dial_gate(dial_gate.clone());
    fb.set_answer(
        measured(DirectVerdict::Direct, Some(DirectVerdict::Direct)),
        true,
    );
    a.set_clocks(base + 181_000, 181_000);
    b.set_clocks(base + 181_000, 191_000);
    a.node().direct_test_now().await;
    wait_for("second dial", || fa.counts().1 == 2).await;
    a.set_clocks(base + 181_000 + 300_000, 181_000 + 15_000);
    dial_gate.store(true, Ordering::Relaxed);
    for _ in 0..100 {
        a.pass().await;
        if a.direct_pending() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    a.set_clocks(base + 181_000 + 300_000, 181_000 + 19_000);
    wait_passing("asker settled", &[&a, &b], || a.results().len() == 2).await;
    assert_eq!(
        a.results(),
        ["direct", "slept"],
        "sleep overrides a runner error (N3)"
    );
    assert!(
        !a.node().direct_status()["error_disabled"]
            .as_bool()
            .unwrap()
    );
}

#[tokio::test]
async fn second_stop_while_off_keeps_saved_off_sends() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let a_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        inner.stored.on = false;
        inner.stored.off_sends = vec![DirectOffSend {
            to: b.id,
            tester: a_tester,
        }];
        a.state()
            .direct
            .save_locked(&a.state().identity, &mut inner);
    }
    // Already off: turning off again must not wipe the saved sends (N4).
    a.node().direct_set(false).await.unwrap();
    wait_passing("saved off reached B", &[&a, &b], || {
        let inner = b.state().direct.inner.lock().unwrap();
        inner
            .stored
            .pairs
            .get(&a.id)
            .is_some_and(|pair| pair.peer_off)
    })
    .await;
}

#[tokio::test]
async fn late_connection_after_runner_wait_completes() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let pre = Arc::new(AtomicBool::new(false));
    let post = Arc::new(AtomicBool::new(false));
    let dial_gate = Arc::new(AtomicBool::new(false));
    fb.set_answer_gate_before_signal(pre.clone());
    fb.set_answer_gate(post.clone());
    fa.set_dial_gate(dial_gate.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("answerer started", || fb.counts().0 == 1).await;
    // Online at +40 s; the connection completes at +230 s: past the runner's
    // own 180 s wait after ready (+220 s) but inside the 250 s total (N5).
    a.set_clocks(base + 40_000, 40_000);
    b.set_clocks(base + 40_000, 40_000);
    pre.store(true, Ordering::Relaxed);
    wait_for("asker dialling", || fa.counts().1 == 1).await;
    b.set_clocks(base + 230_000, 230_000);
    b.pass().await;
    assert!(
        b.results().is_empty(),
        "the module must not cut a late connection at ready + 180 s (N5): {:?}",
        b.results()
    );
    a.set_clocks(base + 50_000, 50_000);
    dial_gate.store(true, Ordering::Relaxed);
    post.store(true, Ordering::Relaxed);
    wait_passing("both direct", &[&a, &b], || {
        a.results() == ["direct"] && b.results() == ["direct"]
    })
    .await;
}

#[tokio::test]
async fn pairing_answer_ignores_retry_wait_and_turn_on_clears_it() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, false, false).await;
    let night = a.clock_base(10_800);
    a.set_clocks(night, 0);
    b.set_clocks(night, 0);
    a.node().direct_set(true).await.unwrap();
    // Deterministic order: A's first on is delivered and discarded by the
    // still-off B before B turns on, so only A's owed answer can pair them.
    wait_for("first on delivered", || {
        a.state()
            .outbox
            .lock()
            .unwrap()
            .check_entry_infos()
            .values()
            .any(|info| info.state == DeliveryState::Delivered)
    })
    .await;
    for _ in 0..5 {
        b.pass().await;
    }
    // A's on went out and will expire unanswered; the retry waits a day.
    let retry_day = day_string(a.state().direct_wall_ms() + DAY_MS, 0);
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        let pair = inner.stored.pairs.get_mut(&b.id).unwrap();
        pair.on_retry_day = Some(retry_day);
        pair.on_retry_count = 1;
        a.state()
            .direct
            .save_locked(&a.state().identity, &mut inner);
    }
    // B turns on later the same day; A owes B an answer now, not tomorrow (N6).
    b.node().direct_set(true).await.unwrap();
    wait_passing("paired despite retry wait", &[&a, &b], || {
        a.direct_taking(b.id) && b.direct_taking(a.id)
    })
    .await;
    // Turning off and on clears a retry wait too.
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        let pair = inner.stored.pairs.get_mut(&b.id).unwrap();
        pair.we_on = false;
        pair.peer_on = false;
        pair.need_on = false;
        pair.pending_on = None;
        pair.on_retry_day = Some(day_string(a.state().direct_wall_ms() + DAY_MS, 0));
        pair.on_retry_count = 2;
        a.state()
            .direct
            .save_locked(&a.state().identity, &mut inner);
    }
    let sent_before = a.direct_sent(b.id, "direct_on");
    a.node().direct_set(false).await.unwrap();
    a.node().direct_set(true).await.unwrap();
    wait_passing("on sent again same day", &[&a, &b], || {
        a.direct_sent(b.id, "direct_on") > sent_before
    })
    .await;
}

#[tokio::test]
async fn off_sends_are_limited_like_ons() {
    // A is pinned with B, C, D, E; only A-B pair for delivery.
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    let mut c = TestNode::new("C");
    let mut d = TestNode::new("D");
    let mut e = TestNode::new("E");
    e.start(&[(a.key, a.addr)]).await;
    d.start(&[(a.key, a.addr), (e.key, e.addr)]).await;
    c.start(&[(a.key, a.addr), (d.key, d.addr)]).await;
    b.start(&[(a.key, a.addr), (c.key, c.addr)]).await;
    a.start(&[
        (b.key, b.addr),
        (c.key, c.addr),
        (d.key, d.addr),
        (e.key, e.addr),
    ])
    .await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let a_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let recipients = [b.id, c.id, d.id, e.id];
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        inner.stored.on = false;
        inner.stored.off_sends = recipients
            .iter()
            .map(|to| DirectOffSend {
                to: *to,
                tester: a_tester.clone(),
            })
            .collect();
        a.state()
            .direct
            .save_locked(&a.state().identity, &mut inner);
    }
    // One pass only: the limit bounds waiting rows per pass, like the ons;
    // later passes legitimately send more as rows clear.
    a.state().direct_pass().await;
    let queued: usize = recipients
        .iter()
        .map(|id| a.direct_sent(*id, "direct_off"))
        .sum();
    assert!(
        queued <= 3,
        "off sends queue at most 3 waiting like ons (N7), queued {queued}"
    );
    let remaining = a
        .state()
        .direct
        .inner
        .lock()
        .unwrap()
        .stored
        .off_sends
        .len();
    assert!(remaining >= 1, "the rest stay saved for later passes (N7)");
}

#[tokio::test]
async fn panicking_public_key_is_an_error_not_a_crash() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.set_public_panic(true);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    // Ask side: the panic is caught and the run ends as error (N8).
    a.node().direct_test_now().await;
    wait_passing("ask error row", &[&a, &b], || a.results() == ["error"]).await;
    assert!(
        !a.node().direct_status()["error_disabled"]
            .as_bool()
            .unwrap()
    );
    // Answer side: ready-key panic ends that run as error too.
    fa.set_public_panic(false);
    fb.set_public_panic(true);
    a.set_clocks(base + 181_000, 181_000);
    b.set_clocks(base + 181_000, 181_000);
    a.node().direct_test_now().await;
    wait_passing("answer error row", &[&a, &b], || {
        b.results().len() == 1 && b.results()[0] == "error"
    })
    .await;
}

#[tokio::test]
async fn off_send_to_blocked_contact_is_dropped() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let a_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        inner.stored.on = false;
        inner.stored.off_sends = vec![DirectOffSend {
            to: b.id,
            tester: a_tester,
        }];
        a.state()
            .direct
            .save_locked(&a.state().identity, &mut inner);
    }
    let reply = a
        .node()
        .request(crate::Request::ContactBlock { contact: b.id })
        .await;
    assert!(reply.ok, "block reply not ok");
    for _ in 0..5 {
        a.pass().await;
    }
    sleep(Duration::from_millis(200)).await;
    for _ in 0..3 {
        a.pass().await;
    }
    let remaining = a
        .state()
        .direct
        .inner
        .lock()
        .unwrap()
        .stored
        .off_sends
        .len();
    assert_eq!(
        remaining, 0,
        "an off to a blocked contact is dropped, not retried"
    );
    assert_eq!(a.direct_sent(b.id, "direct_off"), 0);
}

#[tokio::test]
async fn spoofed_tester_in_ask_does_not_reach_row() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let real_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let wall = b.state().direct_wall_ms();
    // B puts its own number in A's ask: a well-formed tester, but the wrong one.
    let spoof = b.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let text = direct_wire_text(DirectWireMsg {
        kind: "direct_ask".into(),
        tester: Some(spoof),
        answer: None,
        run: Some(fresh_run(177)),
        at_ms: Some(wall),
        key: Some(fresh_key(177)),
        by: Some("button".into()),
        reason: None,
        pad: None,
    });
    b.state().direct_handle(a.id, &text);
    wait_passing("spoofed ask answered", &[&a, &b], || {
        b.results() == ["direct"]
    })
    .await;
    assert_eq!(
        b.direct_rows()[0]["peer_tester"],
        json!(real_tester),
        "the paired tester number wins over the one in the ask"
    );
}

#[tokio::test]
async fn answer_owed_while_own_on_in_flight_is_sent_after_it_resolves() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, false, false).await;
    let night = a.clock_base(10_800);
    a.set_clocks(night, 0);
    b.set_clocks(night, 0);
    a.node().direct_set(true).await.unwrap();
    assert_eq!(a.direct_sent(b.id, "direct_on"), 1, "our on is in flight");
    // B's non-answer on arrives while ours is still pending.
    let b_tester = b.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let text = direct_wire_text(DirectWireMsg {
        kind: "direct_on".into(),
        tester: Some(b_tester),
        answer: Some(false),
        run: None,
        at_ms: None,
        key: None,
        by: None,
        reason: None,
        pad: None,
    });
    a.state().direct_handle(b.id, &text);
    wait_passing("owed answer sent", &[&a, &b], || {
        a.direct_sent(b.id, "direct_on") >= 2
    })
    .await;
}

#[tokio::test]
async fn direct_on_row_survives_check_passes() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, false, false).await;
    // Hold the direct pass lock across queueing so no direct pass can resolve the
    // pending record before its ids are captured (the old precondition raced the
    // manual/background direct passes and lost at 4 threads).
    let state = a.state();
    let _hold = state.direct.pass_lock.lock().await;
    state.direct_set_inner(true, false).await.unwrap();
    let pending_ids = state.direct.pending_on_ids();
    assert!(!pending_ids.is_empty(), "our direct_on is still pending");
    // `_hold` stays held to the end of the test: no direct pass can clear the
    // pending record while the check passes below must keep its row (M1).
    // Wait until those rows are actually delivered (B, direct off, discards them),
    // so only the keep-list can save them from the check pass forget (M1).
    wait_for("on delivered", || {
        let infos = a.state().outbox.lock().unwrap().check_entry_infos();
        pending_ids.iter().all(|id| {
            infos
                .get(id)
                .is_some_and(|info| info.state == DeliveryState::Delivered)
        })
    })
    .await;
    // Only check passes now (no direct pass to clear the pending record).
    for _ in 0..3 {
        a.state().check_pass().await;
    }
    let infos = a.state().outbox.lock().unwrap().check_entry_infos();
    for id in &pending_ids {
        assert!(
            infos.contains_key(id),
            "delivered direct_on row kept by check pass (M1)"
        );
    }
}

#[tokio::test]
async fn direct_on_not_blocked_by_waiting_check_rows() {
    // M3: direct pacing counts only waiting direct rows. Three delivery-check
    // first notes wait (dead contacts) while the direct_on to the live peer
    // must still queue at once.
    let mut a = TestNode::new("a");
    let mut b = TestNode::new("b");
    let dead: Vec<(PublicKey, NodeId)> = (0..3)
        .map(|_| {
            let identity = Identity::generate().unwrap();
            (identity.public_key(), identity.id())
        })
        .collect();
    let mut a_contacts: Vec<(PublicKey, std::net::SocketAddr)> =
        dead.iter().map(|(key, _)| (*key, b.addr)).collect();
    a_contacts.push((b.key, b.addr));
    a.start(&a_contacts).await;
    b.start(&[(a.key, a.addr)]).await;
    a.set_on(true).await;
    b.set_on(true).await;
    wait_passing("delivery pairing", &[&a, &b], || {
        a.check_taking(b.id)
            && b.check_taking(a.id)
            && dead
                .iter()
                .filter(|(_, id)| {
                    a.node().check_status()["people"]
                        .as_array()
                        .is_some_and(|rows| {
                            rows.iter().any(|row| {
                                row["id"] == json!(id) && row["state"] == "waiting_delivery"
                            })
                        })
                })
                .count()
                == 3
    })
    .await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    a.set_runner(fa);
    b.set_runner(fb);
    a.set_facts(wifi_facts());
    b.set_facts(wifi_facts());
    let night = a.clock_base(10_800);
    a.set_clocks(night, 0);
    b.set_clocks(night, 0);
    a.node().direct_set(true).await.unwrap();
    wait_passing(
        "direct_on queued past waiting check rows",
        &[&a, &b],
        || a.direct_sent(b.id, "direct_on") == 1,
    )
    .await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn off_with_damaged_store_deletes_file_and_stays_off() {
    let (mut a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let direct_path = storage::state_path(&a.dir.join("control.sock"), ".check/direct").unwrap();
    assert!(direct_path.exists());
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        inner.damaged = true;
    }
    a.node().direct_set(false).await.unwrap();
    assert!(
        !direct_path.exists(),
        "damaged store file removed on off (H5)"
    );
    a.stop().await;
    a.start(&[(b.key, b.addr)]).await;
    a.set_runner(fa.clone());
    a.set_facts(wifi_facts());
    assert_eq!(a.node().direct_status()["on"], json!(false));
}

#[tokio::test]
async fn crash_between_saves_daily_report_keeps_rows_unreported() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("one run", &[&a, &b], || a.results() == ["direct"]).await;
    // A daily report comes due tomorrow (check clock); the check save fails
    // after its rename, in the crash window between the two stores (M8).
    let tomorrow = a.clock_base(50_000) + DAY_MS;
    let day = day_string(tomorrow, 0);
    a.state().check.set_now(local_ms(&day, 40_000, 0).unwrap());
    let check_path = storage::state_path(&a.dir.join("control.sock"), ".check/state.json").unwrap();
    storage::fail_after_rename::arm(&check_path);
    a.state().check_pass().await;
    storage::fail_after_rename::disarm(&check_path);
    let identity = storage::load_identity(&a.identity_path).unwrap();
    let reopened = DirectState::open(&a.dir.join("control.sock"), a.id, &identity);
    let inner = reopened.inner.lock().unwrap();
    assert_eq!(inner.stored.rows.len(), 1);
    assert!(
        !inner.stored.rows[0].reported,
        "daily report crash keeps the direct row unreported (M8)"
    );
}

#[tokio::test]
async fn old_rows_prune_while_off_through_check_loop_wake() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_passing("one run", &[&a, &b], || a.results() == ["direct"]).await;
    a.node().direct_set(false).await.unwrap();
    // The old row appears while already off (it aged there over days): no
    // switch change follows to wake a pass.
    let old_at = a.state().direct_wall_ms() - 8 * DAY_MS;
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        let mut row = inner.stored.rows[0].clone();
        row.at_ms = old_at;
        row.run = fresh_run(202);
        inner.stored.rows.push(row);
    }
    // Only the check loop's wake decides passes now: no manual pass calls.
    for _ in 0..50 {
        if a.state().direct_needs_pass() {
            a.state().direct_pass().await;
        } else {
            break;
        }
    }
    assert_eq!(
        a.direct_rows().len(),
        1,
        "old rows prune while off through the real wake"
    );
}

#[tokio::test]
async fn timer_after_sleep_is_slept_not_error() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("dial measuring", || fa.counts().1 == 1).await;
    // The dial timer fires only because the phone slept: wall +10 min, mono +81 s.
    a.set_clocks(base + 600_000, 81_000);
    a.pass().await;
    assert_eq!(
        a.results(),
        ["slept"],
        "a timer after sleep is slept, not error (M7)"
    );
    gate.store(true, Ordering::Relaxed);
}

// --- round 5 (re-check of c08775cd): R1, R2 ------------------------------------

#[tokio::test]
async fn sleep_during_hold_does_not_hide_a_failure() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.set_dial(measured(DirectVerdict::Relay, Some(DirectVerdict::Relay)));
    fb.set_answer(
        measured(DirectVerdict::Relay, Some(DirectVerdict::Relay)),
        true,
    );
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    // The relay outcome is seen and held; only then does the phone suspend.
    for _ in 0..100 {
        a.pass().await;
        if a.direct_pending() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(a.direct_pending(), "result stamped and held");
    // Suspended during the hold: wall +10 min, monotonic +4 s (past the hold).
    a.set_clocks(base + 600_000, 4_000);
    for _ in 0..20 {
        a.pass().await;
        if !a.results().is_empty() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        a.results(),
        ["relay"],
        "sleep during the hold must not turn a failure into slept (R1)"
    );
}

#[tokio::test]
async fn off_send_without_tester_number_still_goes_out() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        inner.stored.on = false;
        inner.stored.off_sends = vec![DirectOffSend {
            to: b.id,
            tester: String::new(),
        }];
        a.state()
            .direct
            .save_locked(&a.state().identity, &mut inner);
    }
    for _ in 0..50 {
        a.pass().await;
        b.pass().await;
        let seen = {
            let inner = b.state().direct.inner.lock().unwrap();
            inner
                .stored
                .pairs
                .get(&a.id)
                .is_some_and(|pair| pair.peer_off)
        };
        if seen {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    let seen = {
        let inner = b.state().direct.inner.lock().unwrap();
        inner
            .stored
            .pairs
            .get(&a.id)
            .is_some_and(|pair| pair.peer_off)
    };
    assert!(
        seen,
        "an off without our number is sent, not kept for ever (R2)"
    );
    let remaining = a
        .state()
        .direct
        .inner
        .lock()
        .unwrap()
        .stored
        .off_sends
        .len();
    assert_eq!(remaining, 0, "the saved entry leaves after sending (R2)");
}

#[tokio::test]
async fn passes_while_delivery_off_retry_saved_offs() {
    // N4 main case: the delivery check is off and stays off; every pass runs
    // the stop again, and the saved off must survive until it goes out.
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let a_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    a.set_on(false).await;
    // Reset B so the retry is the only thing that can tell it (again).
    b.node().direct_set(false).await.unwrap();
    b.node().direct_set(true).await.unwrap();
    for _ in 0..5 {
        a.pass().await;
        b.pass().await;
    }
    {
        let mut inner = a.state().direct.inner.lock().unwrap();
        assert!(!inner.stored.on, "the stop already turned the trial off");
        inner.stored.off_sends = vec![DirectOffSend {
            to: b.id,
            tester: a_tester,
        }];
        a.state()
            .direct
            .save_locked(&a.state().identity, &mut inner);
    }
    wait_passing("off retried while delivery off", &[&a, &b], || {
        let inner = b.state().direct.inner.lock().unwrap();
        inner
            .stored
            .pairs
            .get(&a.id)
            .is_some_and(|pair| pair.peer_off)
    })
    .await;
    let remaining = a
        .state()
        .direct
        .inner
        .lock()
        .unwrap()
        .stored
        .off_sends
        .len();
    assert_eq!(remaining, 0, "the retried off left the saved list");
}

#[tokio::test]
async fn block_during_hold_settles_stopped() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.set_dial(DirectRunnerOutcome::DialFailed);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    for _ in 0..100 {
        a.pass().await;
        b.pass().await;
        if a.direct_pending() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(a.direct_pending(), "failure held");
    let reply = a
        .node()
        .request(crate::Request::ContactBlock { contact: b.id })
        .await;
    assert!(reply.ok, "block reply not ok");
    a.pass().await;
    assert_eq!(
        a.results(),
        ["stopped"],
        "blocking during the hold wins over the held failure"
    );
    assert!(!a.direct_pending());
}

#[tokio::test]
async fn off_during_hold_then_on_again_has_no_stray_row() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.set_dial(DirectRunnerOutcome::DialFailed);
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    for _ in 0..100 {
        a.pass().await;
        b.pass().await;
        if a.direct_pending() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(a.direct_pending(), "failure held");
    a.node().direct_set(false).await.unwrap();
    assert_eq!(a.results(), ["stopped"], "off during the hold wins");
    fa.set_dial(measured(DirectVerdict::Direct, Some(DirectVerdict::Direct)));
    fb.set_answer(
        measured(DirectVerdict::Direct, Some(DirectVerdict::Direct)),
        true,
    );
    a.set_clocks(base + 181_000, 181_000);
    b.set_clocks(base + 181_000, 181_000);
    a.node().direct_set(true).await.unwrap();
    wait_passing("re-paired", &[&a, &b], || {
        a.direct_taking(b.id) && b.direct_taking(a.id)
    })
    .await;
    a.node().direct_test_now().await;
    wait_passing("clean run after off", &[&a, &b], || {
        a.results() == ["stopped", "direct"]
    })
    .await;
}

#[tokio::test]
async fn shutdown_stops_runner_and_stop_all_is_idempotent() {
    let (mut a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let gate = Arc::new(AtomicBool::new(false));
    fa.set_dial_gate(gate.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    a.node().direct_test_now().await;
    wait_for("dial running", || fa.counts().1 == 1).await;
    a.state().direct_stop_all();
    assert!(
        a.state().direct.runtime.lock().unwrap().active.is_none(),
        "first stop_all clears the run"
    );
    // The second stop_all (after the node task ends) is a harmless no-op.
    a.state().direct_stop_all();
    assert!(a.state().direct.runtime.lock().unwrap().active.is_none());
    gate.store(true, Ordering::Relaxed);
    let stops = fa.counts().2;
    a.stop().await;
    assert!(
        fa.counts().2 >= stops && stops >= 1,
        "shutdown stopped the runner"
    );
}

#[tokio::test]
async fn wake_after_runner_panic_stamps_without_manual_pass() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    fa.state.lock().unwrap().panic_dial = true;
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    a.set_clocks(base, 0);
    b.set_clocks(base, 0);
    a.node().direct_test_now().await;
    wait_for("dial started", || fa.counts().1 == 1).await;
    // The dial panics; the drop-guard wake must run a pass by itself (no
    // manual pass, well inside the 5 s check loop) and stamp the held error.
    let stamped = timeout(Duration::from_secs(2), async {
        while !a.direct_pending() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        stamped.is_ok(),
        "panic wake stamped the held error promptly"
    );
    a.set_clocks(base + 4_000, 4_000);
    a.pass().await;
    assert_eq!(a.results(), ["error"]);
}

// --- step 4: what the page reads ------------------------------------------------------------------

#[tokio::test]
async fn status_shows_the_running_step_then_the_last_run() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    let ready_gate = Arc::new(AtomicBool::new(false));
    let dial_gate = Arc::new(AtomicBool::new(false));
    fb.set_answer_gate_before_signal(ready_gate.clone());
    fa.set_dial_gate(dial_gate.clone());
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let idle = a.node().direct_status();
    assert_eq!(idle["run"], Value::Null);
    assert_eq!(idle["next"], json!([]));
    assert_eq!(idle["summary"], Value::Null);
    a.node().direct_test_now().await;
    let asking = a.node().direct_status();
    assert_eq!(asking["run"]["peer"], json!(b.id));
    assert_eq!(asking["run"]["role"], json!("ask"));
    assert_eq!(asking["run"]["stage"], json!("asking"));
    assert!(asking["run"]["stage_since_ms"].as_u64().unwrap() > 0);
    wait_passing("answerer accepted", &[&a, &b], || fb.counts().0 == 1).await;
    let getting_ready = b.node().direct_status();
    assert_eq!(getting_ready["run"]["role"], json!("answer"));
    assert_eq!(getting_ready["run"]["stage"], json!("asking"));
    ready_gate.store(true, Ordering::Relaxed);
    wait_passing("dialling", &[&a, &b], || fa.counts().1 == 1).await;
    let connecting = a.node().direct_status();
    assert_eq!(connecting["run"]["stage"], json!("connecting"));
    assert!(connecting["run"]["ready_ms"].is_u64(), "{connecting}");
    // The other phone's runner counts from when it accepted; the step from when it began.
    let began = connecting["run"]["stage_since_ms"].as_u64().unwrap();
    fa.state.lock().unwrap().progress = Some(DirectProgress {
        stage: DirectStage::Connecting,
        for_ms: 100_000,
        connect_ms: None,
    });
    assert_eq!(
        a.node().direct_status()["run"]["stage_since_ms"].as_u64(),
        Some(began)
    );
    fa.state.lock().unwrap().progress = Some(DirectProgress {
        stage: DirectStage::Trying,
        for_ms: 2_000,
        connect_ms: Some(600),
    });
    let trying = a.node().direct_status();
    assert_eq!(trying["run"]["stage"], json!("trying"));
    assert_eq!(trying["run"]["connect_ms"], json!(600));
    fa.state.lock().unwrap().progress = Some(DirectProgress {
        stage: DirectStage::DirectNow,
        for_ms: 9_000,
        connect_ms: Some(600),
    });
    assert_eq!(
        a.node().direct_status()["run"]["stage"],
        json!("direct_now")
    );
    dial_gate.store(true, Ordering::Relaxed);
    wait_passing("done", &[&a, &b], || a.results() == ["direct"]).await;
    let done = a.node().direct_status();
    assert_eq!(done["run"], Value::Null);
    let last = &done["last"];
    assert_eq!(last["result"], json!("direct"));
    assert_eq!(last["peer"], json!(b.id));
    assert_eq!(last["role"], json!("ask"));
    assert_eq!(last["connect_ms"], json!(120));
    assert_eq!(last["direct_ms"], json!(340));
    assert_eq!(last["rtt_relay_ms"], json!(90));
    assert_eq!(last["rtt_direct_ms"], json!(30));
    assert_eq!(last["dropped_back"], json!(false));
    assert!(last["ready_ms"].is_u64(), "{last}");
    assert!(last["at_ms"].as_u64().unwrap() > 0);
    let summary = &done["summary"];
    assert_eq!(summary["total"], json!(1));
    assert_eq!(summary["direct"], json!(1));
    assert_eq!(summary["direct_median_ms"], json!(340));
    let text = done.to_string();
    for key in fa.captured_keys().into_iter().chain(fb.captured_keys()) {
        assert!(!text.contains(&key), "status leaked a run key");
    }
    assert!(!text.contains("127.0.0.1"));
}

#[test]
fn summary_counts_the_newest_day_only() {
    let row = |day: &str, result: DirectResult, direct_ms: Option<u64>| DirectRow {
        peer: Identity::generate().unwrap().id(),
        peer_tester: String::new(),
        run: fresh_run(1),
        role: DirectRole::Ask,
        by: DirectBy::Button,
        day: day.to_owned(),
        at_ms: 1,
        net: DirectNetKind::Wifi,
        metered: false,
        operator: None,
        v4: true,
        v6: false,
        result,
        connect_ms: None,
        direct_ms,
        path: None,
        same_lan: false,
        rtt_relay_ms: None,
        rtt_direct_ms: None,
        dropped_back: false,
        verdicts: None,
        reported: false,
    };
    assert_eq!(direct_summary(&[], 0, 0), Value::Null);
    let rows = [
        row("2026-12-25", DirectResult::Direct, Some(9)),
        row("2026-12-26", DirectResult::Direct, Some(3_000)),
        row("2026-12-26", DirectResult::Direct, Some(1_000)),
        row("2026-12-26", DirectResult::Relay, None),
        row("2026-12-26", DirectResult::NoAnswer, None),
        row("2026-12-26", DirectResult::Slept, None),
        row("2026-12-26", DirectResult::Unconfirmed, None),
    ];
    assert_eq!(
        direct_summary(&rows, 1_798_374_000_000, 0),
        json!({
            "day": "2026-12-26", "age_days": 1, "total": 6, "direct": 2, "direct_median_ms": 2000,
            "relay": 1, "failed": 1, "not_counted": 2, "no_answer": 1,
        })
    );
}

/// "Test now" contacts that wait for a usable network are dropped after five minutes.
#[tokio::test]
async fn a_waiting_queue_is_dropped_after_five_minutes() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(50_000);
    let roaming = DirectNetworkFacts {
        roaming: true,
        ..wifi_facts()
    };
    // A contact that would be tested as soon as the network is back.
    let queue = || {
        let mut runtime = a.node().state.direct.runtime.lock().unwrap();
        runtime.test_now_queue.push_back(b.id);
    };
    let waiting = || a.node().direct_status()["next"].as_array().unwrap().len();
    a.set_clocks(base, 0);
    a.set_facts(roaming);
    queue();
    a.pass().await;
    a.set_clocks(base + 299_000, 299_000);
    a.pass().await;
    assert_eq!(waiting(), 1, "still waiting before five minutes");
    // Also when the first pass after the wait already has a network again.
    a.set_facts(wifi_facts());
    a.set_clocks(base + 301_000, 301_000);
    a.pass().await;
    assert_eq!(waiting(), 0);
    assert_eq!(a.node().direct_status()["run"], Value::Null);
}

/// What the report holds for one direct run. A new field needs a new text for the
/// owner first: the question and both privacy pages name what is sent.
#[test]
fn every_sent_field_has_been_named() {
    let row = DirectRow {
        peer: Identity::generate().unwrap().id(),
        peer_tester: "Q8MZ41TA".to_owned(),
        run: fresh_run(1),
        role: DirectRole::Ask,
        by: DirectBy::Button,
        day: "2026-12-25".to_owned(),
        at_ms: 1,
        net: DirectNetKind::Wifi,
        metered: true,
        operator: Some(DirectOperator::Other),
        v4: true,
        v6: true,
        result: DirectResult::Direct,
        connect_ms: Some(1),
        direct_ms: Some(1),
        path: Some(DirectPath::V4),
        same_lan: true,
        rtt_relay_ms: Some(1),
        rtt_direct_ms: Some(1),
        dropped_back: true,
        verdicts: Some(DirectVerdicts::Both),
        reported: false,
    };
    let value = report_value(&row, 0);
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "at",
            "by",
            "connect_ms",
            "day",
            "direct_ms",
            "dropped_back",
            "metered",
            "net",
            "operator",
            "path",
            "peer",
            "result",
            "role",
            "rtt_direct_ms",
            "rtt_relay_ms",
            "run",
            "same_lan",
            "v4",
            "v6",
            "verdicts",
        ]
    );
}

/// A phone that slept with contacts queued does not test them when it wakes hours later,
/// and a press then starts afresh.
#[tokio::test]
async fn a_queue_from_before_a_long_sleep_is_dropped() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let base = a.clock_base(10_800);
    let later = base + 3 * 3_600_000;
    let waiting = || a.node().direct_status()["next"].as_array().unwrap().len();
    let queue_and_see = || {
        a.set_clocks(base, 0);
        let mut runtime = a.node().state.direct.runtime.lock().unwrap();
        runtime.test_now_queue.push_back(b.id);
        drop(runtime);
        // The last pass before the sleep, with a usable network.
        a.node().state.direct_drop_waiting_queue(base);
        assert_eq!(waiting(), 1);
        a.set_clocks(later, 3 * 3_600_000);
    };
    queue_and_see();
    a.pass().await;
    assert_eq!(waiting(), 0);
    assert_eq!(a.node().direct_status()["run"], Value::Null);
    queue_and_see();
    assert_eq!(
        a.node().direct_test_now().await["outcome"],
        json!("started")
    );
}

/// The schedule follows the time zone the app renews (E-101).
#[tokio::test]
async fn windows_follow_a_renewed_time_zone() {
    let (a, b) = pair_nodes().await;
    let fa = FakeRunner::new();
    let fb = FakeRunner::new();
    paired_direct(&a, &b, &fa, &fb, true, true).await;
    let tester = |node: &TestNode| {
        node.node().check_status()["tester"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (asker, other, peer) = if tester(&a) < tester(&b) {
        (&a, &b, b.id)
    } else {
        (&b, &a, a.id)
    };
    // 03:00 UTC: night where the switch was turned on.
    let night = asker.clock_base(10_800);
    asker.set_clocks(night, 0);
    other.set_clocks(night, 0);
    for _ in 0..3 {
        asker.pass().await;
    }
    assert_eq!(asker.direct_sent(peer, "direct_ask"), 0);
    // The phone moves east, where it is the last second of the morning window.
    asker
        .node()
        .check_renew_device(crate::node::check::DeviceValues {
            utc_offset_secs: 32_399,
            phone_model: None,
            android_version: None,
            app_version: None,
        })
        .await;
    wait_passing("a run in the new zone's window", &[&a, &b], || {
        asker.direct_sent(peer, "direct_ask") == 1
    })
    .await;
}
