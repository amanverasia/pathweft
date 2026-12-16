//! `pathweft identity` and `pathweft contact` checks (identity v2) against temporary directories.

use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    process::{Command, Output},
};
use uuid::Uuid;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pw-identity-cli-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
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

fn fail(args: &[&str]) -> String {
    let out = run(args);
    assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
    String::from_utf8(out.stderr).unwrap()
}

const OLD_IDENTITY: &str = r#"{"version":1,"secret_key":"0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20"}"#;
const OLD_KEY: &str = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";

fn write_private(path: &std::path::Path, text: &str) {
    use std::io::Write;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

#[test]
fn new_identities_are_two_key_and_cards_and_codes_use_them() {
    let dir = Dir::new();
    let a = dir.0.join("a.key");
    let b = dir.0.join("b.key");
    let shown: Value =
        serde_json::from_str(ok(&["identity", "new", "--out", a.to_str().unwrap()]).trim())
            .unwrap();
    assert_eq!(shown["public_key"].as_str().unwrap().len(), 128);
    assert_eq!(shown["id"].as_str().unwrap().len(), 64);
    ok(&["identity", "new", "--out", b.to_str().unwrap()]);
    let text = fs::read_to_string(&a).unwrap();
    assert!(text.starts_with(r#"{"version":2,"seed":""#), "{text}");

    let card = ok(&[
        "contact",
        "card",
        "--identity",
        b.to_str().unwrap(),
        "--name",
        "bob",
        "--no-qr",
    ])
    .trim()
    .to_owned();
    assert!(card.starts_with("pathweft:contact/2/"));
    let parsed: Value =
        serde_json::from_str(ok(&["contact", "parse", card.as_str()]).trim()).unwrap();
    assert_eq!(parsed["public_key"].as_str().unwrap().len(), 128);
    let code = ok(&[
        "contact",
        "code",
        "--identity",
        a.to_str().unwrap(),
        "--peer",
        card.as_str(),
    ]);
    assert_eq!(code.trim().split(' ').count(), 6);

    // Old cards and old 64-hex keys get the specific migration messages.
    let old_card = format!("pathweft:contact/1/{OLD_KEY}/89cc/alice");
    let stderr = fail(&["contact", "parse", old_card.as_str()]);
    assert!(
        stderr.contains("version 1 cards are no longer accepted; ask the person for a new card"),
        "{stderr}"
    );
    let stderr = fail(&[
        "contact",
        "code",
        "--identity",
        a.to_str().unwrap(),
        "--peer",
        OLD_KEY,
    ]);
    assert!(
        stderr.contains("public keys are now 128 hex characters"),
        "{stderr}"
    );
}

#[test]
fn archive_old_moves_old_identity_and_state_and_leaves_a_clean_start() {
    let dir = Dir::new();
    let state = dir.0.join("state");
    fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
    let old = state.join("identity.key");
    write_private(&old, OLD_IDENTITY);
    write_private(&state.join("control.sock.inbox.json"), "{}");
    write_private(&state.join("control.sock.outbox.json"), "{}");

    let stderr = fail(&["identity", "show", "--identity", old.to_str().unwrap()]);
    assert!(
        stderr.contains("old single-key identity: create a new one with `pathweft identity new`"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(&old).unwrap(), OLD_IDENTITY);

    let out: Value = serde_json::from_str(
        ok(&["identity", "archive-old", "--dir", state.to_str().unwrap()]).trim(),
    )
    .unwrap();
    let archive = PathBuf::from(out["archived_to"].as_str().unwrap());
    assert!(
        archive
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("old-identity-")
    );
    assert_eq!(
        fs::read_to_string(archive.join("identity.key")).unwrap(),
        OLD_IDENTITY
    );
    assert!(archive.join("control.sock.inbox.json").exists());
    assert!(archive.join("control.sock.outbox.json").exists());
    assert!(!old.exists() && !state.join("control.sock.inbox.json").exists());

    // Now a new identity can be created in the same place, and nothing more is archived.
    ok(&["identity", "new", "--out", old.to_str().unwrap()]);
    assert!(
        fail(&["identity", "archive-old", "--dir", state.to_str().unwrap()])
            .contains("current identity")
    );
}
