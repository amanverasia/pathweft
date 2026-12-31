//! E-19 (owner decision D-8): a node with `public_relay` on must be a dedicated relay. It refuses
//! to start with a pinned contact or an app grant, and while it runs it refuses any request that
//! would add one. See `docs/desktop.md` and `docs/discovery.md` (decision 9).
use super::*;

const RULE: &str = "public_relay is for dedicated relay devices only";

/// A new private folder with a fresh identity in it.
fn folder() -> TestDirectory {
    let directory = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
    storage::private_directory(&directory.0).unwrap();
    let identity = Identity::generate().unwrap();
    storage::save_identity(&directory.0.join("identity.json"), &identity).unwrap();
    storage::start_fresh_node_stores(&directory.0.join("control.sock"), identity.id()).unwrap();
    directory
}

fn config(directory: &TestDirectory, contacts: Vec<PublicKey>, public_relay: bool) -> Config {
    Config {
        name: "relay".into(),
        identity: directory.0.join("identity.json"),
        control_socket: directory.0.join("control.sock"),
        listen: default_listen(),
        relay: true,
        contacts,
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

        public_relay,
        adapter_socket: None,
        nearby: false,
    }
}

async fn start(config: Config, app_access: bool) -> Node {
    Node::start_inner(config, Arc::new(|_| {}), app_access)
        .await
        .unwrap()
}

/// The start error, as the person would read it.
async fn start_refused(config: Config, app_access: bool) -> String {
    match Node::start_inner(config, Arc::new(|_| {}), app_access).await {
        Ok(_) => panic!("the node started but should have been refused"),
        Err(error) => format!("{error:#}"),
    }
}

async fn exchange_app(directory: &TestDirectory, request: &AppRequest) -> Response {
    let mut stream = UnixStream::connect(directory.0.join("control.sock.app"))
        .await
        .unwrap();
    wire::write(&mut stream, request).await.unwrap();
    wire::read::<Response, _>(&mut stream).await.unwrap()
}

fn chat() -> AppChannel {
    "org.example.chat".parse().unwrap()
}

/// The error text of a refused request, checked to be the E-19 rule and to leak no key or ID.
fn refusal(response: &Response, forbidden: &[String]) -> String {
    assert!(!response.ok, "the request should have been refused");
    let error = response.error.clone().unwrap();
    assert!(error.contains(RULE), "{error}");
    assert!(error.contains("public_relay is on"), "{error}");
    for secret in forbidden {
        assert!(!error.contains(secret.as_str()), "{error}");
    }
    error
}

// ----- start ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_public_relay_with_a_pinned_contact_refuses_to_start() {
    let directory = folder();
    let contact = Identity::generate().unwrap().public_key();
    let error = start_refused(config(&directory, vec![contact], true), false).await;
    assert!(error.contains(RULE), "{error}");
    assert!(
        error.contains("this node has 1 pinned contact and 0 app grants"),
        "{error}"
    );
    // Counts only: no node ID, no key.
    assert!(!error.contains(&contact.node_id().to_string()), "{error}");
    assert!(!error.contains(&hex::encode(contact.to_bytes())), "{error}");
    // Nothing was left behind: no control socket, and the node can start once the contact is gone.
    assert!(!directory.0.join("control.sock").exists());
    let node = start(config(&directory, Vec::new(), true), false).await;
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn many_pinned_contacts_are_counted_in_the_error() {
    let directory = folder();
    let contacts: Vec<_> = (0..3)
        .map(|_| Identity::generate().unwrap().public_key())
        .collect();
    let error = start_refused(config(&directory, contacts, true), false).await;
    assert!(
        error.contains("this node has 3 pinned contacts and 0 app grants"),
        "{error}"
    );
}

