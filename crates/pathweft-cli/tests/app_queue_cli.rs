//! Integration tests for `pathweft app queue`, `outbox`, `outbox-cancel` and `outbox-forget` (E-16, D-16).

use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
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

fn run_cli(bin: &str, args: &[&str], stdin_text: Option<&str>) -> (bool, String, String) {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    if stdin_text.is_some() {
        cmd.stdin(Stdio::piped());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    if let Some(input) = stdin_text {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run_json(bin: &str, args: &[&str], stdin_text: Option<&str>) -> Value {
    let (ok, stdout, stderr) = run_cli(bin, args, stdin_text);
    assert!(ok, "cli {args:?} failed: {stderr}\nstdout: {stdout}");
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("invalid JSON from {args:?}: {err}\nstdout: {stdout}"))
}

fn refused(bin: &str, args: &[&str]) -> String {
    let (ok, stdout, stderr) = run_cli(bin, args, None);
    assert!(!ok, "cli {args:?} should fail; stdout: {stdout}");
    stderr
}

fn wait_for_ready(bin: &str, socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if run_cli(bin, &["status", "--socket", socket.to_str().unwrap()], None).0 {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("node at {} did not become ready", socket.display());
}

#[test]
fn app_cli_queue_and_outbox_work_with_limits_and_isolation() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("app-queue-cli");
    let a_key = dir.0.join("a.key");
    let b_key = dir.0.join("b.key");
    let a_id = run_json(
        bin,
        &["identity", "new", "--out", a_key.to_str().unwrap()],
        None,
    );
    let b_id = run_json(
        bin,
        &["identity", "new", "--out", b_key.to_str().unwrap()],
        None,
    );
    let b_nid = b_id["id"].as_str().unwrap();

    let a_sock = dir.0.join("a.sock");
    let a_cfg = dir.0.join("a.json");
    fs::write(
        &a_cfg,
        serde_json::to_vec(&json!({
            "name": "A",
            "identity": a_key,
            "control_socket": a_sock, "protected_links": false, "forward_secrecy": false,
            "listen": "127.0.0.1:0",
            "contacts": [b_id["public_key"]],
        }))
        .unwrap(),
    )
    .unwrap();
    let _a_node = NodeProcess(
        Command::new(bin)
            .args(["node", "--config", a_cfg.to_str().unwrap(), "--app-access"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_ready(bin, &a_sock);

    let ctrl = a_sock.to_str().unwrap();
    let app_sock = format!("{ctrl}.app");
    let chat_pass = dir.0.join("chat.pass");
    let notes_pass = dir.0.join("notes.pass");
    let chat_p = chat_pass.to_str().unwrap();
    let notes_p = notes_pass.to_str().unwrap();

    let req_chat = run_json(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "request",
            "--channel",
            "org.example.chat",
        ],
        None,
    );
    let req_notes = run_json(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            notes_p,
            "request",
            "--channel",
            "org.example.notes",
        ],
        None,
    );
    run_json(
        bin,
        &[
            "apps",
            "--socket",
            ctrl,
            "approve",
            "--request-id",
            req_chat["request_id"].as_str().unwrap(),
            "--contact",
            b_nid,
        ],
        None,
    );
    run_json(
        bin,
        &[
            "apps",
            "--socket",
            ctrl,
            "approve",
            "--request-id",
            req_notes["request_id"].as_str().unwrap(),
            "--contact",
            b_nid,
        ],
        None,
    );

    // Owner queues an untagged message; neither app may see it.
    let owner_q = run_json(
        bin,
        &[
            "queue",
            "--socket",
            ctrl,
            "--to",
            b_nid,
            "--message",
            "owner message",
        ],
        None,
    );
    assert_eq!(owner_q["state"], "queued");

    // App queues with defaults and stdin `-` message, plus explicit lifetime_ms & hops.
    let q1 = run_json(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "queue",
            "--to",
            b_nid,
            "--message",
            "-",
        ],
        Some("from stdin\n"),
    );
    assert_eq!(q1["hops"], 8);
    assert_eq!(
        q1["expires_at_ms"].as_u64().unwrap() - q1["created_at_ms"].as_u64().unwrap(),
        86_400_000
    );

    let q2 = run_json(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "queue",
            "--to",
            b_nid,
            "--message",
            "custom lifetime and hops",
            "--lifetime-ms",
            "604800000",
            "--hops",
            "2",
        ],
        None,
    );
    assert_eq!(q2["hops"], 2);
    assert_eq!(
        q2["expires_at_ms"].as_u64().unwrap() - q2["created_at_ms"].as_u64().unwrap(),
        604_800_000
    );

    let chat_outbox = run_json(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "outbox",
        ],
        None,
    );
    let entries = chat_outbox["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["message_id"], q1["message_id"]);
    assert_eq!(entries[1]["message_id"], q2["message_id"]);

    let notes_outbox = run_json(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            notes_p,
            "outbox",
        ],
        None,
    );
    assert!(notes_outbox["entries"].as_array().unwrap().is_empty());

    // CLI range checks reject invalid --hops and --lifetime-ms, plus ungranted contacts.
    refused(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "queue",
            "--to",
            b_nid,
            "--message",
            "bad",
            "--hops",
            "0",
        ],
    );
    refused(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "queue",
            "--to",
            b_nid,
            "--message",
            "bad",
            "--hops",
            "9",
        ],
    );
    refused(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "queue",
            "--to",
            b_nid,
            "--message",
            "bad",
            "--lifetime-ms",
            "999",
        ],
    );
    refused(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "queue",
            "--to",
            b_nid,
            "--message",
            "bad",
            "--lifetime-ms",
            "604800001",
        ],
    );
    refused(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "queue",
            "--to",
            a_id["id"].as_str().unwrap(),
            "--message",
            "outside grant",
        ],
    );

    // Owner outbox sees all three entries with channel and hops on the app ones.
    let owner_outbox = run_json(bin, &["outbox", "--socket", ctrl, "list"], None);
    let owner_entries = owner_outbox["entries"].as_array().unwrap();
    assert_eq!(owner_entries.len(), 3);
    let owner_q2 = owner_entries
        .iter()
        .find(|e| e["message_id"] == q2["message_id"])
        .unwrap();
    assert_eq!(owner_q2["channel"], "org.example.chat");
    assert_eq!(owner_q2["hops"], 2);

    // D-16: `outbox-cancel` and `outbox-forget` act only on the app's own entries. The node has no
    // route, so every entry is still queued.
    let n1 = run_json(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            notes_p,
            "queue",
            "--to",
            b_nid,
            "--message",
            "notes entry",
        ],
        None,
    );
    let app = |pass: &str, command: &str, id: &str| -> Vec<String> {
        [
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            pass,
            command,
            "--message-id",
            id,
        ]
        .map(String::from)
        .to_vec()
    };
    let call = |args: Vec<String>| {
        run_cli(
            bin,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            None,
        )
    };
    let n1_id = n1["message_id"].as_str().unwrap();
    let owner_id = owner_q["message_id"].as_str().unwrap();
    let nobody = Uuid::new_v4().to_string();
    // Another app's entry, an owner entry and an unknown id all fail with the same message.
    let (ok, _, unknown_cancel) = call(app(chat_p, "outbox-cancel", &nobody));
    assert!(!ok);
    assert!(
        unknown_cancel.contains("unknown outbox message"),
        "{unknown_cancel}"
    );
    let (ok, _, unknown_forget) = call(app(chat_p, "outbox-forget", &nobody));
    assert!(!ok);
    for other in [n1_id, owner_id] {
        let (ok, _, error) = call(app(chat_p, "outbox-cancel", other));
        assert!(!ok);
        assert_eq!(error, unknown_cancel);
        let (ok, _, error) = call(app(chat_p, "outbox-forget", other));
        assert!(!ok);
        assert_eq!(error, unknown_forget);
    }
    // Forget needs a finished entry; cancel needs an unsent one (the owner's rules).
    let q1_id = q1["message_id"].as_str().unwrap();
    let (ok, _, early) = call(app(chat_p, "outbox-forget", q1_id));
    assert!(!ok);
    assert!(early.contains("cancel unsent messages"), "{early}");
    let (ok, stdout, stderr) = call(app(chat_p, "outbox-cancel", q1_id));
    assert!(ok, "{stderr}");
    let cancelled: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["message_id"], q1["message_id"]);
    let listed = run_json(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "outbox",
        ],
        None,
    );
    assert_eq!(listed["entries"][0]["state"], "cancelled");
    let (ok, stdout, stderr) = call(app(chat_p, "outbox-forget", q1_id));
    assert!(ok, "{stderr}");
    let forgotten: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(forgotten["forgotten"], q1["message_id"]);
    let listed = run_json(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            chat_p,
            "outbox",
        ],
        None,
    );
    assert_eq!(listed["entries"].as_array().unwrap().len(), 1);
    assert_eq!(listed["entries"][0]["message_id"], q2["message_id"]);
    // The other app's and the owner's entries are untouched.
    let owner_outbox = run_json(bin, &["outbox", "--socket", ctrl, "list"], None);
    let states: Vec<_> = owner_outbox["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["message_id"].as_str().unwrap().to_owned(),
                e["state"].clone(),
            )
        })
        .collect();
    assert_eq!(states.len(), 3);
    for id in [n1_id, owner_id] {
        assert!(states.contains(&(id.to_owned(), json!("queued"))));
    }
}
