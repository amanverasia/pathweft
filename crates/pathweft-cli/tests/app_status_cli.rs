//! Integration test for `pathweft app status` (E-17): the access status with the protocol version,
//! the protocol status and the features, before and after approval.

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
    let out = Command::new(bin)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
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

/// The status answer must carry exactly these fields, and the features must be these names.
fn assert_status(reply: &Value, status: &str) {
    let mut keys: Vec<_> = reply.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        ["features", "protocol_status", "protocol_version", "status"],
        "{reply}"
    );
    assert_eq!(reply["status"], status, "{reply}");
    assert_eq!(reply["protocol_version"], 1);
    assert_eq!(reply["protocol_status"], "preview");
    assert_eq!(
        reply["features"],
        json!([
            "send",
            "queue",
            "outbox_cancel",
            "outbox_forget",
            "inbox",
            "groups"
        ])
    );
}

fn start_node(bin: &str, dir: &Path, contacts: Value) -> (NodeProcess, PathBuf) {
    let key = dir.join("a.key");
    run_json(bin, &["identity", "new", "--out", key.to_str().unwrap()]);
    let sock = dir.join("a.sock");
    let config = dir.join("a.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "name": "A",
            "identity": key,
            "control_socket": sock,
            "listen": "127.0.0.1:0",
            "contacts": contacts,
        }))
        .unwrap(),
    )
    .unwrap();
    let node = NodeProcess(
        Command::new(bin)
            .args(["node", "--config", config.to_str().unwrap(), "--app-access"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_ready(bin, &sock);
    (node, sock)
}

#[test]
fn app_grants_list_all_16_apps_and_keep_the_last_approved_contact_after_a_refused_edit() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("app-grants");
    let keys: Vec<_> = (0..33)
        .map(|_| pathweft_core::Identity::generate().unwrap().public_key())
        .collect();
    let ids: Vec<_> = keys.iter().map(|key| key.node_id().to_string()).collect();
    let (_node, sock) = start_node(bin, &dir.0, json!(keys));
    let ctrl = sock.to_str().unwrap();
    let app_sock = format!("{ctrl}.app");
    for i in 0..16 {
        let pass = dir.0.join(format!("app{i}.pass"));
        let channel = format!("org.example.app{i}");
        let request = run_json(
            bin,
            &[
                "app",
                "--socket",
                &app_sock,
                "--pass-file",
                pass.to_str().unwrap(),
                "request",
                "--channel",
                &channel,
            ],
        );
        let id = request["request_id"].as_str().unwrap();
        let mut args = vec!["apps", "--socket", ctrl, "approve", "--request-id", id];
        for contact in &ids[..32] {
            args.extend(["--contact", contact]);
        }
        run_json(bin, &args);
        if i == 15 {
            args.extend(["--contact", &ids[32]]);
            let (ok, _, error) = run_cli(bin, &args);
            assert!(!ok && error.contains("32 distinct contacts"), "{error}");
        }
    }
    let list = run_json(bin, &["apps", "--socket", ctrl, "list"]);
    assert_eq!(list["storage_error"], false);
    assert!(list.get("next_start").is_none());
    let rows = list["apps"].as_array().unwrap();
    assert_eq!(rows.len(), 16);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["channel"], format!("org.example.app{i}"));
        assert_eq!(row["contacts"], json!(&ids[..32]));
        assert!(row.get("groups").is_none());
    }
    let pass = dir.0.join("app15.pass");
    let queue = |to: usize| {
        run_cli(
            bin,
            &[
                "app",
                "--socket",
                &app_sock,
                "--pass-file",
                pass.to_str().unwrap(),
                "queue",
                "--to",
                &ids[to],
                "--message",
                "hello",
            ],
        )
    };
    let (ok, _, error) = queue(31);
    assert!(ok, "{error}");
    let (ok, _, error) = queue(32);
    assert!(!ok && error.contains("outside the app grant"), "{error}");
}