/// Starts a personal node (no `public_relay`) with one pinned contact and app access on, asks for
/// access as an app, and optionally approves it, so the folder holds one app grant. Returns the
/// request ID.
async fn leave_one_app_grant(directory: &TestDirectory, approve: bool) -> Uuid {
    let contact = Identity::generate().unwrap().public_key();
    let node = start(config(directory, vec![contact], false), true).await;
    let requested = exchange_app(directory, &AppRequest::RequestAccess { channel: chat() }).await;
    assert!(requested.ok, "{:?}", requested.error);
    let request_id: Uuid =
        serde_json::from_value(requested.result.unwrap()["request_id"].clone()).unwrap();
    if approve {
        let approved = node
            .request(Request::AppApprove {
                request_id,
                contacts: vec![contact.node_id()],
            })
            .await;
        assert!(approved.ok, "{:?}", approved.error);
    }
    node.shutdown().await.unwrap();
    request_id
}

#[tokio::test]
async fn a_public_relay_with_a_waiting_app_request_refuses_to_start() {
    let directory = folder();
    leave_one_app_grant(&directory, false).await;
    // The contact is gone from the new config, so only the waiting app request is counted.
    let error = start_refused(config(&directory, Vec::new(), true), true).await;
    assert!(error.contains(RULE), "{error}");
    assert!(
        error.contains("this node has 0 pinned contacts and 1 app grant"),
        "{error}"
    );
}

#[tokio::test]
async fn a_public_relay_with_an_approved_app_grant_refuses_to_start() {
    let directory = folder();
    leave_one_app_grant(&directory, true).await;
    let error = start_refused(config(&directory, Vec::new(), true), true).await;
    assert!(
        error.contains("this node has 0 pinned contacts and 1 app grant"),
        "{error}"
    );
    // The check reads the saved app list even when app access is off for this run.
    let error = start_refused(config(&directory, Vec::new(), true), false).await;
    assert!(
        error.contains("this node has 0 pinned contacts and 1 app grant"),
        "{error}"
    );
}

#[tokio::test]
async fn a_contact_and_an_app_grant_are_both_counted() {
    let directory = folder();
    leave_one_app_grant(&directory, true).await;
    let contact = Identity::generate().unwrap().public_key();
    let error = start_refused(config(&directory, vec![contact], true), true).await;
    assert!(
        error.contains("this node has 1 pinned contact and 1 app grant"),
        "{error}"
    );
}

