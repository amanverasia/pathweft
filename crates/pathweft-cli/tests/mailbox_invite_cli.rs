use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::{BufRead, BufReader},
    net::{SocketAddr, TcpListener},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, LazyLock, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = PathBuf::from(format!(
            "/tmp/pw-{tag}-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ));
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct NodeProcess {
    child: Option<Child>,
    logs: Arc<Mutex<Vec<String>>>,
}

impl NodeProcess {
    fn spawn(bin: &str, config_path: &Path) -> Self {
        let mut child = Command::new(bin)
            .args(["node", "--config", config_path.to_str().unwrap()])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let logs = Arc::new(Mutex::new(Vec::new()));
        let stdout_logs = logs.clone();
        let stdout = child.stdout.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                stdout_logs.lock().unwrap().push(line);
            }
        });
        Self {
            child: Some(child),
            logs,
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn joined_logs(&self) -> String {
        self.logs.lock().unwrap().join("\n")
    }
}

impl Drop for NodeProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Ports below the kernel's ephemeral range, so a node's own outgoing connections cannot take
/// a port before the node binds it, and above the range `pathweft-node`'s test helper uses.
const PORT_FIRST: u16 = 31000;
const PORT_LAST: u16 = 32767;

#[derive(Default)]
struct PortPool {
    ports: HashSet<u16>,
    calls: u64,
    /// Per-port lock files held for this process's lifetime, so another test process cannot
    /// pick a port this one released between the bind probe and the node's own bind.
    locks: Vec<fs::File>,
}

static PORTS: LazyLock<Mutex<PortPool>> = LazyLock::new(|| Mutex::new(PortPool::default()));

fn try_lock_port(port: u16) -> Option<fs::File> {
    let dir = std::env::temp_dir().join("pw-cli-test-port-locks");
    fs::create_dir_all(&dir).ok()?;
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join(format!("{port}.lock")))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

fn free_loopback_addr() -> SocketAddr {
    let mut pool = PORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let seed = nanos ^ u64::from(std::process::id()) << 32 ^ pool.calls;
    pool.calls = pool.calls.wrapping_add(1);
    let range = usize::from(PORT_LAST - PORT_FIRST + 1);
    let start = (seed % range as u64) as u16;
    for step in 0..range {
        let port = PORT_FIRST + ((usize::from(start) + step) % range) as u16;
        if pool.ports.contains(&port) {
            continue;
        }
        let Some(lock) = try_lock_port(port) else {
            continue;
        };
        if TcpListener::bind(("127.0.0.1", port)).is_err() {
            continue;
        }
        pool.ports.insert(port);
        pool.locks.push(lock);
        return SocketAddr::from(([127, 0, 0, 1], port));
    }
    panic!("no free loopback port in {PORT_FIRST}..={PORT_LAST}");
}

fn run_cli(bin: &str, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(bin).args(args).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run_json(bin: &str, args: &[&str]) -> Value {
    let (ok, stdout, stderr) = run_cli(bin, args);
    assert!(ok, "cli {:?} failed: {stderr}\nstdout: {stdout}", args);
    serde_json::from_str(stdout.trim()).unwrap_or_else(|err| {
        panic!("invalid JSON from {:?}: {err}\nstdout: {stdout}", args);
    })
}

fn wait_for_ready(bin: &str, socket: &Path) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let (ok, stdout, _) = run_cli(bin, &["status", "--socket", socket.to_str().unwrap()]);
        if ok {
            return serde_json::from_str(stdout.trim()).unwrap();
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("node at {} did not become ready", socket.display());
}

fn create_identity(bin: &str, path: &Path) -> Value {
    run_json(bin, &["identity", "new", "--out", path.to_str().unwrap()])
}

#[test]
fn mailbox_invite_end_to_end_cli_lifecycle() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("inv-cli");

    let relay_id_path = dir.0.join("relay.key");
    let sender_id_path = dir.0.join("sender.key");
    let recip_id_path = dir.0.join("recip.key");
    let third_id_path = dir.0.join("third.key");
    let relay_pub = create_identity(bin, &relay_id_path);
    let sender_pub = create_identity(bin, &sender_id_path);
    let recip_pub = create_identity(bin, &recip_id_path);
    create_identity(bin, &third_id_path);

    let relay_addr = free_loopback_addr();
    let sender_addr = free_loopback_addr();
    let recip_addr = free_loopback_addr();
    let third_addr = free_loopback_addr();

    let relay_sock = dir.0.join("r.sock");
    let sender_sock = dir.0.join("s.sock");
    let recip_sock = dir.0.join("p.sock");
    let third_sock = dir.0.join("t.sock");

    let relay_cfg = dir.0.join("relay.json");
    let sender_cfg = dir.0.join("sender.json");
    let recip_cfg = dir.0.join("recip.json");
    let third_cfg = dir.0.join("third.json");

    fs::write(
        &relay_cfg,
        serde_json::to_vec(&json!({
            "name": "relay",
            "identity": relay_id_path,
            "control_socket": relay_sock, "forward_secrecy": false,
            "listen": relay_addr,
            "mailbox": { "max_wait_ms": 60_000, "trusted_wall_clock": true }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &sender_cfg,
        serde_json::to_vec(&json!({
            "name": "sender",
            "identity": sender_id_path,
            "control_socket": sender_sock, "forward_secrecy": false,
            "listen": sender_addr,
            "contacts": [recip_pub["public_key"].as_str().unwrap()]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &recip_cfg,
        serde_json::to_vec(&json!({
            "name": "recip",
            "identity": recip_id_path,
            "control_socket": recip_sock, "forward_secrecy": false,
            "listen": recip_addr,
            "contacts": [sender_pub["public_key"].as_str().unwrap()],
            "routes": [{
                "destination": sender_pub["id"].as_str().unwrap(),
                "via": sender_addr
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &third_cfg,
        serde_json::to_vec(&json!({
            "name": "third",
            "identity": third_id_path,
            "control_socket": third_sock, "forward_secrecy": false,
            "listen": third_addr,
        }))
        .unwrap(),
    )
    .unwrap();

    let relay_proc = NodeProcess::spawn(bin, &relay_cfg);
    let _sender_proc = NodeProcess::spawn(bin, &sender_cfg);
    let mut recip_proc = NodeProcess::spawn(bin, &recip_cfg);
    let _third_proc = NodeProcess::spawn(bin, &third_cfg);

    wait_for_ready(bin, &relay_sock);
    wait_for_ready(bin, &sender_sock);
    wait_for_ready(bin, &recip_sock);
    wait_for_ready(bin, &third_sock);

    // 1. Create invite with default terminal QR + JSON line.
    let relay_addr_str = relay_addr.to_string();
    let (ok, out, err) = run_cli(
        bin,
        &[
            "mailbox",
            "invite",
            "new",
            "--socket",
            relay_sock.to_str().unwrap(),
            "--address",
            &relay_addr_str,
            "--note",
            "friend_phone",
        ],
    );
    assert!(ok, "invite new failed: {err}");
    assert!(
        out.contains('\u{2588}') || out.contains('▀') || out.contains('▄'),
        "expected terminal QR block output, got:\n{out}"
    );
    let last_line = out.lines().rfind(|l| !l.trim().is_empty()).unwrap();
    let inv1: Value = serde_json::from_str(last_line).unwrap();
    let card1 = inv1["card"].as_str().unwrap();
    let invite_id1 = inv1["id"].as_str().unwrap();
    assert!(card1.starts_with("pathweft:mailbox-invite/1/"));
    assert_eq!(inv1["max_labels"], 16);
    assert_eq!(inv1["no_expiry"], false);
    assert_eq!(inv1["note"], "friend_phone");

    // 2. Verify raw invite secret is never stored or logged anywhere on the relay.
    let raw_secret = card1.split('/').nth(3).unwrap();
    assert_eq!(raw_secret.len(), 32);
    let listed_invites = run_json(
        bin,
        &[
            "mailbox",
            "invite",
            "list",
            "--socket",
            relay_sock.to_str().unwrap(),
        ],
    );
    let listed_str = listed_invites.to_string();
    assert!(!listed_str.contains(raw_secret));
    assert_eq!(listed_invites["invites"][0]["id"], invite_id1);
    assert_eq!(listed_invites["invites"][0]["note"], "friend_phone");
    let mailbox_file = fs::read_to_string(dir.0.join("r.sock.mailbox.json")).unwrap();
    assert!(!mailbox_file.contains(raw_secret));
    assert!(!mailbox_file.contains(card1));
    assert!(!relay_proc.joined_logs().contains(raw_secret));

    // 3. Recipient redeems invite with one initial label.
    let label1 = Uuid::new_v4().to_string();
    let redeemed = run_json(
        bin,
        &[
            "mailbox",
            "redeem",
            "--socket",
            recip_sock.to_str().unwrap(),
            "--card",
            card1,
            "--label",
            &label1,
        ],
    );
    assert_eq!(redeemed["labels"], json!([label1]));
    assert_eq!(redeemed["max_labels"], 16);
    assert_ne!(redeemed["mailbox_key"], recip_pub["public_key"]);
    assert_ne!(redeemed["mailbox_key"], relay_pub["public_key"]);
    let client_state_path = dir.0.join("p.sock.mailbox-client.json");
    let mode = fs::metadata(&client_state_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    // 4. Re-redeeming the consumed invite fails cleanly from another node.
    let (re_ok, _, re_err) = run_cli(
        bin,
        &[
            "mailbox",
            "redeem",
            "--socket",
            third_sock.to_str().unwrap(),
            "--card",
            card1,
        ],
    );
    assert!(!re_ok);
    assert!(
        re_err.contains("could not be redeemed") || re_err.contains("invite_invalid"),
        "unexpected duplicate redeem error: {re_err}"
    );

    // 5. Add a second label and list reconciled labels.
    let label2 = Uuid::new_v4().to_string();
    let added = run_json(
        bin,
        &[
            "mailbox",
            "label",
            "add",
            "--socket",
            recip_sock.to_str().unwrap(),
            "--label",
            &label2,
        ],
    );
    assert_eq!(added["count"], 2);
    let label_list = run_json(
        bin,
        &[
            "mailbox",
            "label",
            "list",
            "--socket",
            recip_sock.to_str().unwrap(),
        ],
    );
    let mut expected_labels = vec![label1.clone(), label2.clone()];
    expected_labels.sort();
    assert_eq!(label_list["labels"], json!(expected_labels));

    // 6. Stop recipient, queue message offline via relay, restart recipient without static pickup config.
    recip_proc.stop();
    run_json(
        bin,
        &[
            "mailbox",
            "queue",
            "--socket",
            sender_sock.to_str().unwrap(),
            "--to",
            recip_pub["id"].as_str().unwrap(),
            "--message",
            "hello offline invite",
            "--label",
            &label1,
            "--relay-address",
            &relay_addr_str,
            "--relay-key",
            relay_pub["public_key"].as_str().unwrap(),
        ],
    );

    // Wait briefly so sender deposits onto relay before restarting recipient.
    let deposit_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let accounts = run_json(
            bin,
            &[
                "mailbox",
                "accounts",
                "list",
                "--socket",
                relay_sock.to_str().unwrap(),
            ],
        );
        if accounts["accounts"][0]["stored_copies"]
            .as_u64()
            .unwrap_or(0)
            >= 1
        {
            break;
        }
        assert!(
            Instant::now() < deposit_deadline,
            "sender did not deposit copy to relay"
        );
        thread::sleep(Duration::from_millis(50));
    }

    // 7. Restart recipient (loads p.mailbox-client.json automatically!), pick up message & send receipt.
    let mut recip_proc = NodeProcess::spawn(bin, &recip_cfg);
    wait_for_ready(bin, &recip_sock);

    let msg_deadline = Instant::now() + Duration::from_secs(30);
    let message_id = loop {
        let inbox = run_json(
            bin,
            &["inbox", "--socket", recip_sock.to_str().unwrap(), "list"],
        );
        if let Some(first) = inbox["entries"].as_array().and_then(|arr| arr.first()) {
            break first["message_id"].as_str().unwrap().to_string();
        }
        assert!(
            Instant::now() < msg_deadline,
            "recipient did not pick up offline mailbox copy"
        );
        thread::sleep(Duration::from_millis(100));
    };
    let read_msg = run_json(
        bin,
        &[
            "inbox",
            "--socket",
            recip_sock.to_str().unwrap(),
            "read",
            "--message-id",
            &message_id,
        ],
    );
    assert_eq!(read_msg["text"], "hello offline invite");

    let receipt_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let outbox = run_json(
            bin,
            &["outbox", "--socket", sender_sock.to_str().unwrap(), "list"],
        );
        if outbox["entries"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|e| e["state"] == "delivered"))
        {
            break;
        }
        assert!(
            Instant::now() < receipt_deadline,
            "sender did not receive delivery receipt"
        );
        thread::sleep(Duration::from_millis(100));
    }

    // 8. Remove label2 and confirm it is gone from label list.
    run_json(
        bin,
        &[
            "mailbox",
            "label",
            "remove",
            "--socket",
            recip_sock.to_str().unwrap(),
            "--label",
            &label2,
        ],
    );
    let after_remove = run_json(
        bin,
        &[
            "mailbox",
            "label",
            "list",
            "--socket",
            recip_sock.to_str().unwrap(),
        ],
    );
    assert_eq!(after_remove["labels"], json!([label1]));

    // 9. Attempt deposit onto removed label2 (must not be stored), then queue onto label1 while
    // recipient is stopped, confirm only 1 stored copy exists, and revoke account by --invite-id.
    recip_proc.stop();
    let blocked_queue = run_json(
        bin,
        &[
            "mailbox",
            "queue",
            "--socket",
            sender_sock.to_str().unwrap(),
            "--to",
            recip_pub["id"].as_str().unwrap(),
            "--message",
            "should not land on removed label2",
            "--label",
            &label2,
            "--relay-address",
            &relay_addr_str,
            "--relay-key",
            relay_pub["public_key"].as_str().unwrap(),
            "--ttl-seconds",
            "3",
        ],
    );
    let blocked_msg_id = blocked_queue["message_id"].as_str().unwrap().to_string();
    let blocked_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let outbox = run_json(
            bin,
            &["outbox", "--socket", sender_sock.to_str().unwrap(), "list"],
        );
        let rejected = outbox["entries"].as_array().is_some_and(|arr| {
            arr.iter().any(|e| {
                e["message_id"] == blocked_msg_id
                    && (e["mailbox"]["relay_result"] == "rejected"
                        || e["last_error"].as_str().is_some_and(|err| !err.is_empty()))
            })
        });
        if rejected {
            break;
        }
        assert!(
            Instant::now() < blocked_deadline,
            "deposit onto removed label2 did not record rejection in outbox: {outbox}"
        );
        thread::sleep(Duration::from_millis(50));
    }

    run_json(
        bin,
        &[
            "mailbox",
            "queue",
            "--socket",
            sender_sock.to_str().unwrap(),
            "--to",
            recip_pub["id"].as_str().unwrap(),
            "--message",
            "will be purged",
            "--label",
            &label1,
            "--relay-address",
            &relay_addr_str,
            "--relay-key",
            relay_pub["public_key"].as_str().unwrap(),
        ],
    );
    let deposit_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let accounts = run_json(
            bin,
            &[
                "mailbox",
                "accounts",
                "list",
                "--socket",
                relay_sock.to_str().unwrap(),
            ],
        );
        if accounts["accounts"][0]["stored_copies"]
            .as_u64()
            .unwrap_or(0)
            == 1
        {
            assert_eq!(accounts["accounts"][0]["invite_id"], invite_id1);
            assert_eq!(accounts["accounts"][0]["note"], "friend_phone");
            assert_eq!(accounts["accounts"][0]["label_count"], 1);
            break;
        }
        assert!(
            Instant::now() < deposit_deadline,
            "second deposit did not reach relay"
        );
        thread::sleep(Duration::from_millis(50));
    }
    let revoked_acct = run_json(
        bin,
        &[
            "mailbox",
            "accounts",
            "revoke",
            "--socket",
            relay_sock.to_str().unwrap(),
            "--invite-id",
            invite_id1,
        ],
    );
    assert_eq!(revoked_acct["labels_removed"], 1);
    assert_eq!(revoked_acct["records_removed"], 2);

    let recip_proc = NodeProcess::spawn(bin, &recip_cfg);
    wait_for_ready(bin, &recip_sock);
    let (label_ok, _, label_err) = run_cli(
        bin,
        &[
            "mailbox",
            "label",
            "list",
            "--socket",
            recip_sock.to_str().unwrap(),
        ],
    );
    assert!(!label_ok);
    assert!(
        label_err.contains("mailbox_unknown"),
        "unexpected error: {label_err}"
    );
    drop(recip_proc);

    // 10. Test --no-qr JSON-only output plus invite revoke --id and --all.
    let (ok_nq, out_nq, err_nq) = run_cli(
        bin,
        &[
            "mailbox",
            "invite",
            "new",
            "--socket",
            relay_sock.to_str().unwrap(),
            "--no-expiry",
            "--max-labels",
            "4",
            "--no-qr",
        ],
    );
    assert!(ok_nq, "--no-qr invite new failed: {err_nq}");
    assert!(!out_nq.contains('\u{2588}') && !out_nq.contains('▀'));
    let inv2: Value = serde_json::from_str(out_nq.trim()).unwrap();
    assert_eq!(inv2["no_expiry"], true);
    assert_eq!(inv2["max_labels"], 4);

    let inv3 = run_json(
        bin,
        &[
            "mailbox",
            "invite",
            "new",
            "--socket",
            relay_sock.to_str().unwrap(),
            "--no-qr",
        ],
    );
    run_json(
        bin,
        &[
            "mailbox",
            "invite",
            "revoke",
            "--socket",
            relay_sock.to_str().unwrap(),
            "--id",
            inv2["id"].as_str().unwrap(),
        ],
    );
    let left = run_json(
        bin,
        &[
            "mailbox",
            "invite",
            "list",
            "--socket",
            relay_sock.to_str().unwrap(),
        ],
    );
    assert_eq!(left["invites"].as_array().unwrap().len(), 1);
    assert_eq!(left["invites"][0]["id"], inv3["id"]);

    let rev_all = run_json(
        bin,
        &[
            "mailbox",
            "invite",
            "revoke",
            "--socket",
            relay_sock.to_str().unwrap(),
            "--all",
        ],
    );
    assert_eq!(rev_all["revoked"], 1);
    let empty = run_json(
        bin,
        &[
            "mailbox",
            "invite",
            "list",
            "--socket",
            relay_sock.to_str().unwrap(),
        ],
    );
    assert!(empty["invites"].as_array().unwrap().is_empty());
}

/// A new single-use invite on the relay, returned as its card.
fn new_invite(bin: &str, relay_sock: &Path, relay_addr: SocketAddr) -> String {
    let (ok, out, err) = run_cli(
        bin,
        &[
            "mailbox",
            "invite",
            "new",
            "--socket",
            relay_sock.to_str().unwrap(),
            "--address",
            &relay_addr.to_string(),
            "--no-qr",
        ],
    );
    assert!(ok, "invite new failed: {err}");
    let line = out.lines().rfind(|l| !l.trim().is_empty()).unwrap();
    serde_json::from_str::<Value>(line).unwrap()["card"]
        .as_str()
        .unwrap()
        .to_string()
}

fn mailbox_status(bin: &str, socket: &Path) -> Value {
    wait_for_ready(bin, socket)["mailbox_client"].clone()
}

/// S-25: leaving a redeemed mailbox forgets it at once (pickup, client state, default key), removes
/// its labels at the relay when the relay answers, survives a restart, allows a fresh redemption
/// with a new key, and finishes in bounded time against a relay that accepts and never answers.
#[test]
fn mailbox_leave_forgets_the_account_and_does_not_wait_on_a_hostile_relay() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("leave-cli");
    let relay_id_path = dir.0.join("relay.key");
    let recip_id_path = dir.0.join("recip.key");
    create_identity(bin, &relay_id_path);
    create_identity(bin, &recip_id_path);
    let (relay_addr, recip_addr) = (free_loopback_addr(), free_loopback_addr());
    let (relay_sock, recip_sock) = (dir.0.join("r.sock"), dir.0.join("p.sock"));
    let (relay_cfg, recip_cfg) = (dir.0.join("relay.json"), dir.0.join("recip.json"));
    fs::write(
        &relay_cfg,
        serde_json::to_vec(&json!({
            "name": "relay", "identity": relay_id_path, "control_socket": relay_sock, "forward_secrecy": false,
            "listen": relay_addr,
            "mailbox": { "max_wait_ms": 60_000, "trusted_wall_clock": true }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &recip_cfg,
        serde_json::to_vec(&json!({
            "name": "recip", "identity": recip_id_path, "control_socket": recip_sock, "forward_secrecy": false,
            "listen": recip_addr,
        }))
        .unwrap(),
    )
    .unwrap();
    let mut relay_proc = NodeProcess::spawn(bin, &relay_cfg);
    let mut recip_proc = NodeProcess::spawn(bin, &recip_cfg);
    wait_for_ready(bin, &relay_sock);
    wait_for_ready(bin, &recip_sock);
    let recip = recip_sock.to_str().unwrap();
    let leave = |expect_ok: bool| {
        let (ok, out, err) = run_cli(bin, &["mailbox", "leave", "--socket", recip]);
        assert_eq!(ok, expect_ok, "mailbox leave: {out}{err}");
        if ok {
            serde_json::from_str::<Value>(out.trim()).unwrap()
        } else {
            json!({ "error": err })
        }
    };

    // Nothing to leave yet.
    assert!(
        leave(false)["error"]
            .as_str()
            .unwrap()
            .contains("no mailbox account to leave")
    );

    // Redeem, then leave while the relay answers.
    let label1 = Uuid::new_v4().to_string();
    let card1 = new_invite(bin, &relay_sock, relay_addr);
    let first = run_json(
        bin,
        &[
            "mailbox", "redeem", "--socket", recip, "--card", &card1, "--label", &label1,
        ],
    );
    let key_file = dir.0.join("p.sock.mailbox-identity.json");
    let client_file = dir.0.join("p.sock.mailbox-client.json");
    assert!(key_file.exists() && client_file.exists());
    assert_eq!(mailbox_status(bin, &recip_sock)["configured"], true);
    let left = leave(true);
    assert_eq!(left["labels_removed"], 1, "{left}");
    assert_eq!(left["labels_not_removed"], 0, "{left}");
    assert_eq!(left["key_deleted"], true, "{left}");
    assert!(!key_file.exists() && !client_file.exists());
    assert_eq!(mailbox_status(bin, &recip_sock)["configured"], false);
    // The relay keeps the account, now with no labels: the account protocol has no delete.
    let accounts = run_json(
        bin,
        &[
            "mailbox",
            "accounts",
            "list",
            "--socket",
            relay_sock.to_str().unwrap(),
        ],
    );
    let account = accounts["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["public_key"] == first["mailbox_key"])
        .unwrap_or_else(|| panic!("account missing: {accounts}"))
        .clone();
    assert_eq!(account["label_count"], 0, "{account}");

    // The node starts again from the same folder with no mailbox, and can redeem anew with a new key.
    recip_proc.stop();
    let _recip_proc = NodeProcess::spawn(bin, &recip_cfg);
    assert_eq!(mailbox_status(bin, &recip_sock)["configured"], false);
    let (label2, label3) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let card2 = new_invite(bin, &relay_sock, relay_addr);
    let second = run_json(
        bin,
        &[
            "mailbox", "redeem", "--socket", recip, "--card", &card2, "--label", &label2,
            "--label", &label3,
        ],
    );
    assert_ne!(second["mailbox_key"], first["mailbox_key"]);

    // A relay that accepts and never answers cannot hold the leave.
    relay_proc.stop();
    let hostile = TcpListener::bind(relay_addr).unwrap();
    let held = Arc::new(Mutex::new(Vec::new()));
    let keep = held.clone();
    thread::spawn(move || {
        for stream in hostile.incoming().flatten() {
            keep.lock().unwrap().push(stream);
        }
    });
    let started = Instant::now();
    let left = leave(true);
    let took = started.elapsed();
    // The first unanswered exchange ends the attempts (8 s exchange timeout); the rest count as
    // not removed. The node's 10 s overall deadline also bounds a relay that answers each one slowly.
    assert!(took < Duration::from_secs(13), "leave took {took:?}");
    assert_eq!(left["labels_removed"], 0, "{left}");
    assert_eq!(left["labels_not_removed"], 2, "{left}");
    assert_eq!(left["key_deleted"], true, "{left}");
    assert_eq!(mailbox_status(bin, &recip_sock)["configured"], false);
    assert!(
        !held.lock().unwrap().is_empty(),
        "the leave did try the relay"
    );
}

/// S-25: a mailbox set in the settings file (`pickup`) is not left through the control socket.
#[test]
fn a_mailbox_from_the_settings_file_is_not_left_over_the_socket() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("leave-cfg");
    let node_id_path = dir.0.join("node.key");
    let pickup_id_path = dir.0.join("pickup.key");
    let relay_id_path = dir.0.join("relay.key");
    create_identity(bin, &node_id_path);
    create_identity(bin, &pickup_id_path);
    let relay = create_identity(bin, &relay_id_path);
    let sock = dir.0.join("n.sock");
    let cfg = dir.0.join("node.json");
    fs::write(
        &cfg,
        serde_json::to_vec(&json!({
            "name": "node", "identity": node_id_path, "control_socket": sock, "forward_secrecy": false,
            "listen": free_loopback_addr(),
            "pickup": {
                "relay": { "address": free_loopback_addr(), "public_key": relay["public_key"] },
                "identity": pickup_id_path,
                "labels": [Uuid::new_v4()]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let _node = NodeProcess::spawn(bin, &cfg);
    wait_for_ready(bin, &sock);
    let (ok, _, err) = run_cli(
        bin,
        &["mailbox", "leave", "--socket", sock.to_str().unwrap()],
    );
    assert!(!ok);
    assert!(err.contains("settings"), "{err}");
    assert!(
        pickup_id_path.exists(),
        "the settings' key is never deleted"
    );
}
