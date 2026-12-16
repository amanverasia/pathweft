use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader},
    net::{SocketAddr, TcpListener},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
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
}

impl NodeProcess {
    fn spawn(bin: &str, config_path: &Path) -> Self {
        let mut child = Command::new(bin)
            .args(["node", "--config", config_path.to_str().unwrap()])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        thread::spawn(
            move || {
                for _ in BufReader::new(stdout).lines().map_while(Result::ok) {}
            },
        );
        Self { child: Some(child) }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for NodeProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

fn free_loopback_addr() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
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
    let deadline = Instant::now() + Duration::from_secs(10);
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
fn desktop_label_for_a_contact_is_remembered_and_blocking_the_contact_removes_it() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("lbl-cli");
    let relay_key = dir.0.join("relay.key");
    let friend_key = dir.0.join("friend.key");
    let me_key = dir.0.join("me.key");
    create_identity(bin, &relay_key);
    let friend = create_identity(bin, &friend_key);
    create_identity(bin, &me_key);
    let relay_addr = free_loopback_addr();
    let me_addr = free_loopback_addr();
    let relay_sock = dir.0.join("r.sock");
    let me_sock = dir.0.join("m.sock");
    let (relay_cfg, me_cfg) = (dir.0.join("relay.json"), dir.0.join("me.json"));
    fs::write(
        &relay_cfg,
        serde_json::to_vec(&json!({
            "name": "relay", "identity": relay_key, "control_socket": relay_sock, "protected_links": false, "forward_secrecy": false,
            "listen": relay_addr,
            "mailbox": { "max_wait_ms": 60_000, "trusted_wall_clock": true }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &me_cfg,
        serde_json::to_vec(&json!({
            "name": "me", "identity": me_key, "control_socket": me_sock, "protected_links": false, "forward_secrecy": false, "listen": me_addr,
            "contacts": [friend["public_key"].as_str().unwrap()]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut relay = NodeProcess::spawn(bin, &relay_cfg);
    wait_for_ready(bin, &relay_sock);
    let mut me = NodeProcess::spawn(bin, &me_cfg);
    wait_for_ready(bin, &me_sock);

    let invite = run_json(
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
    let card = invite["card"].as_str().unwrap().to_owned();
    let first = Uuid::new_v4().to_string();
    run_json(
        bin,
        &[
            "mailbox",
            "redeem",
            "--socket",
            me_sock.to_str().unwrap(),
            "--card",
            &card,
            "--label",
            &first,
        ],
    );
    let friend_id = friend["id"].as_str().unwrap();
    let added = run_json(
        bin,
        &[
            "mailbox",
            "label",
            "add",
            "--socket",
            me_sock.to_str().unwrap(),
            "--contact",
            friend_id,
        ],
    );
    assert_eq!(added["count"], 2);
    let shown = run_json(
        bin,
        &[
            "mailbox",
            "label",
            "contacts",
            "--socket",
            me_sock.to_str().unwrap(),
        ],
    );
    assert_eq!(shown["contact_labels"][0]["contact"], friend_id);
    let label = shown["contact_labels"][0]["label"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(shown["pending_removals"], json!([]));
    // A contact has one label.
    let (ok, _, error) = run_cli(
        bin,
        &[
            "mailbox",
            "label",
            "add",
            "--socket",
            me_sock.to_str().unwrap(),
            "--contact",
            friend_id,
        ],
    );
    assert!(!ok && error.contains("already has a label"), "{error}");

    // Blocking removes the label at the relay, through the same command that stops their messages.
    let blocked = run_json(
        bin,
        &[
            "contact",
            "block",
            "--socket",
            me_sock.to_str().unwrap(),
            "--contact",
            friend_id,
        ],
    );
    assert_eq!(blocked["mailbox_label"], label);
    assert_eq!(blocked["mailbox_label_removed"], true);
    let after = run_json(
        bin,
        &[
            "mailbox",
            "label",
            "contacts",
            "--socket",
            me_sock.to_str().unwrap(),
        ],
    );
    assert_eq!(after, json!({"contact_labels": [], "pending_removals": []}));
    let at_relay = run_json(
        bin,
        &[
            "mailbox",
            "label",
            "list",
            "--socket",
            me_sock.to_str().unwrap(),
        ],
    );
    assert_eq!(at_relay["labels"], json!([first]));
    // A blocked contact gets no new label.
    let (ok, _, error) = run_cli(
        bin,
        &[
            "mailbox",
            "label",
            "add",
            "--socket",
            me_sock.to_str().unwrap(),
            "--contact",
            friend_id,
        ],
    );
    assert!(!ok && error.contains("blocked"), "{error}");
    me.stop();
    relay.stop();
}

#[test]
fn desktop_drop_off_mailbox_for_a_contact_is_set_listed_replaced_and_cleared() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("drop-cli");
    let friend_key = dir.0.join("friend.key");
    let me_key = dir.0.join("me.key");
    let relay_key_file = dir.0.join("relay.key");
    let friend = create_identity(bin, &friend_key);
    create_identity(bin, &me_key);
    let relay = create_identity(bin, &relay_key_file);
    let me_sock = dir.0.join("m.sock");
    let me_cfg = dir.0.join("me.json");
    fs::write(
        &me_cfg,
        serde_json::to_vec(&json!({
            "name": "me", "identity": me_key, "control_socket": me_sock, "protected_links": false, "forward_secrecy": false,
            "listen": free_loopback_addr(),
            "contacts": [friend["public_key"].as_str().unwrap()]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut me = NodeProcess::spawn(bin, &me_cfg);
    wait_for_ready(bin, &me_sock);
    let socket = me_sock.to_str().unwrap();
    let friend_id = friend["id"].as_str().unwrap();
    let relay_public = relay["public_key"].as_str().unwrap();
    let first = Uuid::new_v4().to_string();
    let second = Uuid::new_v4().to_string();
    let set = |label: &str, address: &str| {
        run_cli(
            bin,
            &[
                "mailbox",
                "drop",
                "set",
                "--socket",
                socket,
                "--contact",
                friend_id,
                "--label",
                label,
                "--relay-address",
                address,
                "--relay-key",
                relay_public,
            ],
        )
    };
    let listed = || run_json(bin, &["mailbox", "drop", "list", "--socket", socket]);
    assert_eq!(listed(), json!({"drops": []}));

    let (ok, stdout, error) = set(&first, "127.0.0.1:45001");
    assert!(ok, "{error}");
    assert_eq!(
        serde_json::from_str::<Value>(stdout.trim()).unwrap()["replaced"],
        false
    );
    let (ok, stdout, error) = set(&second, "127.0.0.1:45002");
    assert!(ok, "{error}");
    assert_eq!(
        serde_json::from_str::<Value>(stdout.trim()).unwrap()["replaced"],
        true
    );
    let shown = listed();
    assert_eq!(shown["drops"].as_array().unwrap().len(), 1);
    assert_eq!(shown["drops"][0]["contact"], friend_id);
    assert_eq!(shown["drops"][0]["label"], second);
    assert_eq!(shown["drops"][0]["relay"]["address"], "127.0.0.1:45002");

    // A contact that is not pinned is refused.
    let stranger = create_identity(bin, &dir.0.join("stranger.key"));
    let (ok, _, error) = run_cli(
        bin,
        &[
            "mailbox",
            "drop",
            "set",
            "--socket",
            socket,
            "--contact",
            stranger["id"].as_str().unwrap(),
            "--label",
            &first,
            "--relay-address",
            "127.0.0.1:45003",
            "--relay-key",
            relay_public,
        ],
    );
    assert!(!ok && error.contains("not pinned"), "{error}");

    let cleared = run_json(
        bin,
        &[
            "mailbox",
            "drop",
            "clear",
            "--socket",
            socket,
            "--contact",
            friend_id,
        ],
    );
    assert_eq!(cleared["cleared"], true);
    assert_eq!(listed(), json!({"drops": []}));
    me.stop();
}
