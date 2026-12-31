//! E-132 piece 5b: one saved-state marker beside the node stores.
use super::*;

fn config(peer: &Peer, contacts: &[PublicKey]) -> Config {
    serde_json::from_value(json!({
        "name": &peer.name,
        "identity": peer.dir.0.join("identity.json"),
        "control_socket": peer.dir.0.join("control.sock"),
        "listen": peer.addr,
        "contacts": contacts,
        "forward_secrecy": false,
    }))
    .unwrap()
}

fn write(path: &Path, owner: NodeId, bytes: &[u8]) {
    storage::write_private_state(path, owner, bytes, 4 * 1024 * 1024).unwrap();
}

async fn start(
    peer: &mut Peer,
    contacts: &[PublicKey],
    events: &Arc<Mutex<Vec<Value>>>,
) -> Result<Node> {
    let sink = events.clone();
    Node::start(
        config(peer, contacts),
        Arc::new(move |value| sink.lock().unwrap().push(value)),
    )
    .await
}

fn saved_state_events(events: &Arc<Mutex<Vec<Value>>>) -> Vec<Value> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event["event"] == "saved_state_started_fresh")
        .cloned()
        .collect()
}

fn marker(peer: &Peer) -> PathBuf {
    peer.dir.0.join("control.sock.format")
}

