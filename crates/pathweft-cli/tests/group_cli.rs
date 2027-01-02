use pathweft_core::group::{Event, EventBody};
use pathweft_core::{ContactCard, Identity, PublicKey};
use pathweft_node::{Config, EventSink, Node, storage};
use serde_json::{Value, json};
use std::{
    net::{Ipv4Addr, SocketAddr, TcpListener},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pw-group-{}", Uuid::new_v4().simple()));
        storage::private_directory(&path).unwrap();
        Self(path)
    }

    fn config(&self, identity: &Identity, contact: PublicKey) -> Value {
        let path = self.0.join(Uuid::new_v4().to_string());
        storage::save_identity(&path, identity).unwrap();
        storage::start_fresh_node_stores(&self.0.join("control"), identity.id()).unwrap();
        json!({
            "name": "test",
            "identity": path,
            "control_socket": self.0.join("control"),
            "listen": SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            "contacts": [contact],
        })
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn start(config: &Value, events: &Arc<Mutex<Vec<Value>>>) -> Node {
    let config: Config = serde_json::from_value(config.clone()).unwrap();
    let events = Arc::clone(events);
    let sink: EventSink = Arc::new(move |event| events.lock().unwrap().push(event));
    Node::start(config, sink).await.unwrap()
}

fn group(socket: &Path, args: &[&str]) -> Value {
    let started = std::time::Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_pathweft"))
        .args(["group", "--socket"])
        .arg(socket)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?} failed after {:?}: {}",
        args.first(),
        started.elapsed(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn node_status(socket: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_pathweft"))
        .args(["status", "--socket"])
        .arg(socket)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "status: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn free_loopback_addr() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

/// `group show` without the fields that describe the local node (its group places, its routes,
/// and the invitations it holds), so two nodes can be compared on the group they share.
fn shared_show(socket: &Path, id: &str) -> Value {
    let mut state = group(socket, &["show", id]);
    let object = state.as_object_mut().unwrap();
    for key in [
        "capacity",
        "invitations",
        "members_without_route",
        "owner_added_back",
        "owner_returned_by",
    ] {
        object.remove(key);
    }
    for member in object["members"].as_array_mut().unwrap() {
        member.as_object_mut().unwrap().remove("exchange");
    }
    state
}

fn transfer(source: &Path, destination: &Path, group_id: &str, contact: &str) {
    let exported = group(source, &["export", group_id]);
    let rows = exported["events"].as_array().unwrap();
    for events in rows.chunks(3) {
        let mut args = vec!["ingest", group_id, contact];
        args.extend(events.iter().map(|event| event.as_str().unwrap()));
        group(destination, &args);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn group_commands_transfer_and_restart_without_repeating_reports() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let a_id = a.id().to_string();
    let b_id = b.id().to_string();
    let a_dir = Directory::new();
    let b_dir = Directory::new();
    let a_config = a_dir.config(&a, b.public_key());
    let b_config = b_dir.config(&b, a.public_key());
    let a_socket = a_dir.0.join("control");
    let b_socket = b_dir.0.join("control");
    let events = Arc::new(Mutex::new(Vec::new()));
    let a_node = start(&a_config, &events).await;
    let b_node = start(&b_config, &events).await;

    let created = group(&a_socket, &["create", "Test team", "example.team"]);
    let id = created["group"].as_str().unwrap();
    assert_eq!(
        group(&a_socket, &["list"])["groups"],
        json!([{"group":id,"name":"Test team","owner_is_member":true,
            "key_changes_pending":0,"missing":0}])
    );
    group(&a_socket, &["add", id, &b_id, "--label", "second"]);
    group(&a_socket, &["promote", id, &b_id]);
    group(&a_socket, &["demote", id, &b_id]);
    group(&a_socket, &["remove", id, &b_id]);
    group(&a_socket, &["add", id, &b_id, "--label", "returning"]);

    transfer(&a_socket, &b_socket, id, &a_id);
    assert_eq!(group(&a_socket, &["show", id])["owner_added_back"], false);
    assert_eq!(group(&b_socket, &["show", id])["owner_added_back"], true);
    assert!(group(&a_socket, &["show", id])["owner_returned_by"].is_null());
    assert_eq!(group(&b_socket, &["show", id])["owner_returned_by"], a_id);
    let a_state = shared_show(&a_socket, id);
    assert_eq!(a_state, shared_show(&b_socket, id));
    let member = a_state["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["member"] == b_id)
        .unwrap();
    assert_eq!(member["role"], "member");
    assert_eq!(member["label"], "returning");
    assert_eq!(member["introduced_by"], a_id);
    assert!(member["add_event_id"].is_string());

    group(&b_socket, &["leave", id]);
    transfer(&b_socket, &a_socket, id, &b_id);
    let state = shared_show(&a_socket, id);
    let mut left = state.clone();
    left["owner_is_member"] = json!(false);
    assert_eq!(left, shared_show(&b_socket, id));
    assert_eq!(
        group(&b_socket, &["list"])["groups"],
        json!([{"group":id,"name":"Test team","owner_is_member":false,
            "key_changes_pending":0,"missing":0}])
    );
    assert_eq!(state["members"].as_array().unwrap().len(), 1);
    assert_eq!(state["counts"]["accepted"], 7);
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|row| row["event"] == "member_removed")
    );

    b_node.shutdown().await.unwrap();
    events.lock().unwrap().clear();
    let b_node = start(&b_config, &events).await;
    transfer(&a_socket, &b_socket, id, &a_id);
    assert_eq!(left, shared_show(&b_socket, id));
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .all(|row| row["details"]["group"] != id)
    );
    b_node.shutdown().await.unwrap();
    a_node.shutdown().await.unwrap();
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn group_replace_signs_the_full_bundle_and_preserves_the_role_on_restart() {
    let owner = Identity::generate().unwrap();
    let old = Identity::generate().unwrap();
    let new = Identity::generate().unwrap();
    let old_id = old.id().to_string();
    let new_id = new.id().to_string();
    let new_card = ContactCard::new(new.public_key(), None)
        .unwrap()
        .to_string();
    let dir = Directory::new();
    let config = dir.config(&owner, old.public_key());
    let socket = dir.0.join("control");
    let notices = Arc::new(Mutex::new(Vec::new()));
    let node = start(&config, &notices).await;
    let mut groups = Vec::new();
    for role in ["member", "admin"] {
        let created = group(&socket, &["create", role, "example.team"]);
        let id = created["group"].as_str().unwrap();
        group(&socket, &["add", id, &old_id, "--label", "teammate"]);
        if role == "admin" {
            group(&socket, &["promote", id, &old_id]);
        }
        let before = group(&socket, &["export", id]);
        for (target, card) in [
            (old_id.clone(), "invalid".to_owned()),
            (owner.id().to_string(), new_card.clone()),
            (new_id.clone(), new_card.clone()),
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_pathweft"))
                .args(["group", "--socket"])
                .arg(&socket)
                .args(["replace", id, &target, &card])
                .output()
                .unwrap();
            assert!(!output.status.success());
            assert_eq!(group(&socket, &["export", id]), before);
        }
        let replaced = group(&socket, &["replace", id, &old_id, &new_card]);
        let after = group(&socket, &["export", id]);
        let bundle: Vec<_> = after["events"].as_array().unwrap()
            [before["events"].as_array().unwrap().len()..]
            .iter()
            .map(|row| {
                let hex = row.as_str().unwrap();
                let wire: Vec<_> = (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                    .collect();
                Event::decode(&wire).unwrap()
            })
            .collect();
        assert_eq!(bundle.len(), if role == "admin" { 3 } else { 2 });
        assert!(bundle.iter().all(|event| event.verify(&owner.public_key())));
        assert_eq!(bundle[0].body(), &EventBody::Remove(old.id()));
        assert_eq!(
            bundle[1].body(),
            &EventBody::Add {
                identity: new.public_key(),
                replaces: Some(old.id()),
                label: "teammate".into(),
            }
        );
        if role == "admin" {
            assert_eq!(bundle[2].body(), &EventBody::Promote(new.id()));
        }
        assert!(
            bundle
                .windows(2)
                .all(|pair| pair[1].parents() == [pair[0].id()])
        );
        assert_eq!(
            replaced["events"],
            json!(
                bundle
                    .iter()
                    .map(|event| hex_of(&event.id()))
                    .collect::<Vec<_>>()
            )
        );
        let keys = group(&socket, &["keys", id]);
        assert_eq!(keys["keys"][0]["event"], replaced["events"][1]);
        assert_eq!(keys["keys"][0]["state"], "approved");
        assert_eq!(keys["keys"][0]["old"], old_id);
        assert_eq!(keys["keys"][0]["new"], new_id);
        groups.push((id.to_owned(), role, replaced["events"][1].clone()));
    }
    node.shutdown().await.unwrap();
    let node = start(&config, &notices).await;
    for (id, role, event) in groups {
        let state = group(&socket, &["show", &id]);
        let members = state["members"].as_array().unwrap();
        assert!(members.iter().all(|row| row["member"] != old_id));
        let replacement = members.iter().find(|row| row["member"] == new_id).unwrap();
        assert_eq!(replacement["role"], role);
        let keys = group(&socket, &["keys", &id]);
        assert_eq!(keys["keys"][0]["event"], event);
        assert_eq!(keys["keys"][0]["state"], "approved");
    }
    node.shutdown().await.unwrap();
}

/// A signed log written by `author`: it creates the group, adds `owner`, then twice adds a
/// member, removes them and adds a replacement (the key-change bundle of the membership spec).
/// Returns the group ID, the hex copies in order, the two (old, new, add event) triples.
type Replacement = (String, String, String);

fn replacement_log(author: &Identity, owner: &Identity) -> (String, Vec<String>, Vec<Replacement>) {
    let sign = |parents: &[[u8; 32]], group: [u8; 32], body: EventBody| {
        Event::sign(author, group, parents, body).unwrap()
    };
    let create = sign(
        &[],
        [0; 32],
        EventBody::Create {
            name: "Keys".into(),
            channel: "example.team".parse().unwrap(),
            creator_identity: author.public_key(),
            nonce: [3; 16],
        },
    );
    let group = create.id();
    let mut events = vec![create];
    let mut tip = group;
    let mut push = |body: EventBody, events: &mut Vec<Event>| {
        let event = sign(&[tip], group, body);
        tip = event.id();
        events.push(event);
        tip
    };
    push(
        EventBody::Add {
            identity: owner.public_key(),
            replaces: None,
            label: "me".into(),
        },
        &mut events,
    );
    let mut replacements = Vec::new();
    for (old, new) in [(10_u8, 11_u8), (20, 21)] {
        let (old, new) = (
            Identity::from_seed([old; 32]).unwrap(),
            Identity::from_seed([new; 32]).unwrap(),
        );
        push(
            EventBody::Add {
                identity: old.public_key(),
                replaces: None,
                label: "old".into(),
            },
            &mut events,
        );
        push(EventBody::Remove(old.id()), &mut events);
        let add = push(
            EventBody::Add {
                identity: new.public_key(),
                replaces: Some(old.id()),
                label: "new".into(),
            },
            &mut events,
        );
        replacements.push((old.id().to_string(), new.id().to_string(), hex_of(&add)));
    }
    (
        hex_of(&group),
        events.iter().map(|event| hex_of(event.wire())).collect(),
        replacements,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn group_keys_lists_approves_and_rejects_exact_introductions_and_survives_a_restart() {
    let author = Identity::generate().unwrap();
    let owner = Identity::generate().unwrap();
    let dir = Directory::new();
    let config = dir.config(&owner, author.public_key());
    let socket = dir.0.join("control");
    let events = Arc::new(Mutex::new(Vec::new()));
    let node = start(&config, &events).await;
    let (id, copies, replacements) = replacement_log(&author, &owner);
    for chunk in copies.chunks(3) {
        let author_id = author.id().to_string();
        let mut args = vec!["ingest", id.as_str(), author_id.as_str()];
        args.extend(chunk.iter().map(String::as_str));
        group(&socket, &args);
    }
    // Both replacements wait for the owner.
    let listed = group(&socket, &["keys"]);
    let rows = listed["keys"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (old, new, event) in &replacements {
        let row = rows.iter().find(|row| row["new"] == *new).unwrap();
        assert_eq!(row["old"], *old);
        assert_eq!(row["event"], *event);
        assert_eq!(row["state"], "pending");
        assert_eq!(row["introduced_by"], author.id().to_string());
        assert_eq!(row["old_blocked"], false);
        assert_eq!(row["new_blocked"], false);
    }
    assert_eq!(group(&socket, &["keys", &id])["keys"], listed["keys"]);
    assert_eq!(group(&socket, &["show", &id])["key_changes"]["pending"], 2);

    let (old, new, event) = &replacements[0];
    let approved = group(&socket, &["keys", "approve", &id, old, new, event]);
    assert_eq!(approved["key"]["state"], "approved");
    let (old2, new2, event2) = &replacements[1];
    let rejected = group(&socket, &["keys", "reject", &id, old2, new2, event2]);
    assert_eq!(rejected["key"]["state"], "rejected");
    // An inexact name is refused.
    let refused = Command::new(env!("CARGO_BIN_EXE_pathweft"))
        .args(["group", "--socket"])
        .arg(&socket)
        .args(["keys", "approve", &id, old, new2, event])
        .output()
        .unwrap();
    assert!(!refused.status.success());

    let shown = group(&socket, &["show", &id]);
    assert_eq!(shown["key_changes"]["approved"], 1);
    assert_eq!(shown["key_changes"]["rejected"], 1);
    assert_eq!(shown["key_changes"]["pending"], 0);
    // The contact book was not touched: the owner has no new contact.
    assert_eq!(node.status()["group_state"]["keys"]["group_only_peers"], 2);

    // A restart keeps both decisions and asks nothing again.
    node.shutdown().await.unwrap();
    events.lock().unwrap().clear();
    let node = start(&config, &events).await;
    for chunk in copies.chunks(3) {
        let author_id = author.id().to_string();
        let mut args = vec!["ingest", id.as_str(), author_id.as_str()];
        args.extend(chunk.iter().map(String::as_str));
        group(&socket, &args);
    }
    let after = group(&socket, &["keys"]);
    let state_of = |new: &str| {
        after["keys"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["new"] == new)
            .unwrap()["state"]
            .clone()
    };
    assert_eq!(state_of(new), "approved");
    assert_eq!(state_of(new2), "rejected");
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .all(|row| row["event"] != "key_changed_pending")
    );
    assert_eq!(group(&socket, &["list"])["admission"]["files"], 1);
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn group_list_and_invitation_rows_carry_the_name_add_event_and_refused_count() {
    let admin = Identity::generate().unwrap();
    let recipient = Identity::generate().unwrap();
    let admin_dir = Directory::new();
    let recipient_dir = Directory::new();
    let admin_identity = admin_dir.0.join("admin.json");
    let recipient_identity = recipient_dir.0.join("recipient.json");
    storage::save_identity(&admin_identity, &admin).unwrap();
    storage::save_identity(&recipient_identity, &recipient).unwrap();
    let admin_socket = admin_dir.0.join("control");
    let recipient_socket = recipient_dir.0.join("control");
    let admin_addr = free_loopback_addr();
    let recipient_addr = free_loopback_addr();
    let config = |name: &str,
                  identity: &Path,
                  socket: &Path,
                  listen: SocketAddr,
                  peer: &Identity,
                  peer_addr: SocketAddr| {
        json!({
            "name": name,
            "identity": identity,
            "control_socket": socket,
            "listen": listen,
            "relay": true,
            "contacts": [peer.public_key()],
            "routes": [{
                "destination": peer.id(),
                "via": peer_addr,
                "expected_peer": peer.public_key(),
            }],
            "forward_secrecy": false,
        })
    };
    let admin_config = config(
        "admin",
        &admin_identity,
        &admin_socket,
        admin_addr,
        &recipient,
        recipient_addr,
    );
    let recipient_config = config(
        "recipient",
        &recipient_identity,
        &recipient_socket,
        recipient_addr,
        &admin,
        admin_addr,
    );
    // An old store with the removed D-38 cutoff still opens; the cutoff is ignored, so the
    // short offer is admitted as a normal open invitation (E-143).
    let future = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 2 * 24 * 60 * 60 * 1000;
    let store_path = recipient_dir.0.join("control.groupstate.json");
    storage::start_fresh_node_stores(&recipient_socket, recipient.id()).unwrap();
    let store = serde_json::to_vec(&json!({
        "version": 3,
        "owner": recipient.id(),
        "reservations": {},
        "decisions": [],
        "closed_cutoff_ms": future,
    }))
    .unwrap();
    std::fs::write(&store_path, store).unwrap();
    std::fs::set_permissions(&store_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let admin_node = start(&admin_config, &events).await;
    let recipient_node = start(&recipient_config, &events).await;

    let created = group(&admin_socket, &["create", "CLI group", "example.team"]);
    let id = created["group"].as_str().unwrap();
    assert_eq!(
        group(&admin_socket, &["list"])["groups"],
        json!([{"group":id,"name":"CLI group","owner_is_member":true,
            "key_changes_pending":0,"missing":0}])
    );
    let output = Command::new(env!("CARGO_BIN_EXE_pathweft"))
        .args(["group", "--socket"])
        .arg(&admin_socket)
        .args([
            "invite",
            id,
            "--contact",
            &recipient.id().to_string(),
            "--lifetime-ms",
            "1800000",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "invite: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .starts_with("PGI1")
    );
    let rows = group(&admin_socket, &["invitations"]);
    let row = rows["invitations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["group"] == id)
        .expect("the staged invitation is listed");
    let add_event_id = row["add_event_id"]
        .as_str()
        .expect("add_event_id is a string");
    assert_eq!(add_event_id.len(), 64);
    assert!(
        add_event_id
            .bytes()
            .all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'))
    );
    let status = node_status(&recipient_socket);
    let counts = status["group_invitations"].clone();
    assert_eq!(counts["refused"], 0, "{counts}");
    assert_eq!(counts["inbound"], 1, "{counts}");
    assert!(!counts.to_string().contains(&admin.id().to_string()));
    let recipient_rows = group(&recipient_socket, &["invitations"]);
    assert_eq!(
        recipient_rows["invitations"].as_array().unwrap().len(),
        1,
        "{recipient_rows}"
    );
    assert_eq!(recipient_rows["refused"], 0);
    recipient_node.shutdown().await.unwrap();
    admin_node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn group_forget_frees_the_place_and_a_restart_loads_the_key_state_in_the_background() {
    let owner = Identity::generate().unwrap();
    let other = Identity::generate().unwrap();
    let dir = Directory::new();
    let config = dir.config(&owner, other.public_key());
    let socket = dir.0.join("control");
    let events = Arc::new(Mutex::new(Vec::new()));
    let node = start(&config, &events).await;
    let first = group(&socket, &["create", "One", "example.team"])["group"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = group(&socket, &["create", "Two", "example.team"])["group"]
        .as_str()
        .unwrap()
        .to_owned();
    node.shutdown().await.unwrap();

    // After a restart the node loads every group's key state in the background: the status
    // reaches two checked groups without any group request.
    let node = start(&config, &events).await;
    let mut waited = 0;
    while node.status()["group_state"]["keys"]["groups_checked"] != 2 {
        assert!(waited < 200, "the key state was not loaded");
        waited += 1;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // `group forget` deletes one group and frees its place; the other is untouched.
    let forgotten = group(&socket, &["forget", &first]);
    assert_eq!(forgotten["group"], first);
    assert_eq!(forgotten["forgotten"], true);
    assert_eq!(forgotten["files"], 1);
    let listed = group(&socket, &["list"]);
    assert_eq!(listed["admission"]["files"], 1);
    let groups = listed["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["group"], second);
    // A group that is gone cannot be forgotten again.
    let again = Command::new(env!("CARGO_BIN_EXE_pathweft"))
        .args(["group", "--socket"])
        .arg(&socket)
        .args(["forget", &first])
        .output()
        .unwrap();
    assert!(!again.status.success());
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|row| row["event"] == "group_forgotten" && row["details"]["group"] == first)
    );
    node.shutdown().await.unwrap();
}