#[tokio::test]
async fn a_fresh_empty_node_starts_as_a_public_relay_and_still_relays() {
    let directory = folder();
    let node = start(config(&directory, Vec::new(), true), true).await;
    assert_eq!(node.status()["public_relay"], true);
    let status = node.request(Request::Status).await;
    assert!(status.ok, "{:?}", status.error);
    assert_eq!(status.result.unwrap()["public_relay"], true);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_personal_node_with_public_relay_off_is_unchanged() {
    let directory = folder();
    let contact = Identity::generate().unwrap().public_key();
    let node = start(config(&directory, vec![contact], false), true).await;
    assert_eq!(node.status()["public_relay"], false);
    let another = Identity::generate().unwrap().public_key();
    let added = node
        .request(Request::AddContact {
            public_key: another,
        })
        .await;
    assert!(added.ok, "{:?}", added.error);
    let requested = exchange_app(&directory, &AppRequest::RequestAccess { channel: chat() }).await;
    assert!(requested.ok, "{:?}", requested.error);
    let request_id: Uuid =
        serde_json::from_value(requested.result.unwrap()["request_id"].clone()).unwrap();
    let approved = node
        .request(Request::AppApprove {
            request_id,
            contacts: vec![contact.node_id()],
        })
        .await;
    assert!(approved.ok, "{:?}", approved.error);
    node.shutdown().await.unwrap();
}

// ----- while running --------------------------------------------------------------------------

#[tokio::test]
async fn a_running_public_relay_refuses_every_request_that_would_make_it_personal() {
    let directory = folder();
    let node = start(config(&directory, Vec::new(), true), true).await;
    let contact = Identity::generate().unwrap().public_key();
    let secrets = vec![
        contact.node_id().to_string(),
        hex::encode(contact.to_bytes()),
    ];

    // Pinning a contact.
    let added = node
        .request(Request::AddContact {
            public_key: contact,
        })
        .await;
    let error = refusal(&added, &secrets);
    assert!(error.contains("cannot pin a contact"), "{error}");

    // An app asking for access (it would wait as an app grant).
    let requested = exchange_app(&directory, &AppRequest::RequestAccess { channel: chat() }).await;
    let error = refusal(&requested, &[]);
    assert!(error.contains("cannot take app access requests"), "{error}");

    // The owner approving app access, whatever request ID or contacts it names.
    let approved = node
        .request(Request::AppApprove {
            request_id: Uuid::new_v4(),
            contacts: Vec::new(),
        })
        .await;
    let error = refusal(&approved, &[]);
    assert!(error.contains("cannot approve app access"), "{error}");
    let approved = node
        .request(Request::AppApprove {
            request_id: Uuid::new_v4(),
            contacts: vec![contact.node_id()],
        })
        .await;
    refusal(&approved, &secrets);

    // Nothing changed: the node still holds no contact and no app, and may start again.
    let apps = node
        .request(Request::AppList {
            start: None,
            revision: None,
        })
        .await;
    assert!(apps.ok, "{:?}", apps.error);
    assert_eq!(apps.result.unwrap()["apps"], json!([]));
    assert_eq!(node.state.contacts.read().unwrap().len(), 0);
    node.shutdown().await.unwrap();
    let node = start(config(&directory, Vec::new(), true), true).await;
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_running_public_relay_names_the_rule_even_when_app_access_is_off() {
    let directory = folder();
    let node = start(config(&directory, Vec::new(), true), false).await;
    let approved = node
        .request(Request::AppApprove {
            request_id: Uuid::new_v4(),
            contacts: Vec::new(),
        })
        .await;
    refusal(&approved, &[]);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_running_public_relay_keeps_relaying_discovering_and_reporting_status() {
    let directory = folder();
    let mut settings = config(&directory, Vec::new(), true);
    settings.discovery = true;
    settings.mailbox = Some(serde_json::from_value(json!({"trusted_wall_clock": true})).unwrap());
    let node = start(settings, true).await;
    let other = Identity::generate().unwrap().public_key();
    let label = Uuid::new_v4();
    for request in [
        Request::Status,
        Request::Outbox,
        Request::AppList {
            start: None,
            revision: None,
        },
        Request::ContactBlocks,
        Request::Relay { enabled: true },
        // A neighbour reported by the platform: discovery, not a pinned contact.
        Request::LinkUp {
            address: "127.0.0.1:9".parse().unwrap(),
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        },
        Request::LinkDown {
            address: "127.0.0.1:9".parse().unwrap(),
        },
        // Hosting a mailbox for someone else is what a relay is for, and does not pin a contact.
        Request::RegisterMailbox {
            label,
            public_key: other,
        },
    ] {
        let debug = serde_json::to_string(&request).unwrap();
        let response = node.request(request).await;
        assert!(response.ok, "{debug}: {:?}", response.error);
    }
    assert_eq!(node.state.contacts.read().unwrap().len(), 0);
    node.shutdown().await.unwrap();
}

// ----- group state (E-7 part 2c, step 1) ------------------------------------------------------

fn groups_folder(directory: &TestDirectory) -> PathBuf {
    storage::state_path(&directory.0.join("control.sock"), ".groups").unwrap()
}

fn group_store(directory: &TestDirectory) -> PathBuf {
    storage::state_path(&directory.0.join("control.sock"), ".groupstate.json").unwrap()
}

/// A personal node creates one group and stops: the folder then holds one group file.
async fn leave_one_group(directory: &TestDirectory) -> NodeId {
    let node = start(config(directory, Vec::new(), false), false).await;
    let created = node
        .request(Request::GroupCreate {
            name: "Team".into(),
            channel: "example.team".parse().unwrap(),
        })
        .await;
    assert!(created.ok, "{:?}", created.error);
    let group: NodeId = serde_json::from_value(created.result.unwrap()["group"].clone()).unwrap();
    node.shutdown().await.unwrap();
    group
}

#[tokio::test]
async fn a_public_relay_with_a_saved_group_refuses_to_start_and_counts_only() {
    let directory = folder();
    let group = leave_one_group(&directory).await;
    let error = start_refused(config(&directory, Vec::new(), true), false).await;
    assert!(error.contains(RULE), "{error}");
    assert!(
        error.contains(
            "this node has 0 pinned contacts, 0 app grants, 1 group file, 0 group key decisions, \
             0 group reservations and 0 group receipts"
        ),
        "{error}"
    );
    // Counts only: no group ID.
    assert!(!error.contains(&group.to_string()), "{error}");
    // The refusal left no control socket behind.
    assert!(!directory.0.join("control.sock").exists());
    // With the group file gone (the owner's own explicit step) the same folder starts as a relay.
    std::fs::remove_dir_all(groups_folder(&directory)).unwrap();
    let node = start(config(&directory, Vec::new(), true), false).await;
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_public_relay_counts_unreadable_group_files_and_ignores_other_files() {
    let directory = folder();
    let groups = groups_folder(&directory);
    storage::private_directory(&groups).unwrap();
    std::fs::write(groups.join("notes.json"), b"x").unwrap();
    std::fs::write(groups.join("readme.txt"), b"x").unwrap();
    // Not group files: the relay starts.
    let node = start(config(&directory, Vec::new(), true), false).await;
    node.shutdown().await.unwrap();
    let junk = hex::encode([7_u8; 32]);
    std::fs::write(groups.join(format!("{junk}.json")), b"not a group file").unwrap();
    let error = start_refused(config(&directory, Vec::new(), true), false).await;
    assert!(error.contains("1 group file,"), "{error}");
    assert!(!error.contains(&junk), "{error}");
}

#[tokio::test]
async fn a_public_relay_counts_saved_key_decisions_and_refuses_an_unreadable_store() {
    let directory = folder();
    let identity = storage::load_identity(&directory.0.join("identity.json")).unwrap();
    let id = |seed: u8| hex::encode([seed; 32]);
    let store = serde_json::to_vec(&json!({
        "version": storage::version::ADMISSION, "owner": identity.id(), "reservations": {},
        "decisions": [{"group": id(1), "old": id(2), "new": id(3), "event": id(4),
                       "outcome": "rejected"}],
    }))
    .unwrap();
    storage::write_private_state(&group_store(&directory), identity.id(), &store, 1 << 20).unwrap();
    let error = start_refused(config(&directory, Vec::new(), true), false).await;
    assert!(
        error.contains("0 group files, 1 group key decision"),
        "{error}"
    );
    // A store the node cannot read stops it too: never counted as nothing.
    storage::write_private_state(
        &group_store(&directory),
        identity.id(),
        b"not json",
        1 << 20,
    )
    .unwrap();
    let error = start_refused(config(&directory, Vec::new(), true), false).await;
    assert!(error.contains("unreadable"), "{error}");
    // A personal node refuses an unreadable store as well, and keeps it.
    let error = start_refused(config(&directory, Vec::new(), false), false).await;
    assert!(error.contains("unreadable"), "{error}");
    assert_eq!(std::fs::read(group_store(&directory)).unwrap(), b"not json");
}

#[tokio::test]
async fn a_running_public_relay_refuses_every_group_request_before_writing() {
    let directory = folder();
    let node = start(config(&directory, Vec::new(), true), false).await;
    let contact = Identity::generate().unwrap().public_key();
    let group = hex::encode([5_u8; 32]).parse::<NodeId>().unwrap();
    let id = |seed: u8| hex::encode([seed; 32]).parse::<NodeId>().unwrap();
    let requests = vec![
        Request::GroupCreate {
            name: "Nope".into(),
            channel: "example.team".parse().unwrap(),
        },
        Request::GroupList { start: 0 },
        Request::GroupShow { group, start: 0 },
        Request::GroupExport { group, start: 0 },
        Request::GroupKeys {
            group: None,
            start: 0,
        },
        Request::GroupKeyApprove {
            group,
            old: id(1),
            new: id(2),
            event: hex::encode([3_u8; 32]),
        },
        Request::GroupKeyReject {
            group,
            old: id(1),
            new: id(2),
            event: hex::encode([3_u8; 32]),
        },
        Request::GroupAdd {
            group,
            contact: contact.node_id(),
            label: "x".into(),
        },
        Request::GroupReplace {
            group,
            old: id(1),
            new_card: pathweft_core::ContactCard::new(contact, None)
                .unwrap()
                .to_string(),
        },
        Request::GroupRemove {
            group,
            member: id(1),
        },
        Request::GroupPromote {
            group,
            member: id(1),
        },
        Request::GroupDemote {
            group,
            member: id(1),
        },
        Request::GroupLeave { group },
        Request::GroupIngest {
            group,
            contact: contact.node_id(),
            events: vec!["00".into()],
        },
        Request::GroupRepairImport {
            group,
            events: vec!["00".into()],
        },
        // The group message requests (E-7 step 3a), the outbox ones included.
        Request::GroupMessageSend {
            group,
            text: "x".into(),
            lifetime_ms: None,
            hops: None,
        },
        Request::GroupMessageRetract {
            group,
            target: hex::encode([6_u8; 32]),
            lifetime_ms: None,
            hops: None,
        },
        Request::GroupMessages { group, start: 0 },
        Request::GroupMessageOutbox {
            group: Some(group),
            start: 0,
        },
        Request::GroupMessageOutbox {
            group: None,
            start: 0,
        },
        Request::GroupMessageCancel {
            group,
            message: hex::encode([6_u8; 32]),
        },
        Request::GroupMessageForget {
            group,
            message: hex::encode([6_u8; 32]),
        },
        Request::GroupMessageForgetText {
            group,
            message: hex::encode([6_u8; 32]),
        },
        Request::GroupForgetApp {
            channel: "org.example.chat".parse().unwrap(),
        },
    ];
    for request in requests {
        let response = node.request(request).await;
        let error = refusal(&response, &[contact.node_id().to_string()]);
        assert!(error.contains("cannot keep personal groups"), "{error}");
    }
    // Nothing was written: no group folder, no store, and the node may start again.
    assert!(!groups_folder(&directory).exists());
    assert!(!group_store(&directory).exists());
    node.shutdown().await.unwrap();
    let node = start(config(&directory, Vec::new(), true), false).await;
    node.shutdown().await.unwrap();
}

// ----- review fixes: receipts, forget (E-7 part 2c, steps 1 and 2) ------------------------------

fn receipts_file(directory: &TestDirectory) -> PathBuf {
    storage::state_path(&directory.0.join("control.sock"), ".group-receipts").unwrap()
}

/// A saved receipts file with `entries` rows, written the way the node writes it.
fn write_receipts(directory: &TestDirectory, entries: usize) {
    let identity = storage::load_identity(&directory.0.join("identity.json")).unwrap();
    let rows: Vec<Value> = (0..entries)
        .map(|index| {
            json!([
                hex::encode([7_u8; 32]),
                Uuid::from_u128(index as u128 + 1),
                Uuid::from_u128(index as u128 + 100),
            ])
        })
        .collect();
    let bytes = serde_json::to_vec(&json!({
        "version": storage::version::GROUP_RECEIPTS, "owner": identity.id(), "entries": rows,
    }))
    .unwrap();
    storage::write_private_state(&receipts_file(directory), identity.id(), &bytes, 1 << 20)
        .unwrap();
}

#[tokio::test]
async fn a_public_relay_with_only_a_receipts_file_refuses_to_start_and_counts_only() {
    let directory = folder();
    // An empty cache is no group state.
    write_receipts(&directory, 0);
    let node = start(config(&directory, Vec::new(), true), false).await;
    node.shutdown().await.unwrap();
    write_receipts(&directory, 2);
    let error = start_refused(config(&directory, Vec::new(), true), false).await;
    assert!(error.contains(RULE), "{error}");
    assert!(
        error.contains(
            "0 group files, 0 group key decisions, 0 group reservations and 2 group receipts"
        ),
        "{error}"
    );
    // Counts only: no peer ID.
    assert!(!error.contains(&hex::encode([7_u8; 32])), "{error}");
    // A file the node cannot read stops it too, and is kept.
    let identity = storage::load_identity(&directory.0.join("identity.json")).unwrap();
    storage::write_private_state(&receipts_file(&directory), identity.id(), b"nope", 1 << 20)
        .unwrap();
    let error = start_refused(config(&directory, Vec::new(), true), false).await;
    assert!(error.contains("invalid private state"), "{error}");
    assert_eq!(std::fs::read(receipts_file(&directory)).unwrap(), b"nope");
}

#[tokio::test]
async fn a_public_relay_does_no_receipts_file_work_when_it_starts() {
    let directory = folder();
    let identity = storage::load_identity(&directory.0.join("identity.json")).unwrap();
    // A leftover temporary file from an interrupted write: a personal node discards it, a relay
    // does not touch the group files at all.
    let leftover = storage::temporary_path(&receipts_file(&directory), identity.id());
    std::fs::write(&leftover, b"partial").unwrap();
    std::fs::set_permissions(
        &leftover,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let node = start(config(&directory, Vec::new(), true), false).await;
    assert!(leftover.exists());
    assert!(!receipts_file(&directory).exists());
    // The relay answers no group receipt request: its cache is empty.
    assert_eq!(node.state.group_network.receipt_count(), 0);
    node.shutdown().await.unwrap();
    let node = start(config(&directory, Vec::new(), false), false).await;
    assert!(!leftover.exists());
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn forgetting_the_last_group_lets_a_former_group_node_start_as_a_public_relay() {
    let directory = folder();
    let group = leave_one_group(&directory).await;
    assert!(
        start_refused(config(&directory, Vec::new(), true), false)
            .await
            .contains("1 group file")
    );
    let node = start(config(&directory, Vec::new(), false), false).await;
    // The node holds a saved receipt, which is not kept per group.
    node.state
        .group_network
        .remember_receipt(
            hex::encode([7_u8; 32]).parse().unwrap(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        )
        .await
        .unwrap();
    assert!(receipts_file(&directory).exists());
    let forgotten = node.request(Request::GroupForget { group }).await;
    assert!(forgotten.ok, "{:?}", forgotten.error);
    let forgotten = forgotten.result.unwrap();
    assert_eq!(forgotten["group"], json!(group));
    assert_eq!(forgotten["files"], 0);
    assert!(
        !groups_folder(&directory)
            .join(format!("{group}.json"))
            .exists()
    );
    // No place is taken, no receipt is left.
    assert_eq!(node.status()["group_state"]["admission"]["files"], json!(0));
    assert!(!receipts_file(&directory).exists());
    assert_eq!(node.state.group_network.receipt_count(), 0);
    // A group that is gone cannot be forgotten twice.
    let again = node.request(Request::GroupForget { group }).await;
    assert!(!again.ok);
    node.shutdown().await.unwrap();
    // The same folder now starts as a relay.
    let node = start(config(&directory, Vec::new(), true), false).await;
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn forgetting_one_group_keeps_the_receipts_while_other_groups_remain() {
    let directory = folder();
    let node = start(config(&directory, Vec::new(), false), false).await;
    let mut groups = Vec::new();
    for name in ["One", "Two"] {
        let created = node
            .request(Request::GroupCreate {
                name: name.into(),
                channel: "example.team".parse().unwrap(),
            })
            .await;
        groups.push(
            serde_json::from_value::<NodeId>(created.result.unwrap()["group"].clone()).unwrap(),
        );
    }
    node.state
        .group_network
        .remember_receipt(
            hex::encode([7_u8; 32]).parse().unwrap(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        )
        .await
        .unwrap();
    let forgotten = node
        .request(Request::GroupForget { group: groups[0] })
        .await;
    assert!(forgotten.ok, "{:?}", forgotten.error);
    assert_eq!(forgotten.result.unwrap()["files"], 1);
    assert!(receipts_file(&directory).exists());
    assert_eq!(node.state.group_network.receipt_count(), 1);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_running_public_relay_accepts_the_forget_command_and_finds_nothing() {
    let directory = folder();
    let node = start(config(&directory, Vec::new(), true), false).await;
    let group = hex::encode([5_u8; 32]).parse::<NodeId>().unwrap();
    // The relay refusal does not apply: the owner may always remove group state. A relay holds
    // none, so the answer is the plain "unknown group".
    let response = node.request(Request::GroupForget { group }).await;
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert!(error.contains("unknown group"), "{error}");
    assert!(!error.contains("public_relay"), "{error}");
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn saved_group_routes_alone_stop_a_public_relay_with_counts_only() {
    let directory = folder();
    let control = directory.0.join("control.sock");
    let owner = storage::load_identity(&directory.0.join("identity.json"))
        .unwrap()
        .id();
    let store = scoped_routes::ScopedRoutes::open(&control, owner, false).unwrap();
    let group = Identity::generate().unwrap().id();
    let peer = Identity::generate().unwrap().id();
    let via = SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 1));
    store.set(group, peer, via, || Ok(())).unwrap();
    let error = start_refused(config(&directory, Vec::new(), true), false).await;
    assert!(error.contains(RULE), "{error}");
    assert!(error.contains("1 group route"), "{error}");
    for private in [group.to_string(), peer.to_string(), via.to_string()] {
        assert!(!error.contains(&private), "{error}");
    }
    let saved = scoped_routes::ScopedRoutes::open(&control, owner, false).unwrap();
    assert_eq!(saved.get(group, peer), Some(via));
    saved.remove(|_, _| true).unwrap();
    start(config(&directory, Vec::new(), true), false)
        .await
        .shutdown()
        .await
        .unwrap();
}

#[tokio::test]
async fn a_public_relay_with_only_a_group_message_store_refuses_to_start_and_counts_only() {
    let directory = folder();
    let group = leave_one_group(&directory).await;
    // Give the group a message store, then take the group file away: a store alone is group state.
    let store = storage::state_path(&directory.0.join("control.sock"), ".group-messages").unwrap();
    storage::private_directory(&store).unwrap();
    let identity = storage::load_identity(&directory.0.join("identity.json")).unwrap();
    storage::write_private_state(
        &store.join(format!("{group}.json")),
        identity.id(),
        b"{}",
        1 << 20,
    )
    .unwrap();
    std::fs::remove_dir_all(groups_folder(&directory)).unwrap();
    let error = start_refused(config(&directory, Vec::new(), true), false).await;
    assert!(error.contains(RULE), "{error}");
    assert!(
        error.contains(
            "0 group files, 0 group key decisions, 0 group reservations, 0 group receipts \
             and 1 group message store"
        ),
        "{error}"
    );
    // Counts only: no group ID. The store is kept, not deleted.
    assert!(!error.contains(&group.to_string()), "{error}");
    assert!(store.join(format!("{group}.json")).exists());
    // An interrupted group forget on an older node can leave only the outbox.
    let outbox = storage::state_path(&directory.0.join("control.sock"), ".group-outbox").unwrap();
    std::fs::rename(&store, &outbox).unwrap();
    let error = start_refused(config(&directory, Vec::new(), true), false).await;
    assert!(error.contains("1 group message store"), "{error}");
    assert!(!error.contains(&group.to_string()), "{error}");
    std::fs::remove_dir_all(&outbox).unwrap();
    let node = start(config(&directory, Vec::new(), true), false).await;
    node.shutdown().await.unwrap();
}