#[test]
fn app_group_reads_page_history_and_delivery_until_the_owner_turns_groups_off() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("app-reads");
    let (_node, sock) = start_node(bin, &dir.0, json!([]));
    let ctrl = sock.to_str().unwrap();
    let app_sock = format!("{ctrl}.app");
    let pass = dir.0.join("chat.pass");
    let app = [
        "app",
        "--socket",
        &app_sock,
        "--pass-file",
        pass.to_str().unwrap(),
    ];
    let query = |args: &[&str]| run_json(bin, &[&app[..], args].concat());
    let channel = "org.example.chat";
    let requested = query(&["request", "--channel", channel]);
    let id = requested["request_id"].as_str().unwrap();
    run_json(
        bin,
        &["apps", "--socket", ctrl, "approve", "--request-id", id],
    );
    let permission = |mode| {
        run_json(
            bin,
            &["apps", "--socket", ctrl, "groups", "--request-id", id, mode],
        )
    };
    permission("on");
    let owner = |args: &[&str]| run_json(bin, &[&["group", "--socket", ctrl][..], args].concat());
    let created = owner(&["create", "Test chat", channel]);
    let group = created["group"].as_str().unwrap();
    let messages: Vec<_> = (1..=5)
        .map(|n| owner(&["send", group, &format!("text {n}")]))
        .collect();
    for (command, field) in [("group-messages", "messages"), ("group-outbox", "records")] {
        let recent = query(&[command, "--group", group]);
        assert_eq!(recent[field].as_array().unwrap().len(), 4);
        assert_eq!(recent[field][0]["message_id"], messages[1]["message_id"]);
        assert_eq!(recent[field][3]["message_id"], messages[4]["message_id"]);
        let offset = recent["next_start"].as_u64().unwrap().to_string();
        let older = query(&[command, "--group", group, "--start", &offset]);
        assert_eq!(older[field].as_array().unwrap().len(), 1);
        assert_eq!(older[field][0]["message_id"], messages[0]["message_id"]);
        assert!(older["next_start"].is_null());
        if field == "records" {
            assert!(older[field][0].get("text").is_none());
        }
    }
    let message = messages[0]["message_id"].as_str().unwrap();
    let read = [
        "group-message-read",
        "--group",
        group,
        "--message-id",
        message,
    ];
    assert_eq!(query(&read)["text"], "text 1");
    let post = [
        "group-send",
        "--group",
        group,
        "--text",
        "from the app",
        "--hops",
        "2",
        "--lifetime-ms",
        "30000",
    ];
    let sent = query(&post);
    assert_eq!(sent["queued"], true);
    assert_eq!(sent["seq"], 6);
    let target = sent["msg_id"].as_str().unwrap();
    let get = [
        "group-message-read",
        "--group",
        group,
        "--message-id",
        target,
    ];
    assert_eq!(query(&get)["text"], "from the app");
    let edit = |command| query(&[command, "--group", group, "--message-id", target]);
    assert_eq!(edit("group-outbox-cancel")["cancelled"], 0);
    assert_eq!(edit("group-outbox-forget")["forgotten"], true);
    assert!(query(&get).get("deliveries").is_none());
    let retracted = query(&["group-retract", "--group", group, "--target-msg-id", target]);
    assert_eq!(retracted["queued"], true);
    assert_eq!(retracted["seq"], 7);
    assert_eq!(query(&get)["kind"], "retracted");
    assert_eq!(edit("group-message-forget")["forgotten"], true);
    assert_eq!(owner(&["forget-text", group, message])["forgotten"], true);
    for args in [&get[..], &read[..]] {
        let (ok, stdout, error) = run_cli(bin, &[&app[..], args].concat());
        assert!(!ok && stdout.is_empty() && error.contains("message unavailable"));
    }
    let remaining = query(&["group-messages", "--group", group]);
    assert_eq!(remaining["messages"].as_array().unwrap().len(), 4);
    assert!(remaining["next_start"].is_null());
    permission("off");
    for args in [&read[..], &post[..]] {
        let (ok, stdout, error) = run_cli(bin, &[&app[..], args].concat());
        assert!(!ok && stdout.is_empty() && error.contains("no groups permission"));
    }
    // The app is gone: the owner erases what is left of its text and keeps the group.
    let gone = owner(&["forget-app", channel]);
    assert_eq!(
        gone,
        json!({"channel": channel, "groups": 1, "erased": 4, "unreadable": 0})
    );
    assert!(!owner(&["messages", group]).to_string().contains("text 5"));
    assert_eq!(owner(&["show", group])["owner_is_member"], true);
    assert_eq!(owner(&["forget-app", channel])["erased"], 0);
}

