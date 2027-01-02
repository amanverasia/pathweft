//! E-7 part 2c, step 5 (desktop node): the owner's group status (`group show` and the
//! `group_network` section of the node status) and the read-only app status of D-39
//! (`group_status`, behind the groups permission). Every node runs in this process.
use super::*;
use crate::groups::Operation;
use pathweft_core::group::EventBody;

mod forget;
mod host;
mod membership;
pub(super) mod posts;
pub(super) mod reads;
mod writes;

async fn start(peer: &mut Peer, contacts: &[&Peer], direct: bool, app_access: bool) {
    let routes = contacts
        .iter()
        .filter(|_| direct)
        .map(|other| Route {
            destination: other.id,
            via: other.addr,
            expected_peer: None,
        })
        .collect();
    start_manual_peer(peer, contacts, routes, true, app_access).await;
}

async fn request(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

async fn create(peer: &Peer, name: &str, channel: &str) -> NodeId {
    let value = request(
        peer,
        Request::GroupCreate {
            name: name.into(),
            channel: channel.parse().unwrap(),
        },
    )
    .await;
    serde_json::from_value(value["group"].clone()).unwrap()
}

async fn add(peer: &Peer, group: NodeId, contact: &Peer) {
    request(
        peer,
        Request::GroupAdd {
            group,
            contact: contact.id,
            label: String::new(),
        },
    )
    .await;
}

async fn show(peer: &Peer, group: NodeId) -> Value {
    request(peer, Request::GroupShow { group, start: 0 }).await
}

fn exchange_of(show: &Value, member: NodeId) -> String {
    show["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["member"] == json!(member))
        .unwrap()["exchange"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn show_tells_where_each_member_stands_for_direct_exchange() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, false).await;
    let group = create(&a, "Status", "test.status").await;
    add(&a, group, &b).await;
    let shown = show(&a, group).await;
    // The local device is never counted; the pinned contact has no route yet.
    assert_eq!(exchange_of(&shown, a.id), "self");
    assert_eq!(exchange_of(&shown, b.id), "no_route");
    assert_eq!(shown["members_without_route"], 1);
    assert_eq!(shown["invitations"], json!([]));
    assert_eq!(shown["capacity"]["group_places"]["used"], 1);
    assert_eq!(shown["capacity"]["group_places"]["limit"], 16);
    assert_eq!(shown["capacity"]["pending_invitations"]["limit"], 8);
    assert_eq!(shown["capacity"]["closed_invitations"]["used"], 0);
    // A group-only member (not a contact) with no group route is no_route.
    let stranger = Identity::generate().unwrap();
    a.node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: stranger.public_key(),
                replaces: None,
                label: String::new(),
            }),
        )
        .await
        .unwrap();
    let shown = show(&a, group).await;
    assert_eq!(exchange_of(&shown, stranger.id()), "no_route");
    assert_eq!(shown["members_without_route"], 2);
    // A replacement the owner has not approved is held back, whatever the route.
    request(
        &a,
        Request::GroupRemove {
            group,
            member: stranger.id(),
        },
    )
    .await;
    let successor = Identity::generate().unwrap();
    a.node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: successor.public_key(),
                replaces: Some(stranger.id()),
                label: String::new(),
            }),
        )
        .await
        .unwrap();
    let shown = show(&a, group).await;
    assert_eq!(exchange_of(&shown, successor.id()), "key_not_approved");
    assert_eq!(shown["key_changes"]["pending"], 1);
    // With a route the contact is reachable; a block takes it out of the count.
    a.stop().await;
    start(&mut a, &[&b], true, false).await;
    let shown = show(&a, group).await;
    assert_eq!(exchange_of(&shown, b.id), "routed");
    assert_eq!(shown["members_without_route"], 0);
    request(&a, Request::ContactBlock { contact: b.id }).await;
    let shown = show(&a, group).await;
    assert_eq!(exchange_of(&shown, b.id), "blocked");
    assert_eq!(shown["members_without_route"], 0);
    // The page still fits the control frame as it is sent.
    assert!(serde_json::to_vec(&Response::success(shown)).unwrap().len() <= wire::MAX_FRAME_BYTES);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_node_status_counts_groups_gaps_and_missing_routes_once_each() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, false).await;
    let (first, second) = (
        create(&a, "First", "test.status").await,
        create(&a, "Second", "test.status").await,
    );
    add(&a, first, &b).await;
    add(&a, second, &b).await;
    // A third place is an unreadable file that the node keeps until the owner forgets it.
    let broken: NodeId = hex::encode([0x42_u8; 32]).parse().unwrap();
    let folder = storage::state_path(&a.node().state.control_socket, ".groups").unwrap();
    a.stop().await;
    fs::write(folder.join(format!("{broken}.json")), b"not json").unwrap();
    start(&mut a, &[&b], false, false).await;
    timeout(Duration::from_secs(8), async {
        while a.node().status()["group_network"]["groups_checked"] != 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // Copies waiting for parents: one in the first group, two in the second that name the same
    // missing event. The counters add the groups up; the missing IDs are distinct in each.
    let orphan = |group: NodeId, parent: u8, body: EventBody| {
        let parent = [parent; 32];
        hex::encode(
            pathweft_core::group::Event::sign(
                &Identity::generate().unwrap(),
                *group.as_bytes(),
                &[parent],
                body,
            )
            .unwrap()
            .wire(),
        )
    };
    request(
        &a,
        Request::GroupRepairImport {
            group: first,
            events: vec![orphan(first, 1, EventBody::Leave)],
        },
    )
    .await;
    request(
        &a,
        Request::GroupRepairImport {
            group: second,
            events: vec![
                orphan(second, 2, EventBody::Leave),
                orphan(second, 2, EventBody::Leave),
            ],
        },
    )
    .await;
    let network = a.node().status()["group_network"].clone();
    assert_eq!(network["groups_checked"], 2, "{network}");
    assert_eq!(network["waiting"], 3, "{network}");
    assert_eq!(network["missing"], 2, "{network}");
    // Each group ID counts once: two readable files and the one that cannot be read.
    assert_eq!(network["capacity"]["group_places"]["used"], 3, "{network}");
    assert_eq!(network["capacity"]["group_places"]["limit"], 16);
    assert_eq!(network["capacity"]["pending_invitations"]["used"], 0);
    assert_eq!(
        network["capacity"]["closed_invitations"]["limit"],
        crate::groups::MAX_CLOSED_INVITATIONS
    );
    assert_eq!(network["invitations"]["inbound"], 0);
    // The pinned contact is a member of both readable groups and has no route to them.
    assert_eq!(network["members_without_route"], 2, "{network}");
    assert_eq!(network["keys"]["pending"], 0);
    // Counters read memory: the status does not wait for the next request and stays small.
    assert!(serde_json::to_vec(&network).unwrap().len() < 2048);
    a.stop().await;
    start(&mut a, &[&b], true, false).await;
    timeout(Duration::from_secs(8), async {
        while a.node().status()["group_network"]["groups_checked"] != 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let network = a.node().status()["group_network"].clone();
    assert_eq!(network["members_without_route"], 0, "{network}");
    // The waiting copies were saved with the groups.
    assert_eq!(network["waiting"], 3, "{network}");
    assert_eq!(network["missing"], 2, "{network}");
    assert_eq!(network["capacity"]["group_places"]["used"], 3, "{network}");
}

// ----- the app status (D-39) ----------------------------------------------------------------

async fn app_call(peer: &Peer, request: &AppRequest) -> Response {
    let mut stream = UnixStream::connect(peer.dir.0.join("control.sock.app"))
        .await
        .unwrap();
    wire::write(&mut stream, request).await.unwrap();
    wire::read::<Response, _>(&mut stream).await.unwrap()
}

fn copy_of(pass: &AppPass) -> AppPass {
    serde_json::from_value(serde_json::to_value(pass).unwrap()).unwrap()
}

/// Ask for access to `channel` and have the owner approve the app for `contact` (no groups).
async fn approved_app(peer: &Peer, channel: &str, contact: NodeId) -> (Uuid, AppPass) {
    let issued = app_call(
        peer,
        &AppRequest::RequestAccess {
            channel: channel.parse().unwrap(),
        },
    )
    .await
    .result
    .unwrap();
    let id: Uuid = serde_json::from_value(issued["request_id"].clone()).unwrap();
    let pass: AppPass = serde_json::from_value(issued["pass"].clone()).unwrap();
    request(
        peer,
        Request::AppApprove {
            request_id: id,
            contacts: vec![contact],
        },
    )
    .await;
    (id, pass)
}

async fn status_of(peer: &Peer, pass: &AppPass, start: usize) -> Response {
    app_call(
        peer,
        &AppRequest::GroupStatus {
            pass: copy_of(pass),
            start,
        },
    )
    .await
}

fn rows(response: &Response) -> Vec<Value> {
    assert!(response.ok, "{:?}", response.error);
    response.result.as_ref().unwrap()["groups"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_status_needs_the_grant_shows_only_its_channel_and_stops_when_it_is_cleared() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let chat = create(&a, "Chat group", "org.example.chat").await;
    let notes = create(&a, "Notes group", "org.example.notes").await;
    add(&a, chat, &b).await;
    let (chat_request, chat_pass) = approved_app(&a, "org.example.chat", b.id).await;
    let (notes_request, notes_pass) = approved_app(&a, "org.example.notes", b.id).await;

    // Off by default: an approved app with contacts has no groups permission.
    let refused = status_of(&a, &chat_pass, 0).await;
    assert!(!refused.ok);
    let error = refused.error.unwrap();
    assert!(error.contains("groups permission"), "{error}");
    assert!(!error.contains(&chat.to_string()), "{error}");
    let listed = request(
        &a,
        Request::AppList {
            start: None,
            revision: None,
        },
    )
    .await;
    assert!(
        listed["apps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|app| app.get("groups").is_none())
    );

    // The owner sets the permission (the list then shows it); the app sees its own channel and nothing else.
    request(
        &a,
        Request::AppGroups {
            request_id: chat_request,
            enabled: true,
        },
    )
    .await;
    let listed = request(
        &a,
        Request::AppList {
            start: None,
            revision: None,
        },
    )
    .await;
    let shown = listed["apps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|app| app["groups"] == true)
        .count();
    assert_eq!(shown, 1);
    let reply = status_of(&a, &chat_pass, 0).await;
    let rows_now = rows(&reply);
    assert_eq!(
        rows_now,
        [
            json!({"group": chat, "name": "Chat group", "owner_is_member": true,
            "key_approval_needed": false})
        ]
    );
    assert_eq!(reply.result.as_ref().unwrap()["next_start"], Value::Null);
    // The other app has no permission, so it learns nothing, and then only its own group.
    assert!(!status_of(&a, &notes_pass, 0).await.ok);
    request(
        &a,
        Request::AppGroups {
            request_id: notes_request,
            enabled: true,
        },
    )
    .await;
    let notes_rows = rows(&status_of(&a, &notes_pass, 0).await);
    assert_eq!(notes_rows.len(), 1);
    assert_eq!(notes_rows[0]["group"], json!(notes));
    // Paging: a start past the end gives no rows.
    assert!(rows(&status_of(&a, &chat_pass, 1).await).is_empty());
    // Approving again with other contacts leaves the permission as it was.
    request(
        &a,
        Request::AppApprove {
            request_id: chat_request,
            contacts: Vec::new(),
        },
    )
    .await;
    assert_eq!(rows(&status_of(&a, &chat_pass, 0).await), rows_now);
    // A restart keeps it.
    a.stop().await;
    start(&mut a, &[&b], false, true).await;
    assert_eq!(rows(&status_of(&a, &chat_pass, 0).await), rows_now);

    // Clearing the permission stops the replies at once; setting it again restores them.
    request(
        &a,
        Request::AppGroups {
            request_id: chat_request,
            enabled: false,
        },
    )
    .await;
    assert!(!status_of(&a, &chat_pass, 0).await.ok);
    request(
        &a,
        Request::AppGroups {
            request_id: chat_request,
            enabled: true,
        },
    )
    .await;
    assert_eq!(rows(&status_of(&a, &chat_pass, 0).await), rows_now);
    // Revoking the app removes the pass and the permission with it, and a new request starts
    // with no permission.
    request(
        &a,
        Request::AppRevoke {
            request_id: chat_request,
        },
    )
    .await;
    assert!(!status_of(&a, &chat_pass, 0).await.ok);
    let (fresh_request, fresh_pass) = approved_app(&a, "org.example.chat", b.id).await;
    assert!(!status_of(&a, &fresh_pass, 0).await.ok);
    // A pending request cannot hold the permission, and an unknown one is refused.
    let pending = app_call(
        &a,
        &AppRequest::RequestAccess {
            channel: "org.example.pending".parse().unwrap(),
        },
    )
    .await
    .result
    .unwrap();
    let pending: Uuid = serde_json::from_value(pending["request_id"].clone()).unwrap();
    for id in [pending, Uuid::new_v4()] {
        let response = a
            .node()
            .request(Request::AppGroups {
                request_id: id,
                enabled: true,
            })
            .await;
        assert!(!response.ok);
    }
    let _ = fresh_request;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_status_is_the_same_whether_or_not_the_owner_has_blocked_anyone() {
    let (mut a, b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c], false, true).await;
    let group = create(&a, "Chat group", "org.example.chat").await;
    add(&a, group, &b).await;
    add(&a, group, &c).await;
    // A pending replacement for b: removed, and an unapproved identity added in its place.
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    let successor = Identity::generate().unwrap();
    a.node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: successor.public_key(),
                replaces: Some(b.id),
                label: String::new(),
            }),
        )
        .await
        .unwrap();
    let (id, pass) = approved_app(&a, "org.example.chat", c.id).await;
    request(
        &a,
        Request::AppGroups {
            request_id: id,
            enabled: true,
        },
    )
    .await;
    let before = status_of(&a, &pass, 0).await;
    assert_eq!(rows(&before)[0]["key_approval_needed"], true);
    let before = serde_json::to_vec(&before).unwrap();

    // Blocking a member, the removed old identity and the replacement changes nothing the app can
    // see: not a flag, not a field, not a byte.
    for contact in [c.id, b.id, successor.id()] {
        request(&a, Request::ContactBlock { contact }).await;
        assert_eq!(
            serde_json::to_vec(&status_of(&a, &pass, 0).await).unwrap(),
            before
        );
    }
    // The owner's own screens do show the blocks.
    let shown = show(&a, group).await;
    assert_eq!(exchange_of(&shown, c.id), "blocked");
    // Routes, route loss and a restart change nothing either.
    a.stop().await;
    start(&mut a, &[&b, &c], true, true).await;
    assert_eq!(
        serde_json::to_vec(&status_of(&a, &pass, 0).await).unwrap(),
        before
    );
    request(&a, Request::ContactUnblock { contact: c.id }).await;
    assert_eq!(
        serde_json::to_vec(&status_of(&a, &pass, 0).await).unwrap(),
        before
    );
    // Only the owner's key decision changes the flag.
    let event = hex::encode(
        pathweft_core::group::Event::decode(
            &hex::decode(
                request(&a, Request::GroupExport { group, start: 0 }).await["events"]
                    .as_array()
                    .unwrap()
                    .last()
                    .unwrap()
                    .as_str()
                    .unwrap(),
            )
            .unwrap(),
        )
        .unwrap()
        .id(),
    );
    request(
        &a,
        Request::GroupKeyReject {
            group,
            old: b.id,
            new: successor.id(),
            event,
        },
    )
    .await;
    assert_eq!(
        rows(&status_of(&a, &pass, 0).await)[0]["key_approval_needed"],
        false
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_status_with_no_grant_or_no_groups_gives_nothing_away() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let (id, pass) = approved_app(&a, "org.example.chat", b.id).await;
    request(
        &a,
        Request::AppGroups {
            request_id: id,
            enabled: true,
        },
    )
    .await;
    // A node with no group yet answers an empty list, not an error.
    let reply = status_of(&a, &pass, 0).await;
    assert!(rows(&reply).is_empty());
    // A pass that is not known is refused like every other app request.
    let stranger: AppPass = serde_json::from_value(json!("ab".repeat(32))).unwrap();
    let refused = status_of(&a, &stranger, 0).await;
    assert!(!refused.ok);
    // A group the owner created appears at once, with the name its signed create gave it.
    let group = create(&a, "Fresh", "org.example.chat").await;
    let reply = rows(&status_of(&a, &pass, 0).await);
    assert_eq!(reply.len(), 1);
    assert_eq!(reply[0]["group"], json!(group));
    assert_eq!(reply[0]["name"], "Fresh");
    assert_eq!(reply[0]["owner_is_member"], true);
    // Once the owner leaves, the app still sees the group, now with the owner flag false.
    add(&a, group, &b).await;
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    request(&a, Request::GroupLeave { group }).await;
    let reply = rows(&status_of(&a, &pass, 0).await);
    assert_eq!(reply[0]["owner_is_member"], false);
}

/// The invitation workflow is part of "invitation cleanup": blocking the inviter closes a waiting
/// inbound offer, and blocking an invited contact closes the outbound offer to them (E-74 review
/// L3). Neither may show in the app status, and neither may be a way to learn about a block.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_status_is_the_same_through_invitations_and_the_cleanup_a_block_causes() {
    let (mut a, b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut c, &[&a], true, false).await;
    start(&mut a, &[&b, &c], true, true).await;
    let own = create(&a, "Mine", "org.example.chat").await;
    let theirs = create(&c, "Theirs", "org.example.chat").await;
    let (id, pass) = approved_app(&a, "org.example.chat", c.id).await;
    request(
        &a,
        Request::AppGroups {
            request_id: id,
            enabled: true,
        },
    )
    .await;
    let bytes = |response: Response| serde_json::to_vec(&response).unwrap();
    let before = bytes(status_of(&a, &pass, 0).await);
    assert_eq!(
        rows(&status_of(&a, &pass, 0).await)
            .iter()
            .map(|row| row["group"].clone())
            .collect::<Vec<_>>(),
        [json!(own)]
    );

    // An outbound invitation from a to b for a's group, and an inbound one from c.
    request(
        &a,
        Request::GroupInvite {
            group: own,
            contact: Some(b.id),
            card: None,
            label: String::new(),
            via: None,
            lifetime_ms: None,
        },
    )
    .await;
    let invited = request(
        &c,
        Request::GroupInvite {
            group: theirs,
            contact: Some(a.id),
            card: None,
            label: String::new(),
            via: None,
            lifetime_ms: None,
        },
    )
    .await;
    request(
        &a,
        Request::GroupInviteImport {
            reference: invited["reference"].as_str().unwrap().to_owned(),
            via: Some(c.addr),
        },
    )
    .await;
    let counts = |a: &Peer| a.node().status()["group_network"]["invitations"].clone();
    timeout(Duration::from_secs(8), async {
        while counts(&a)["inbound"] != 1 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(counts(&a)["outbound"], 1, "{}", counts(&a));
    // Waiting invitations do not change what the app sees.
    assert_eq!(bytes(status_of(&a, &pass, 0).await), before);

    // Blocking the inviter closes the inbound offer; the reply stays as it was.
    request(&a, Request::ContactBlock { contact: c.id }).await;
    assert_eq!(counts(&a)["inbound"], 0, "{}", counts(&a));
    assert_eq!(counts(&a)["closed"], 1, "{}", counts(&a));
    assert_eq!(bytes(status_of(&a, &pass, 0).await), before);
    // Blocking the invited contact closes the offer to them; the reply stays the same too.
    request(&a, Request::ContactBlock { contact: b.id }).await;
    assert_eq!(counts(&a)["outbound"], 0, "{}", counts(&a));
    assert_eq!(bytes(status_of(&a, &pass, 0).await), before);
    request(&a, Request::ContactUnblock { contact: b.id }).await;
    request(&a, Request::ContactUnblock { contact: c.id }).await;
    assert_eq!(bytes(status_of(&a, &pass, 0).await), before);
    // The owner's own screen does show the closed invitations.
    assert_eq!(counts(&a)["closed"], 2);
}