/// A folder as 0.3.29 left it: old-format stores, no marker.
fn old_stores(peer: &Peer) {
    let dir = &peer.dir.0;
    let owner = peer.id;
    std::fs::remove_file(marker(peer)).unwrap();
    write(
        &dir.join("control.sock.outbox.json"),
        owner,
        br#"{"version":15,"owner":"old","entries":[]}"#,
    );
    write(
        &dir.join("control.sock.inbox.json"),
        owner,
        br#"{"version":7,"owner":"old","messages":[],"forgotten":[]}"#,
    );
    write(
        &dir.join("control.sock.blocks.json"),
        owner,
        br#"{"version":1,"owner":"old","blocked":[]}"#,
    );
    write(
        &dir.join("control.sock.blocks-local.json"),
        owner,
        br#"{"owner":"old","local_only":[]}"#,
    );
    write(
        &dir.join("control.sock.mailbox.json"),
        owner,
        br#"{"version":2,"owner":"old"}"#,
    );
    write(
        &dir.join("control.sock.groupstate.json"),
        owner,
        br#"{"version":2,"owner":"old"}"#,
    );
    let sessions = dir.join("control.sock.sessions");
    std::fs::create_dir(&sessions).unwrap();
    std::fs::set_permissions(
        &sessions,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let contact = Identity::generate().unwrap();
    write(
        &sessions.join(format!("{}.json", contact.id())),
        owner,
        br#"{"version":6,"owner":"old"}"#,
    );
    let group = Identity::generate().unwrap().id();
    let groups = dir.join("control.sock.groups");
    std::fs::create_dir(&groups).unwrap();
    std::fs::set_permissions(&groups, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    write(
        &groups.join(format!("{group}.json")),
        owner,
        br#"{"version":1,"owner":"old"}"#,
    );
    let invite = dir.join(format!("control.sock.group-invite-{group}.json"));
    write(&invite, owner, br#"{"version":2,"group":"old"}"#);
    write(
        &storage::temporary_path(&invite, owner),
        owner,
        b"unfinished old stage",
    );
    let offer = dir.join(format!(
        "control.sock.group-offer-{group}-{}.json",
        Uuid::new_v4()
    ));
    write(&offer, owner, br#"{"version":2,"group":"old"}"#);
    // The identity files stay: the identity key and the mailbox identity.
    write(
        &dir.join("control.sock.mailbox-identity.json"),
        owner,
        b"mailbox identity",
    );
}

fn receive(node: &Node, owner: &Identity, friend: &Identity, text: &str) {
    let payload = Payload::Text {
        sent_at_ms: 0,
        reply: None,
        text: text.to_owned(),
    };
    let packet = friend.seal(owner.public_key(), payload).unwrap();
    let mut inbox = node.state.inbox.lock().unwrap();
    let saved = inbox.accept(owner, friend.public_key(), &packet, 1);
    assert!(matches!(saved.unwrap(), Acceptance::New { .. }));
}

#[tokio::test]
async fn old_stores_without_marker_start_fresh_keep_identity_and_emit_event_once() {
    let mut peer = Peer::new("clean");
    old_stores(&peer);
    let owner = storage::load_identity(&peer.dir.0.join("identity.json")).unwrap();
    let friend = Identity::generate().unwrap();
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let node = start(&mut peer, &[friend.public_key()], &events)
        .await
        .unwrap();
    let fresh = saved_state_events(&events);
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0]["details"], json!({}), "the event names nothing");
    assert_eq!(node.state.identity.id(), peer.id, "identity stays the same");
    assert_eq!(
        storage::load_identity(&peer.dir.0.join("identity.json"))
            .unwrap()
            .id(),
        peer.id
    );
    assert_eq!(
        std::fs::read_to_string(marker(&peer)).unwrap(),
        storage::SAVED_STATE_FORMAT.to_string()
    );
    assert_eq!(
        std::fs::read(peer.dir.0.join("control.sock.mailbox-identity.json")).unwrap(),
        b"mailbox identity"
    );
    for gone in [
        "control.sock.outbox.json",
        "control.sock.inbox.json",
        "control.sock.blocks.json",
        "control.sock.blocks-local.json",
        "control.sock.mailbox.json",
        "control.sock.groupstate.json",
    ] {
        assert!(!peer.dir.0.join(gone).exists(), "{gone} is gone");
    }
    assert!(!peer.dir.0.join("control.sock.sessions").exists());
    assert!(!peer.dir.0.join("control.sock.groups").exists());
    let invite_left = std::fs::read_dir(&peer.dir.0)
        .unwrap()
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().contains(".group-"));
    assert!(
        !invite_left,
        "group invite and offer stages and temporaries are gone"
    );
    receive(&node, &owner, &friend, "kept after fresh");
    node.shutdown().await.unwrap();

    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let node = start(&mut peer, &[friend.public_key()], &events)
        .await
        .unwrap();
    assert!(
        saved_state_events(&events).is_empty(),
        "second start emits no event"
    );
    assert_eq!(
        std::fs::read_to_string(marker(&peer)).unwrap(),
        storage::SAVED_STATE_FORMAT.to_string()
    );
    let page = node.personal_messages(Some(friend.id()), 0).unwrap();
    assert_eq!(page["messages"][0]["text"], "kept after fresh");
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_start_stopped_in_the_middle_ends_clean_next_time() {
    let mut peer = Peer::new("middle");
    old_stores(&peer);
    // The previous run deleted some stores and stopped before the marker was written.
    std::fs::remove_file(peer.dir.0.join("control.sock.outbox.json")).unwrap();
    std::fs::remove_dir_all(peer.dir.0.join("control.sock.groups")).unwrap();
    assert!(!marker(&peer).exists());
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let node = start(&mut peer, &[], &events).await.unwrap();
    assert_eq!(saved_state_events(&events).len(), 1);
    assert_eq!(
        std::fs::read_to_string(marker(&peer)).unwrap(),
        storage::SAVED_STATE_FORMAT.to_string()
    );
    assert!(!peer.dir.0.join("control.sock.inbox.json").exists());
    assert!(!peer.dir.0.join("control.sock.sessions").exists());
    assert_eq!(node.state.identity.id(), peer.id);
    node.shutdown().await.unwrap();

    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let node = start(&mut peer, &[], &events).await.unwrap();
    assert!(saved_state_events(&events).is_empty());
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_failed_deletion_stops_the_start_and_writes_no_marker() {
    use std::os::unix::fs::PermissionsExt;
    let mut peer = Peer::new("fail");
    let owner = peer.id;
    let dir = &peer.dir.0;
    std::fs::remove_file(marker(&peer)).unwrap();
    write(
        &dir.join("control.sock.outbox.json"),
        owner,
        br#"{"version":15,"owner":"old","entries":[]}"#,
    );
    let sessions = dir.join("control.sock.sessions");
    std::fs::create_dir(&sessions).unwrap();
    std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
    let locked = sessions.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("file"), b"kept").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let error = start(&mut peer, &[], &events)
        .await
        .err()
        .expect("deletion failure refuses to start");
    assert!(!error.to_string().is_empty());
    assert!(!marker(&peer).exists(), "no marker after a failed deletion");
    assert!(sessions.exists());
    assert!(saved_state_events(&events).is_empty());

    // Once the folder can be cleaned, the next start ends clean.
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let node = start(&mut peer, &[], &events).await.unwrap();
    assert_eq!(saved_state_events(&events).len(), 1);
    assert_eq!(
        std::fs::read_to_string(marker(&peer)).unwrap(),
        storage::SAVED_STATE_FORMAT.to_string()
    );
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_marker_with_an_unreadable_store_deletes_everything_without_reading() {
    let mut peer = Peer::new("garbage");
    let owner = peer.id;
    let dir = &peer.dir.0;
    std::fs::remove_file(marker(&peer)).unwrap();
    // One present-format store and one unreadable (garbage) store beside it.
    let outbox = dir.join("control.sock.outbox.json");
    let inbox = dir.join("control.sock.inbox.json");
    write(
        &outbox,
        owner,
        format!(
            r#"{{"version":{},"owner":"{owner}","entries":[]}}"#,
            storage::version::OUTBOX
        )
        .as_bytes(),
    );
    write(&inbox, owner, b"\xff not json at all {");
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let node = start(&mut peer, &[], &events).await.unwrap();
    assert_eq!(saved_state_events(&events).len(), 1);
    assert!(!outbox.exists(), "the present-format store goes too");
    assert!(!inbox.exists(), "the unreadable store is deleted");
    assert_eq!(
        std::fs::read_to_string(marker(&peer)).unwrap(),
        storage::SAVED_STATE_FORMAT.to_string()
    );
    assert_eq!(node.state.identity.id(), peer.id);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn internet_links_journal_and_named_stopped_file_go_but_settings_and_forgotten_stay() {
    let peer = Peer::new("internet");
    let owner = peer.id;
    let dir = &peer.dir.0;
    let internet = dir.join("internet");
    std::fs::create_dir_all(internet.join("auth").join("owner")).unwrap();
    std::fs::create_dir_all(internet.join("journal").join("owner")).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&internet, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(
        internet.join("auth").join("owner").join("authorization"),
        b"old",
    )
    .unwrap();
    std::fs::write(internet.join("journal").join("owner").join("work"), b"old").unwrap();
    write(
        &internet.join("settings.json"),
        owner,
        br#"{"version":1,"enabled":true,"enrolled":true}"#,
    );
    write(&internet.join("forgotten"), owner, b"");
    let person = Identity::generate().unwrap().public_key();
    let stopped = serde_json::to_vec(&vec![person]).unwrap();
    write(&internet.join("setup-stopped.json"), owner, &stopped);
    write(&internet.join("setup-stopped.json.tmp"), owner, &stopped);
    std::fs::remove_file(marker(&peer)).unwrap();
    assert!(storage::start_fresh_node_stores(&dir.join("control.sock"), owner).unwrap());
    assert!(!internet.join("auth").exists());
    assert!(!internet.join("journal").exists());
    assert!(!internet.join("setup-stopped.json").exists());
    assert!(!internet.join("setup-stopped.json.tmp").exists());
    assert!(
        internet.join("settings.json").exists(),
        "internet settings stay"
    );
    assert!(
        internet.join("forgotten").exists(),
        "the forgotten mark stays"
    );

    // An empty stopped list also goes with the same step.
    write(&internet.join("setup-stopped.json"), owner, b"[]");
    std::fs::remove_file(marker(&peer)).unwrap();
    assert!(storage::start_fresh_node_stores(&dir.join("control.sock"), owner).unwrap());
    assert!(!internet.join("setup-stopped.json").exists());
    assert!(internet.join("settings.json").exists());
}

#[tokio::test]
async fn damaged_present_format_sessions_and_blocks_still_refuse() {
    let mut peer = Peer::new("damaged");
    let owner = peer.id;
    let control = peer.dir.0.join("control.sock");
    std::fs::remove_file(marker(&peer)).unwrap();
    assert!(!storage::start_fresh_node_stores(&control, owner).unwrap());
    assert_eq!(
        std::fs::read_to_string(marker(&peer)).unwrap(),
        storage::SAVED_STATE_FORMAT.to_string()
    );

    // A present-format sessions file with bad content is refused and kept.
    let contact = Identity::generate().unwrap().id();
    let sessions_dir = peer.dir.0.join("control.sock.sessions");
    std::fs::create_dir(&sessions_dir).unwrap();
    std::fs::set_permissions(
        &sessions_dir,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let session_path = sessions_dir.join(format!("{contact}.json"));
    let damaged = format!(
        r#"{{"version":{},"owner":"{owner}","active":99,"sessions":[],"seen_eks":[]}}"#,
        storage::version::SESSIONS
    );
    write(&session_path, owner, damaged.as_bytes());
    let store = SessionStore::open(sessions_dir.clone(), owner, MAX_CONTACTS).unwrap();
    assert!(
        store.list(contact).await.is_err(),
        "damaged sessions file is refused"
    );
    assert_eq!(std::fs::read_to_string(&session_path).unwrap(), damaged);

    // A damaged present-format block list refuses the start and is preserved untouched.
    let blocks_path = peer.dir.0.join("control.sock.blocks.json");
    let bad = format!(
        r#"{{"version":{},"owner":"{owner}","blocked":["#,
        storage::version::BLOCKS
    );
    write(&blocks_path, owner, bad.as_bytes());
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let error = start(&mut peer, &[], &events)
        .await
        .err()
        .expect("damaged block list refuses start");
    assert!(!error.to_string().is_empty());
    assert_eq!(std::fs::read_to_string(&blocks_path).unwrap(), bad);
    assert_eq!(
        std::fs::read_to_string(marker(&peer)).unwrap(),
        storage::SAVED_STATE_FORMAT.to_string()
    );
    assert!(saved_state_events(&events).is_empty());
}
