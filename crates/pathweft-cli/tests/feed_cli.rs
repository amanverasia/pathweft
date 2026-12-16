//! End-to-end checks of `pathweft feed` against temporary directories and running nodes.
//! Run with: cargo test -p pathweft --test feed_cli -- --nocapture

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Dir(PathBuf);

impl Dir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pw-feed-cli-{label}-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn s(&self) -> &str {
        self.0.to_str().unwrap()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pathweft"))
        .args(args)
        .output()
        .unwrap()
}

fn ok(args: &[&str]) -> String {
    let out = run(args);
    assert!(
        out.status.success(),
        "{args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Run a command that must fail and return its stderr.
fn fail(args: &[&str]) -> String {
    let out = run(args);
    assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
    String::from_utf8(out.stderr).unwrap()
}

fn json(text: &str) -> Value {
    serde_json::from_str(text.trim()).unwrap()
}

fn is_lower_hex(text: &str) -> bool {
    !text.is_empty()
        && text.len().is_multiple_of(2)
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[test]
fn publish_follow_ingest_correct_retract_and_tamper() {
    let author = Dir::new("author");
    let reader = Dir::new("reader");
    let (a, r) = (author.s(), reader.s());

    let created = json(&ok(&["feed", "new", "--dir", a, "--name", "alice"]));
    let card = created["card"].as_str().unwrap().to_owned();
    let key = card.split('/').nth(2).unwrap().to_owned();
    assert_eq!(ok(&["feed", "card", "--dir", a]).trim(), card);
    assert!(fail(&["feed", "new", "--dir", a]).contains("already exists"));

    // A QR code is printed above the card text.
    let with_qr = ok(&["feed", "card", "--dir", a, "--qr"]);
    assert_eq!(with_qr.lines().last().unwrap(), card);
    assert!(with_qr.lines().count() > 2);

    ok(&["feed", "follow", "--dir", r, "--card", card.as_str()]);
    let listed = json(&ok(&["feed", "list", "--dir", r]));
    assert_eq!(listed[0]["key"], key.as_str());
    assert_eq!(listed[0]["name"], "alice");

    // Post, then ingest the exact hex into the reader directory.
    let hex1 = ok(&["feed", "post", "--dir", a, "--text", "hello there"])
        .trim()
        .to_owned();
    assert!(is_lower_hex(&hex1));
    let outcome = json(&ok(&["feed", "ingest", "--dir", r, "--hex", hex1.as_str()]));
    assert_eq!(outcome["outcome"], "Stored");
    let read = json(&ok(&["feed", "read", "--dir", r, "--key", key.as_str()]));
    assert_eq!(read["posts"][0]["text"], "hello there");
    assert_eq!(read["posts"][0]["corrected"], false);

    // Correction replaces the shown text.
    let hex2 = ok(&[
        "feed",
        "correct",
        "--dir",
        a,
        "--target",
        "1",
        "--text",
        "hello, fixed",
    ])
    .trim()
    .to_owned();
    let outcome = json(&ok(&["feed", "ingest", "--dir", r, "--hex", hex2.as_str()]));
    assert_eq!(outcome["outcome"], "Corrected");
    let read = json(&ok(&["feed", "read", "--dir", r, "--key", key.as_str()]));
    assert_eq!(read["posts"][0]["text"], "hello, fixed");
    assert_eq!(read["posts"][0]["corrected"], true);

    // Retraction hides the post, and a late copy of the original stays hidden.
    let hex3 = ok(&["feed", "retract", "--dir", a, "--target", "1"])
        .trim()
        .to_owned();
    let outcome = json(&ok(&["feed", "ingest", "--dir", r, "--hex", hex3.as_str()]));
    assert_eq!(outcome["outcome"], "Retracted");
    let read = json(&ok(&["feed", "read", "--dir", r, "--key", key.as_str()]));
    assert_eq!(read["posts"].as_array().unwrap().len(), 0);
    let late = json(&ok(&["feed", "ingest", "--dir", r, "--hex", hex1.as_str()]));
    assert_eq!(late["outcome"], "Ignored(Retracted)");

    // One changed hex digit is refused, and the saved follow file is untouched.
    let saved = fs::read(reader.file("following.json")).unwrap();
    let mut tampered = hex1.clone();
    let flipped = if tampered.as_bytes()[200] == b'0' {
        "1"
    } else {
        "0"
    };
    tampered.replace_range(200..201, flipped);
    let stderr = fail(&["feed", "ingest", "--dir", r, "--hex", tampered.as_str()]);
    assert!(stderr.contains("signature"), "unexpected error: {stderr}");
    assert_eq!(fs::read(reader.file("following.json")).unwrap(), saved);

    // Feed cards and contact cards never parse as each other.
    let identity = Dir::new("identity");
    let identity_file = identity.file("id.json");
    ok(&["identity", "new", "--out", identity_file.to_str().unwrap()]);
    let contact = ok(&[
        "contact",
        "card",
        "--identity",
        identity_file.to_str().unwrap(),
        "--no-qr",
    ])
    .trim()
    .to_owned();
    assert!(contact.starts_with("pathweft:contact/2/"));
    let stderr = fail(&["feed", "follow", "--dir", r, "--card", contact.as_str()]);
    assert!(
        stderr.contains("not a version 1 Pathweft feed card"),
        "{stderr}"
    );
    let stderr = fail(&["contact", "parse", card.as_str()]);
    assert!(stderr.contains("invalid contact card"), "{stderr}");
    let stderr = fail(&[
        "contact",
        "add",
        "--socket",
        identity.s(),
        "--peer",
        card.as_str(),
    ]);
    assert!(stderr.contains("invalid contact card"), "{stderr}");

    // Unfollowing removes the feed from the reader.
    ok(&["feed", "unfollow", "--dir", r, "--key", key.as_str()]);
    assert_eq!(
        json(&ok(&["feed", "list", "--dir", r])),
        Value::Array(vec![])
    );
}

#[test]
fn equivocation_is_reported_on_ingest_read_and_list() {
    let author = Dir::new("equivocal");
    let copy = Dir::new("equivocal-copy");
    let reader = Dir::new("equivocal-reader");
    let (a, c, r) = (author.s(), copy.s(), reader.s());
    let card = json(&ok(&["feed", "new", "--dir", a]))["card"]
        .as_str()
        .unwrap()
        .to_owned();
    let key = card.split('/').nth(2).unwrap().to_owned();
    // Two directories holding the same key and counter: both post number 1.
    fs::copy(author.file("feed.key"), copy.file("feed.key")).unwrap();
    fs::copy(author.file("feed.counter"), copy.file("feed.counter")).unwrap();
    let first = ok(&["feed", "post", "--dir", a, "--text", "one"])
        .trim()
        .to_owned();
    let second = ok(&["feed", "post", "--dir", c, "--text", "two"])
        .trim()
        .to_owned();
    ok(&["feed", "follow", "--dir", r, "--card", card.as_str()]);
    assert_eq!(
        json(&ok(&[
            "feed",
            "ingest",
            "--dir",
            r,
            "--hex",
            first.as_str()
        ]))["outcome"],
        "Stored"
    );
    let outcome = json(&ok(&[
        "feed",
        "ingest",
        "--dir",
        r,
        "--hex",
        second.as_str(),
    ]));
    assert_eq!(outcome["outcome"], "Conflict");
    assert!(
        outcome["warning"]
            .as_str()
            .unwrap()
            .contains("different bytes")
    );

    let out = run(&["feed", "read", "--dir", r, "--key", key.as_str()]);
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("WARNING") && stderr.contains("number 1"),
        "{stderr}"
    );
    let read = json(&String::from_utf8(out.stdout).unwrap());
    assert!(
        read["warning"]
            .as_str()
            .unwrap()
            .contains("may be compromised")
    );
    let listed = json(&ok(&["feed", "list", "--dir", r]));
    assert!(listed[0]["warning"].as_str().unwrap().contains("number 1"));
}

/// Short private directory under `/tmp` so Unix socket paths stay within length limits.
struct SocketDir(PathBuf);

impl SocketDir {
    fn new(label: &str) -> Self {
        let path = PathBuf::from(format!(
            "/tmp/pw-feed-sock-{label}-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ));
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for SocketDir {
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

fn wait_for_ready(socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let sock = socket.to_str().unwrap();
    while Instant::now() < deadline {
        if run(&["status", "--socket", sock]).status.success() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("node at {} did not become ready", socket.display());
}

fn start_feed_node(dir: &SocketDir, name: &str) -> (NodeProcess, PathBuf, PathBuf) {
    let identity = dir.path(&format!("{name}.id"));
    ok(&["identity", "new", "--out", identity.to_str().unwrap()]);
    let socket = dir.path(&format!("{name}.sock"));
    let feed_dir = dir.path(&format!("{name}-feeds"));
    let config = dir.path(&format!("{name}.json"));
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "name": name,
            "identity": identity,
            "control_socket": socket,
            "listen": "127.0.0.1:0",
            "feeds": { "dir": feed_dir }
        }))
        .unwrap(),
    )
    .unwrap();
    let child = NodeProcess(
        Command::new(env!("CARGO_BIN_EXE_pathweft"))
            .args(["node", "--config", config.to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_ready(&socket);
    (child, socket, feed_dir)
}

#[test]
fn socket_mode_new_card_and_ingest_work_against_running_nodes() {
    let dir = SocketDir::new("cli");
    let (_author_proc, author_sock, author_feeds) = start_feed_node(&dir, "author");
    let (_reader_proc, reader_sock, reader_feeds) = start_feed_node(&dir, "reader");
    let (a, r) = (author_sock.to_str().unwrap(), reader_sock.to_str().unwrap());
    let (a_dir, r_dir) = (
        author_feeds.to_str().unwrap(),
        reader_feeds.to_str().unwrap(),
    );

    // Before a feed key exists, `feed card --socket` fails with a clear message.
    let err = fail(&["feed", "card", "--socket", a]);
    assert!(err.contains("no feed key"), "{err}");

    // `--dir` refuses directories held by running nodes for `new`, `card` and `ingest`.
    for args in [
        vec!["feed", "new", "--dir", a_dir],
        vec!["feed", "card", "--dir", a_dir],
        vec!["feed", "ingest", "--dir", r_dir, "--hex", "00"],
    ] {
        let err = fail(&args);
        assert!(err.contains("holds this feed directory"), "{err}");
    }

    // Exactly one of `--dir` or `--socket` is required by clap for `new`, `card` and `ingest`.
    for args in [
        vec!["feed", "new"],
        vec!["feed", "new", "--dir", a_dir, "--socket", a],
        vec!["feed", "card"],
        vec!["feed", "card", "--dir", a_dir, "--socket", a],
        vec!["feed", "ingest", "--hex", "00"],
        vec![
            "feed", "ingest", "--dir", r_dir, "--socket", r, "--hex", "00",
        ],
    ] {
        fail(&args);
    }

    // `new`, duplicate refusal, and `card` (plain and `--qr`) over `--socket`.
    let created = json(&ok(&["feed", "new", "--socket", a, "--name", "alice"]));
    let card = created["card"].as_str().unwrap().to_owned();
    let key = card.split('/').nth(2).unwrap().to_owned();
    assert!(fail(&["feed", "new", "--socket", a]).contains("already exists"));
    assert_eq!(ok(&["feed", "card", "--socket", a]).trim(), card);
    let with_qr = ok(&["feed", "card", "--socket", a, "--qr"]);
    assert_eq!(with_qr.lines().last().unwrap(), card);
    assert!(with_qr.lines().count() > 2);

    ok(&["feed", "follow", "--socket", r, "--card", card.as_str()]);

    // Publish and ingest post 1 over `--socket`, then repeat as duplicate.
    let hex1 = ok(&["feed", "post", "--socket", a, "--text", "hello there"])
        .trim()
        .to_owned();
    assert!(is_lower_hex(&hex1));
    let outcome = json(&ok(&[
        "feed",
        "ingest",
        "--socket",
        r,
        "--hex",
        hex1.as_str(),
    ]));
    assert_eq!(outcome["outcome"], "Stored");
    assert!(outcome["warning"].is_null());
    let dup = json(&ok(&[
        "feed",
        "ingest",
        "--socket",
        r,
        "--hex",
        hex1.as_str(),
    ]));
    assert_eq!(dup["outcome"], "Duplicate");

    let read = json(&ok(&["feed", "read", "--socket", r, "--key", key.as_str()]));
    assert_eq!(read["posts"][0]["text"], "hello there");
    assert_eq!(read["posts"][0]["corrected"], false);

    // Correction over `--socket` replaces displayed text.
    let hex2 = ok(&[
        "feed",
        "correct",
        "--socket",
        a,
        "--target",
        "1",
        "--text",
        "hello, fixed",
    ])
    .trim()
    .to_owned();
    let outcome = json(&ok(&[
        "feed",
        "ingest",
        "--socket",
        r,
        "--hex",
        hex2.as_str(),
    ]));
    assert_eq!(outcome["outcome"], "Corrected");
    let read = json(&ok(&["feed", "read", "--socket", r, "--key", key.as_str()]));
    assert_eq!(read["posts"][0]["text"], "hello, fixed");
    assert_eq!(read["posts"][0]["corrected"], true);

    // Retraction over `--socket` hides the post and blocks a late copy of the original.
    let hex3 = ok(&["feed", "retract", "--socket", a, "--target", "1"])
        .trim()
        .to_owned();
    let outcome = json(&ok(&[
        "feed",
        "ingest",
        "--socket",
        r,
        "--hex",
        hex3.as_str(),
    ]));
    assert_eq!(outcome["outcome"], "Retracted");
    let read = json(&ok(&["feed", "read", "--socket", r, "--key", key.as_str()]));
    assert_eq!(read["posts"].as_array().unwrap().len(), 0);
    let late = json(&ok(&[
        "feed",
        "ingest",
        "--socket",
        r,
        "--hex",
        hex1.as_str(),
    ]));
    assert_eq!(late["outcome"], "Ignored(Retracted)");

    // Tampered hex is rejected by `ingest --socket`.
    let mut tampered = hex1;
    let flipped = if tampered.as_bytes()[200] == b'0' {
        "1"
    } else {
        "0"
    };
    tampered.replace_range(200..201, flipped);
    let err = fail(&["feed", "ingest", "--socket", r, "--hex", tampered.as_str()]);
    assert!(err.contains("signature"), "unexpected error: {err}");
}

#[test]
fn socket_mode_ingest_reports_equivocation() {
    let author = Dir::new("sock-equiv");
    let copy = Dir::new("sock-equiv-copy");
    let (a, c) = (author.s(), copy.s());
    let card = json(&ok(&["feed", "new", "--dir", a]))["card"]
        .as_str()
        .unwrap()
        .to_owned();
    let key = card.split('/').nth(2).unwrap().to_owned();
    fs::copy(author.file("feed.key"), copy.file("feed.key")).unwrap();
    fs::copy(author.file("feed.counter"), copy.file("feed.counter")).unwrap();
    let first = ok(&["feed", "post", "--dir", a, "--text", "one"])
        .trim()
        .to_owned();
    let second = ok(&["feed", "post", "--dir", c, "--text", "two"])
        .trim()
        .to_owned();

    let sock_dir = SocketDir::new("equiv");
    let (_reader_proc, reader_sock, _) = start_feed_node(&sock_dir, "reader");
    let r = reader_sock.to_str().unwrap();

    ok(&["feed", "follow", "--socket", r, "--card", card.as_str()]);
    assert_eq!(
        json(&ok(&[
            "feed",
            "ingest",
            "--socket",
            r,
            "--hex",
            first.as_str()
        ]))["outcome"],
        "Stored"
    );
    let outcome = json(&ok(&[
        "feed",
        "ingest",
        "--socket",
        r,
        "--hex",
        second.as_str(),
    ]));
    assert_eq!(outcome["outcome"], "Conflict");
    assert!(
        outcome["warning"]
            .as_str()
            .unwrap()
            .contains("different bytes")
    );

    let out = run(&["feed", "read", "--socket", r, "--key", key.as_str()]);
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("WARNING") && stderr.contains("number 1"),
        "{stderr}"
    );
    let read = json(&String::from_utf8(out.stdout).unwrap());
    assert!(
        read["warning"]
            .as_str()
            .unwrap()
            .contains("may be compromised")
    );
    let listed = json(&ok(&["feed", "list", "--socket", r]));
    assert!(listed[0]["warning"].as_str().unwrap().contains("number 1"));
}
