//! The `pathweft inbox` app shares and `forget-app` against a running node (E-15).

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
fn inbox_lists_app_shares_and_forget_app_needs_a_channel() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("inbox-cli");
    let own_key = dir.0.join("own.key");
    run_json(
        bin,
        &["identity", "new", "--out", own_key.to_str().unwrap()],
    );
    let socket = dir.0.join("node.sock");
    let config = dir.0.join("node.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "name": "node",
            "identity": own_key,
            "control_socket": socket,
            "listen": "127.0.0.1:0"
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

    let list = run_json(bin, &["inbox", "--socket", s, "list"]);
    assert_eq!(list["capacity"], 64, "{list}");
    assert_eq!(list["app_share_messages"], 16, "{list}");
    assert_eq!(list["app_share_bytes"], 512 * 1024, "{list}");
    assert_eq!(list["app_total_bytes"], 768 * 1024, "{list}");
    assert_eq!(list["own_reserved"], 16, "{list}");
    assert_eq!(list["app_places_left"], 48, "{list}");
    assert_eq!(list["shares"], json!([]), "{list}");
    assert_eq!(list["apps_full"], false, "{list}");
    assert_eq!(list["app_bytes"], 0, "{list}");

    let cleared = run_json(
        bin,
        &[
            "inbox",
            "--socket",
            s,
            "--channel",
            "org.example.chat",
            "forget-app",
        ],
    );
    assert_eq!(
        cleared,
        json!({"channel": "org.example.chat", "deleted": 0})
    );
    let error = refused(bin, &["inbox", "--socket", s, "forget-app"]);
    assert!(error.contains("forget-app needs --channel"), "{error}");

    let status = run_json(bin, &["status", "--socket", s]);
    assert_eq!(status["app_share_refused"], 0, "{status}");
    assert_eq!(status["app_messages_expired"], 0, "{status}");
    assert_eq!(status["inbox"]["app_messages"], 0, "{status}");
}
