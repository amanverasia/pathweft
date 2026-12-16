//! The `pathweft sessions` command against a running node (E-2, CLI part).

use serde_json::{Value, json};
use std::{
    fs,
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

struct NodeProcess(Child);

impl Drop for NodeProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
    assert!(ok, "cli {args:?} failed: {stderr}\nstdout: {stdout}");
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("invalid JSON from {args:?}: {err}\nstdout: {stdout}"))
}

fn refused(bin: &str, args: &[&str]) -> String {
    let (ok, stdout, stderr) = run_cli(bin, args);
    assert!(!ok, "cli {args:?} should fail; stdout: {stdout}");
    stderr
}

fn wait_for_ready(bin: &str, socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if run_cli(bin, &["status", "--socket", socket.to_str().unwrap()]).0 {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("node at {} did not become ready", socket.display());
}

fn row<'a>(list: &'a Value, contact: &str) -> &'a Value {
    list["sessions"]
        .as_array()
        .unwrap_or_else(|| panic!("no sessions array: {list}"))
        .iter()
        .find(|row| row["id"] == contact)
        .unwrap_or_else(|| panic!("no row for {contact}: {list}"))
}

#[test]
fn sessions_command_lists_and_manages_strict_restart_approval() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("sess-cli");
    let own_key = dir.0.join("own.key");
    let peer_key = dir.0.join("peer.key");
    let stranger_key = dir.0.join("stranger.key");
    run_json(
        bin,
        &["identity", "new", "--out", own_key.to_str().unwrap()],
    );
    let peer = run_json(
        bin,
        &["identity", "new", "--out", peer_key.to_str().unwrap()],
    );
    let stranger = run_json(
        bin,
        &["identity", "new", "--out", stranger_key.to_str().unwrap()],
    );
    let peer_id = peer["id"].as_str().unwrap();
    let stranger_id = stranger["id"].as_str().unwrap();
    let socket = dir.0.join("node.sock");
    let config = dir.0.join("node.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "name": "node",
            "identity": own_key,
            "control_socket": socket,
            "listen": "127.0.0.1:0",
            "contacts": [peer["public_key"].as_str().unwrap()],
            "forward_secrecy": true
        }))
        .unwrap(),
    )
    .unwrap();
    let _node = NodeProcess(
        Command::new(bin)
            .args(["node", "--config", config.to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_ready(bin, &socket);
    let s = socket.to_str().unwrap();

    let list = run_json(bin, &["sessions", "--socket", s, "list"]);
    assert_eq!(list["forward_secrecy"], true, "{list}");
    assert_eq!(row(&list, peer_id)["strict_restart"], false, "{list}");
    assert_eq!(
        row(&list, peer_id)["restart_request"],
        Value::Null,
        "{list}"
    );

    let on = run_json(
        bin,
        &[
            "sessions",
            "--socket",
            s,
            "strict",
            "--contact",
            peer_id,
            "--on",
        ],
    );
    assert_eq!(on, json!({"contact": peer_id, "strict": true}));
    let list = run_json(bin, &["sessions", "--socket", s, "list"]);
    assert_eq!(row(&list, peer_id)["strict_restart"], true, "{list}");

    let off = run_json(
        bin,
        &[
            "sessions",
            "--socket",
            s,
            "strict",
            "--contact",
            peer_id,
            "--off",
        ],
    );
    assert_eq!(off, json!({"contact": peer_id, "strict": false}));
    let list = run_json(bin, &["sessions", "--socket", s, "list"]);
    assert_eq!(row(&list, peer_id)["strict_restart"], false, "{list}");

    let error = refused(
        bin,
        &[
            "sessions",
            "--socket",
            s,
            "strict",
            "--contact",
            stranger_id,
            "--on",
        ],
    );
    assert!(error.contains("pinned contact"), "{error}");
    // Exactly one of --on and --off.
    refused(
        bin,
        &["sessions", "--socket", s, "strict", "--contact", peer_id],
    );
    refused(
        bin,
        &[
            "sessions",
            "--socket",
            s,
            "strict",
            "--contact",
            peer_id,
            "--on",
            "--off",
        ],
    );
    for action in ["approve", "reject"] {
        let error = refused(
            bin,
            &[
                "sessions",
                "--socket",
                s,
                action,
                "--contact",
                peer_id,
                "--received-ms",
                "1",
            ],
        );
        assert!(error.contains("no pending restart request"), "{error}");
    }
}

/// E-42: forward secrecy is on by default and stays experimental until an outside review (S-5);
/// the command's help says so, and how to switch it off.
#[test]
fn sessions_help_says_forward_secrecy_is_on_by_default_and_experimental() {
    let (ok, stdout, stderr) = run_cli(env!("CARGO_BIN_EXE_pathweft"), &["sessions", "--help"]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains("EXPERIMENTAL"), "{stdout}");
    assert!(stdout.contains("on by default"), "{stdout}");
    assert!(stdout.contains(r#""forward_secrecy": false"#), "{stdout}");
}
