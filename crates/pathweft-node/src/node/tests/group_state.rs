//! E-7 part 2c, steps 1 and 2 at the node: the group-file limit through the owner requests, the
//! reservations reconciled at start, and the group state in status.
use super::*;
use crate::groups::Operation;
use pathweft_core::group::{Event, EventBody};

fn folder() -> TestDirectory {
    let directory = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
    storage::private_directory(&directory.0).unwrap();
    storage::save_identity(
        &directory.0.join("identity.json"),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    directory
}

fn config(directory: &TestDirectory) -> Config {
    Config {
        name: "node".into(),
        identity: directory.0.join("identity.json"),
        control_socket: directory.0.join("control.sock"),
        listen: default_listen(),
        relay: true,
        contacts: Vec::new(),
        routes: Vec::new(),
        links: Vec::new(),
        discovery: false,
        powered: true,
        mailbox: None,
        pickup: None,
        mailbox_route: None,
        mailbox_route_contacts: Vec::new(),
        feeds: None,
        forward_secrecy: false,
        strict_contacts: Vec::new(),
        protected_links: false,
        public_relay: false,
        adapter_socket: None,
        nearby: false,
    }
}

async fn ok(node: &Node, request: Request) -> Value {
    let response = node.request(request).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

#[tokio::test]
async fn the_owner_requests_stop_at_the_group_limit_and_status_reports_it() {
    let directory = folder();
    let node = Node::start_inner(config(&directory), Arc::new(|_| {}), false)
        .await
        .unwrap();
    for index in 0..16 {
        ok(
            &node,
            Request::GroupCreate {
                name: format!("Group {index}"),
                channel: "example.team".parse().unwrap(),
            },
        )
        .await;
    }
    let refused = node
        .request(Request::GroupCreate {
            name: "One too many".into(),
            channel: "example.team".parse().unwrap(),
        })
        .await;
    assert!(!refused.ok);
    assert!(
        refused.error.unwrap().contains("group limit reached"),
        "the owner is told why"
    );
    let status = node.status();
    assert_eq!(
        status["group_state"]["admission"],
        json!({"limit":16,"files":16,"reserved":0,"over_limit":false})
    );
    assert_eq!(status["group_state"]["keys"]["pending"], 0);
    let listed = ok(&node, Request::GroupList { start: 0 }).await;
    assert_eq!(listed["admission"]["files"], 16);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_interrupted_reservation_is_cleared_when_the_node_starts() {
    let directory = folder();
    let identity = storage::load_identity(&directory.0.join("identity.json")).unwrap();
    let group = hex::encode([9_u8; 32]);
    let store = serde_json::to_vec(&json!({
        "version": 1, "owner": identity.id(), "reservations": {group.clone(): "create"},
        "decisions": [],
    }))
    .unwrap();
    let path = storage::state_path(&directory.0.join("control.sock"), ".groupstate.json").unwrap();
    storage::write_private_state(&path, identity.id(), &store, 1 << 20).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let node = Node::start_inner(
        config(&directory),
        Arc::new(move |event| sink.lock().unwrap().push(event)),
        false,
    )
    .await
    .unwrap();
    let reconciled: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event["event"] == "group_reservations_reconciled")
        .cloned()
        .collect();
    assert_eq!(reconciled.len(), 1);
    assert_eq!(
        reconciled[0]["details"],
        json!({"completed":0,"abandoned":1})
    );
    // The place is free: the mark is gone from the store.
    assert_eq!(node.status()["group_state"]["admission"]["reserved"], 0);
    node.shutdown().await.unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["reservations"], json!({}));
}

#[tokio::test]
async fn an_old_group_file_and_version_one_store_load_and_list_the_signed_name() {
    let directory = folder();
    let identity = storage::load_identity(&directory.0.join("identity.json")).unwrap();
    let node = Node::start_inner(config(&directory), Arc::new(|_| {}), false)
        .await
        .unwrap();
    let created = ok(
        &node,
        Request::GroupCreate {
            name: "Old file group".into(),
            channel: "example.team".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    node.shutdown().await.unwrap();
    // Write the state as an older node did: the version 1 group file with no newer optional
    // field, and the version 1 store with only its required fields.
    let control = directory.0.join("control.sock");
    let groups = storage::state_path(&control, ".groups").unwrap();
    let path = groups.join(format!("{group}.json"));
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(file["version"], 1);
    file.as_object_mut().unwrap().remove("owed");
    storage::write_private_state(
        &path,
        identity.id(),
        &serde_json::to_vec(&file).unwrap(),
        1 << 20,
    )
    .unwrap();
    let store = storage::state_path(&control, ".groupstate.json").unwrap();
    let old_store = serde_json::to_vec(&json!({
        "version": 1,
        "owner": identity.id(),
        "reservations": {},
        "decisions": [],
    }))
    .unwrap();
    storage::write_private_state(&store, identity.id(), &old_store, 1 << 20).unwrap();

    let node = Node::start_inner(config(&directory), Arc::new(|_| {}), false)
        .await
        .unwrap();
    let listed = ok(&node, Request::GroupList { start: 0 }).await;
    assert_eq!(
        listed["groups"],
        json!([{"group":group,"name":"Old file group","owner_is_member":true,
            "key_changes_pending":0,"missing":0}])
    );
    assert_eq!(node.status()["group_invitations"]["refused"], 0);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn group_list_carries_the_pending_key_change_and_missing_counts_from_show() {
    let directory = folder();
    let owner = storage::load_identity(&directory.0.join("identity.json")).unwrap();
    let (old, new) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let mut settings = config(&directory);
    settings.contacts = vec![old.public_key()];
    let node = Node::start_inner(settings, Arc::new(|_| {}), false)
        .await
        .unwrap();
    let created = ok(
        &node,
        Request::GroupCreate {
            name: "Counts".into(),
            channel: "example.team".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    ok(
        &node,
        Request::GroupAdd {
            group,
            contact: old.id(),
            label: "old".into(),
        },
    )
    .await;
    ok(
        &node,
        Request::GroupRemove {
            group,
            member: old.id(),
        },
    )
    .await;
    node.state
        .group_operation_raw(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: new.public_key(),
                replaces: Some(old.id()),
                label: "new".into(),
            }),
        )
        .await
        .unwrap();
    let orphan = Event::sign(&owner, *group.as_bytes(), &[[7_u8; 32]], EventBody::Leave).unwrap();
    ok(
        &node,
        Request::GroupRepairImport {
            group,
            events: vec![hex::encode(orphan.wire())],
        },
    )
    .await;
    let shown = ok(&node, Request::GroupShow { group, start: 0 }).await;
    assert_eq!(shown["key_changes"]["pending"], 1);
    assert_eq!(shown["counts"]["missing"], 1);
    let listed = ok(&node, Request::GroupList { start: 0 }).await;
    let row = &listed["groups"][0];
    assert_eq!(row["name"], "Counts");
    assert_eq!(row["key_changes_pending"], shown["key_changes"]["pending"]);
    assert_eq!(row["missing"], shown["counts"]["missing"]);
    assert_eq!(row["key_changes_pending"], 1);
    assert_eq!(row["missing"], 1);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn keys_requests_work_on_an_empty_node_and_refuse_an_unknown_group() {
    let directory = folder();
    let node = Node::start_inner(config(&directory), Arc::new(|_| {}), false)
        .await
        .unwrap();
    let keys = ok(
        &node,
        Request::GroupKeys {
            group: None,
            start: 0,
        },
    )
    .await;
    assert_eq!(keys["keys"], json!([]));
    let id = |seed: u8| hex::encode([seed; 32]).parse::<NodeId>().unwrap();
    let refused = node
        .request(Request::GroupKeyApprove {
            group: id(1),
            old: id(2),
            new: id(3),
            event: hex::encode([4_u8; 32]),
        })
        .await;
    assert!(!refused.ok);
    // Nothing was created by looking or by a refused decision.
    assert!(
        !storage::state_path(&directory.0.join("control.sock"), ".groupstate.json")
            .unwrap()
            .exists()
    );
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_real_block_list_marks_a_group_only_old_identity_and_is_never_changed() {
    let directory = folder();
    let (old, new) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let mut settings = config(&directory);
    settings.contacts = vec![old.public_key()];
    let node = Node::start_inner(settings, Arc::new(|_| {}), false)
        .await
        .unwrap();
    let created = ok(
        &node,
        Request::GroupCreate {
            name: "Team".into(),
            channel: "example.team".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    ok(
        &node,
        Request::GroupAdd {
            group,
            contact: old.id(),
            label: "old".into(),
        },
    )
    .await;
    ok(
        &node,
        Request::GroupRemove {
            group,
            member: old.id(),
        },
    )
    .await;
    // No owner request writes a replacement yet, so the node's own entry point signs it.
    let added = node
        .state
        .group_operation_raw(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: new.public_key(),
                replaces: Some(old.id()),
                label: "new".into(),
            }),
        )
        .await
        .unwrap();
    let event = added["event"].as_str().unwrap().to_owned();
    let row = |keys: &Value| keys["keys"][0].clone();
    let keys = ok(
        &node,
        Request::GroupKeys {
            group: None,
            start: 0,
        },
    )
    .await;
    assert_eq!(row(&keys)["old_blocked"], false);
    assert_eq!(row(&keys)["new_blocked"], false);
    // Block the old identity with the real request, then look again.
    ok(&node, Request::ContactBlock { contact: old.id() }).await;
    let blocks_before = ok(&node, Request::ContactBlocks).await;
    let keys = ok(
        &node,
        Request::GroupKeys {
            group: None,
            start: 0,
        },
    )
    .await;
    assert_eq!(row(&keys)["old_blocked"], true);
    assert_eq!(row(&keys)["new_blocked"], false);
    // The decision tells the owner, and leaves the block list exactly as it was.
    let approved = ok(
        &node,
        Request::GroupKeyApprove {
            group,
            old: old.id(),
            new: new.id(),
            event,
        },
    )
    .await;
    assert_eq!(approved["key"]["old_blocked"], true);
    assert_eq!(approved["key"]["state"], "approved");
    assert_eq!(ok(&node, Request::ContactBlocks).await, blocks_before);
    // The block list takes an identity that was never a contact, so a group-only identity can
    // be blocked too; the owner's decision is not affected by it.
    ok(&node, Request::ContactBlock { contact: new.id() }).await;
    let keys = ok(
        &node,
        Request::GroupKeys {
            group: None,
            start: 0,
        },
    )
    .await;
    assert_eq!(row(&keys)["new_blocked"], true);
    assert_eq!(row(&keys)["state"], "approved");
    node.shutdown().await.unwrap();
}