#[test]
fn app_group_create_and_add_only_queue_a_granted_invitation() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("app-invite");
    let key = dir.0.join("b.key");
    let peer = run_json(bin, &["identity", "new", "--out", key.to_str().unwrap()]);
    let contact = peer["id"].as_str().unwrap();
    let (_node, sock) = start_node(bin, &dir.0, json!([peer["public_key"]]));
    let ctrl = sock.to_str().unwrap();
    let socket = format!("{ctrl}.app");
    let pass = dir.0.join("team.pass");
    let app = [
        "app",
        "--socket",
        &socket,
        "--pass-file",
        pass.to_str().unwrap(),
    ];
    let query = |args: &[&str]| run_json(bin, &[&app[..], args].concat());
    let owner = |args: &[&str]| run_json(bin, &[&["group", "--socket", ctrl][..], args].concat());
    let requested = query(&["request", "--channel", "org.example.team"]);
    let id = requested["request_id"].as_str().unwrap();
    let approve = ["apps", "--socket", ctrl, "approve", "--request-id", id];
    run_json(bin, &approve);
    let create = ["group-create", "--name", "Team"];
    let (ok, stdout, error) = run_cli(bin, &[&app[..], &create[..]].concat());
    assert!(!ok && stdout.is_empty() && error.contains("no groups permission"));
    run_json(
        bin,
        &["apps", "--socket", ctrl, "groups", "--request-id", id, "on"],
    );
    let created = query(&create);
    let group = created["group"].as_str().unwrap();
    assert_eq!(created, json!({"group":group}));
    assert_eq!(query(&["group-status"])["groups"][0]["group"], group);
    let add = ["group-add", "--group", group, "--contact", contact];
    let (ok, stdout, error) = run_cli(bin, &[&app[..], &add[..]].concat());
    assert!(!ok && stdout.is_empty() && error.contains("outside the app grant"));
    run_json(bin, &[&approve[..], &["--contact", contact]].concat());
    assert_eq!(query(&add), json!({"invited":true}));
    let pending = owner(&["invitations"]);
    assert_eq!(pending["invitations"][0]["group"], group);
    assert_eq!(pending["invitations"][0]["phase"], "outbound");
    assert_eq!(
        owner(&["show", group])["members"].as_array().unwrap().len(),
        1
    );
}

#[test]
fn app_status_cli_prints_protocol_version_status_and_features() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("app-status-cli");
    let peer_key = dir.0.join("b.key");
    let peer = run_json(
        bin,
        &["identity", "new", "--out", peer_key.to_str().unwrap()],
    );
    let (_node, sock) = start_node(bin, &dir.0, json!([peer["public_key"]]));

    let ctrl = sock.to_str().unwrap();
    let app_sock = format!("{ctrl}.app");
    let pass_file = dir.0.join("chat.pass");
    let pass = pass_file.to_str().unwrap();
    let status = |expected: &str| {
        let reply = run_json(
            bin,
            &["app", "--socket", &app_sock, "--pass-file", pass, "status"],
        );
        assert_status(&reply, expected);
    };

    // No pass file yet: the status is `none`, and the version and features are still shown.
    assert!(!pass_file.exists());
    status("none");
    assert!(
        !pass_file.exists(),
        "status must not create the pass file or ask for access"
    );

    let requested = run_json(
        bin,
        &[
            "app",
            "--socket",
            &app_sock,
            "--pass-file",
            pass,
            "request",
            "--channel",
            "org.example.chat",
        ],
    );
    status("pending");

    let request_id = requested["request_id"].as_str().unwrap();
    run_json(
        bin,
        &[
            "apps",
            "--socket",
            ctrl,
            "approve",
            "--request-id",
            request_id,
            "--contact",
            peer["id"].as_str().unwrap(),
        ],
    );
    status("approved");

    run_json(
        bin,
        &[
            "apps",
            "--socket",
            ctrl,
            "revoke",
            "--request-id",
            request_id,
        ],
    );
    // The pass file is still there, but the node no longer knows the pass.
    status("none");
}
