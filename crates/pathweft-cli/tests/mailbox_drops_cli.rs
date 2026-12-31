use pathweft_core::{Identity, NodeId};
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

fn base64_no_pad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 15) << 2) | (b2 >> 6)) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 63) as usize] as char);
        }
    }
    out
}

fn compact_target(relay: &pathweft_node::MailboxRelay, label: Uuid) -> String {
    let mut data = Vec::new();
    data.extend_from_slice(&relay.public_key.to_bytes());
    data.extend_from_slice(label.as_bytes());
    data.extend_from_slice(&[127, 0, 0, 1]);
    data.extend_from_slice(&65535_u16.to_be_bytes());
    base64_no_pad(&data)
}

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
fn a_full_drop_off_store_is_listed_through_the_control_socket_and_the_cli() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("drops-cli");
    let me_key = dir.0.join("me.key");
    let me = create_identity(bin, &me_key);
    let me_sock = dir.0.join("m.sock");
    let me_cfg = dir.0.join("me.json");
    // The store a node can hold at most: 256 entries with a loopback relay address, written
    // before the node starts. Unpaged, this list does not fit the 32 KiB reply frame.
    let mut records = Vec::new();
    let mut contacts = Vec::new();
    for _ in 0..256 {
        let contact = Identity::generate().unwrap().id();
        let relay = pathweft_node::MailboxRelay {
            address: Some("127.0.0.1:65535".parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        };
        let label = Uuid::new_v4();
        contacts.push(contact.to_string());
        records.push(json!([contact, compact_target(&relay, label), null, false]));
    }
    records.sort_by_key(|row| row[0].as_str().unwrap().to_owned());
    contacts.sort();
    let owner: NodeId = me["id"].as_str().unwrap().parse().unwrap();
    pathweft_node::storage::start_fresh_node_stores(&me_sock, owner).unwrap();
    let store = dir.0.join("m.sock.mailbox-drops.json");
    fs::write(
        &store,
        serde_json::to_vec(&json!({
            "version": 4,
            "owner": me["id"],
            "ordering_lost": false,
            "records": records,
        }))
        .unwrap(),
    )
    .unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(
        &me_cfg,
        serde_json::to_vec(&json!({
            "name": "me", "identity": me_key, "control_socket": me_sock,
            "listen": free_loopback_addr(),
        }))
        .unwrap(),
    )
    .unwrap();
    let mut node = NodeProcess::spawn(bin, &me_cfg);
    wait_for_ready(bin, &me_sock);

    let listed = run_json(
        bin,
        &[
            "mailbox",
            "drop",
            "list",
            "--socket",
            me_sock.to_str().unwrap(),
        ],
    );
    let got: Vec<&str> = listed["drops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["contact"].as_str().unwrap())
        .collect();
    assert_eq!(got, contacts, "every entry once, in contact order");
    assert!(listed.get("next").is_none());
    node.stop();
}

#[test]
fn contact_mailbox_owner_controls() {
    let bin = env!("CARGO_BIN_EXE_pathweft");
    let dir = TempDir::new("contact-mailbox-cli");
    let identity = dir.0.join("identity");
    create_identity(bin, &identity);
    let socket = dir.0.join("control");
    let config = dir.0.join("config");
    let peer = Identity::generate().unwrap();
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "name": "mailbox-owner", "identity": identity, "control_socket": socket,
            "listen": free_loopback_addr(), "contacts": [peer.public_key()],
        }))
        .unwrap(),
    )
    .unwrap();
    let mut node = NodeProcess::spawn(bin, &config);
    wait_for_ready(bin, &socket);
    let id = peer.id().to_string();
    let args = |command| {
        [
            "mailbox",
            "drop",
            command,
            "--socket",
            socket.to_str().unwrap(),
            "--contact",
            &id,
        ]
    };
    assert_eq!(run_json(bin, &args("status"))["state"], "unset");
    assert_eq!(run_json(bin, &args("clear"))["cleared"], true);
    assert_eq!(run_json(bin, &args("status"))["state"], "suppressed");
    assert_eq!(run_json(bin, &args("automatic"))["state"], "unset");
    assert_eq!(run_json(bin, &args("manual-only"))["state"], "manual_only");
    assert!(!run_cli(bin, &args("automatic")).0);
    assert!(!run_cli(bin, &args("retry")).0);
    node.stop();
}
