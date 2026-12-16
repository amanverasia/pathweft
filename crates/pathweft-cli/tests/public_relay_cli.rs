//! A node with `public_relay` on is a dedicated relay (E-19, owner decision D-8): the node
//! refuses to start with a pinned contact, and the CLI shows the refusal when asked to pin a
//! contact or to approve or request app access on a running public relay.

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

const RULE: &str = "public_relay is for dedicated relay devices only";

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

fn identity(bin: &str, path: &Path) -> Value {
    run_json(bin, &["identity", "new", "--out", path.to_str().unwrap()])
}

fn write_config(path: &Path, identity: &Path, socket: &Path, contacts: &[&str]) {
    fs::write(
        path,
        serde_json::to_vec(&json!({
            "name": "relay",
            "identity": identity,
            "control_socket": socket,
            "listen": "127.0.0.1:0",
            "contacts": contacts,
            "public_relay": true
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn a_public_relay_with_a_pinned_contact_does_not_start() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("relay-start");
    let own_key = dir.0.join("own.key");
    let peer_key = dir.0.join("peer.key");
    identity(bin, &own_key);
    let peer = identity(bin, &peer_key);
    let peer_pub = peer["public_key"].as_str().unwrap();
    let peer_id = peer["id"].as_str().unwrap();
    let socket = dir.0.join("node.sock");
    let config = dir.0.join("node.json");
    write_config(&config, &own_key, &socket, &[peer_pub]);

    let stderr = refused(bin, &["node", "--config", config.to_str().unwrap()]);
    assert!(stderr.contains(RULE), "{stderr}");
    assert!(
        stderr.contains("this node has 1 pinned contact and 0 app grants"),
        "{stderr}"
    );
    assert!(!stderr.contains(peer_pub), "{stderr}");
    assert!(!stderr.contains(peer_id), "{stderr}");
    assert!(!socket.exists(), "no control socket may be left behind");
}

#[test]
fn a_running_public_relay_refuses_contacts_and_app_access_in_the_cli() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("relay-run");
    let own_key = dir.0.join("own.key");
    let peer_key = dir.0.join("peer.key");
    identity(bin, &own_key);
    let peer = identity(bin, &peer_key);
    let peer_pub = peer["public_key"].as_str().unwrap();
    let socket = dir.0.join("node.sock");
    let config = dir.0.join("node.json");
    write_config(&config, &own_key, &socket, &[]);

    let _node = NodeProcess(
        Command::new(bin)
            .args(["node", "--config", config.to_str().unwrap(), "--app-access"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_ready(bin, &socket);
    let s = socket.to_str().unwrap();

    // Things that do not make the node personal keep working.
    let status = run_json(bin, &["status", "--socket", s]);
    assert_eq!(status["public_relay"], true, "{status}");
    assert_eq!(
        run_json(bin, &["apps", "--socket", s, "list"])["apps"],
        json!([])
    );
    assert_eq!(
        run_json(bin, &["contact", "blocks", "--socket", s])["blocked"],
        json!([])
    );

    // Pinning a contact is refused, from the key and from the card.
    let stderr = refused(bin, &["contact", "add", "--socket", s, "--peer", peer_pub]);
    assert!(stderr.contains(RULE), "{stderr}");
    assert!(stderr.contains("cannot pin a contact"), "{stderr}");
    assert!(!stderr.contains(peer_pub), "{stderr}");
    let (card_ok, card, card_stderr) = run_cli(
        bin,
        &[
            "contact",
            "card",
            "--identity",
            peer_key.to_str().unwrap(),
            "--no-qr",
        ],
    );
    assert!(card_ok, "{card_stderr}");
    let stderr = refused(
        bin,
        &["contact", "add", "--socket", s, "--peer", card.trim()],
    );
    assert!(stderr.contains(RULE), "{stderr}");

    // Approving app access is refused.
    let request_id = Uuid::new_v4().to_string();
    let stderr = refused(
        bin,
        &[
            "apps",
            "--socket",
            s,
            "approve",
            "--request-id",
            &request_id,
        ],
    );
    assert!(stderr.contains(RULE), "{stderr}");
    assert!(stderr.contains("cannot approve app access"), "{stderr}");

    // An app asking for access is refused, and no pass file is left behind.
    let app_socket = dir.0.join("node.sock.app");
    let pass = dir.0.join("app.pass");
    let stderr = refused(
        bin,
        &[
            "app",
            "--socket",
            app_socket.to_str().unwrap(),
            "--pass-file",
            pass.to_str().unwrap(),
            "request",
            "--channel",
            "org.example.chat",
        ],
    );
    assert!(stderr.contains(RULE), "{stderr}");
    assert!(
        stderr.contains("cannot take app access requests"),
        "{stderr}"
    );
    assert!(!pass.exists(), "a refused request must not keep a pass");
    assert_eq!(
        run_json(bin, &["apps", "--socket", s, "list"])["apps"],
        json!([])
    );
}
