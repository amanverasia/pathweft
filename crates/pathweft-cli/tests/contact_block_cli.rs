//! The `pathweft contact block|unblock|blocks` commands against a running node (E-14).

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

#[test]
fn contact_block_unblock_and_blocks_persist_across_node_restart() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("block-cli");
    let own_key = dir.0.join("own.key");
    let peer_key = dir.0.join("peer.key");
    let own = run_json(
        bin,
        &["identity", "new", "--out", own_key.to_str().unwrap()],
    );
    let peer = run_json(
        bin,
        &["identity", "new", "--out", peer_key.to_str().unwrap()],
    );
    let own_id = own["id"].as_str().unwrap();
    let peer_id = peer["id"].as_str().unwrap();
    let peer_pub = peer["public_key"].as_str().unwrap();

    let (card_ok, card_stdout, card_stderr) = run_cli(
        bin,
        &[
            "contact",
            "card",
            "--identity",
            peer_key.to_str().unwrap(),
            "--no-qr",
        ],
    );
    assert!(card_ok, "contact card failed: {card_stderr}");
    let peer_card = card_stdout.trim();

    let socket = dir.0.join("node.sock");
    let config = dir.0.join("node.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "name": "node",
            "identity": own_key,
            "control_socket": socket,
            "listen": "127.0.0.1:0",
            "contacts": [peer_pub]
        }))
        .unwrap(),
    )
    .unwrap();

    let spawn_node = || {
        let _ = fs::remove_file(&socket);
        let child = NodeProcess(
            Command::new(bin)
                .args(["node", "--config", config.to_str().unwrap()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        wait_for_ready(bin, &socket);
        child
    };

    let s = socket.to_str().unwrap();
    let node = spawn_node();

    assert_eq!(
        run_json(bin, &["contact", "blocks", "--socket", s]),
        json!({"blocked": []})
    );
    let status = run_json(bin, &["status", "--socket", s]);
    assert_eq!(status["blocked_dropped"], 0, "{status}");

    assert_eq!(
        run_json(
            bin,
            &["contact", "block", "--socket", s, "--contact", peer_id]
        ),
        json!({"contact": peer_id, "blocked": true, "added": true, "cancelled_messages": 0})
    );
    // Blocking with a 128-hex public key or contact card resolves to the same node ID.
    assert_eq!(
        run_json(
            bin,
            &["contact", "block", "--socket", s, "--contact", peer_pub]
        ),
        json!({"contact": peer_id, "blocked": true, "added": false, "cancelled_messages": 0})
    );
    assert_eq!(
        run_json(
            bin,
            &["contact", "block", "--socket", s, "--contact", peer_card]
        ),
        json!({"contact": peer_id, "blocked": true, "added": false, "cancelled_messages": 0})
    );
    assert_eq!(
        run_json(bin, &["contact", "blocks", "--socket", s]),
        json!({"blocked": [peer_id]})
    );

    let err = refused(
        bin,
        &["contact", "block", "--socket", s, "--contact", own_id],
    );
    assert!(err.contains("own identity"), "{err}");

    drop(node);

    // Block list survives restart.
    let _restarted = spawn_node();
    assert_eq!(
        run_json(bin, &["contact", "blocks", "--socket", s]),
        json!({"blocked": [peer_id]})
    );

    assert_eq!(
        run_json(
            bin,
            &["contact", "unblock", "--socket", s, "--contact", peer_id]
        ),
        json!({"contact": peer_id, "blocked": false, "removed": true})
    );
    assert_eq!(
        run_json(
            bin,
            &["contact", "unblock", "--socket", s, "--contact", peer_id]
        ),
        json!({"contact": peer_id, "blocked": false, "removed": false})
    );
    assert_eq!(
        run_json(bin, &["contact", "blocks", "--socket", s]),
        json!({"blocked": []})
    );
}
