//! App-created groups use the grant's signed channel. A request to add a
//! contact is only an invitation until the recipient approves the exact add.
use super::super::group_messages::{group_of, wait_delivered};
use super::reads::{grant, message, read};
use super::writes::change_while_waiting;
use super::*;

fn new_group(pass: &AppPass) -> AppRequest {
    AppRequest::GroupCreate {
        pass: copy_of(pass),
        name: "Team".into(),
    }
}

fn invite(pass: &AppPass, group: NodeId, contact: NodeId) -> AppRequest {
    AppRequest::GroupAdd {
        pass: copy_of(pass),
        group,
        contact,
    }
}

async fn create_for(a: &Peer, pass: &AppPass) -> NodeId {
    let result = read(a, new_group(pass)).await;
    assert_eq!(result.as_object().unwrap().len(), 1);
    serde_json::from_value(result["group"].clone()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_create_uses_the_current_grant_and_signs_only_its_channel() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false, true).await;
    let (request_id, pass) = grant(&a, "org.example.chat", b.id).await;
    let (_, other) = grant(&a, "org.example.notes", b.id).await;
    let mut invalid = serde_json::to_value(new_group(&pass)).unwrap();
    invalid["channel"] = json!("org.example.notes");
    assert!(serde_json::from_value::<AppRequest>(invalid).is_err());
    {
        // Pause before a new group has any ID or transaction lock of its own.
        let state = &a.node().state;
        let held = state.groups.hold_operations_for_test().await;
        let mut pending = std::pin::pin!(state.app_request(new_group(&pass)));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        request(
            &a,
            Request::AppGroups {
                request_id,
                enabled: false,
            },
        )
        .await;
        drop(held);
        assert_eq!(
            pending.await.error.as_deref(),
            Some(APP_NO_GROUPS_PERMISSION)
        );
        assert!(state.groups.held_groups().is_empty());
    }
    request(
        &a,
        Request::AppGroups {
            request_id,
            enabled: true,
        },
    )
    .await;
    let group = create_for(&a, &pass).await;
    a.stop().await;
    start(&mut a, &[&b], false, true).await;
    assert!(rows(&status_of(&a, &other, 0).await).is_empty());
    let rows = rows(&status_of(&a, &pass, 0).await);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["group"], json!(group));
    assert_eq!(rows[0]["name"], "Team");
    assert_eq!(rows[0]["owner_is_member"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_add_needs_the_granted_pin_and_admin_role_at_commit() {
    let (mut a, mut b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c], true, true).await;
    start(&mut b, &[&a, &c], true, true).await;
    let group = group_of(&a, &[&b]).await;
    let (request_id, pass) = grant(&a, "test.groups", c.id).await;
    let (_, wrong) = grant(&a, "test.other", c.id).await;
    let (_, member) = grant(&b, "test.groups", c.id).await;
    let refused = app_call(&a, &invite(&wrong, group, c.id)).await;
    assert_eq!(
        refused.error.as_deref(),
        Some("group unavailable to this app")
    );
    assert!(!app_call(&b, &invite(&member, group, c.id)).await.ok);
    let ungranted = app_call(&a, &invite(&pass, group, b.id)).await;
    assert_eq!(
        ungranted.error.as_deref(),
        Some("recipient is outside the app grant")
    );
    request(&a, Request::ContactBlock { contact: c.id }).await;
    assert_eq!(
        app_call(&a, &invite(&pass, group, c.id)).await.error,
        ungranted.error
    );
    request(&a, Request::ContactUnblock { contact: c.id }).await;
    change_while_waiting(
        &a,
        group,
        invite(&pass, group, c.id),
        Request::ContactBlock { contact: c.id },
    )
    .await;
    request(&a, Request::ContactUnblock { contact: c.id }).await;
    change_while_waiting(
        &a,
        group,
        invite(&pass, group, c.id),
        Request::AppApprove {
            request_id,
            contacts: vec![b.id],
        },
    )
    .await;
    request(
        &a,
        Request::AppApprove {
            request_id,
            contacts: vec![c.id],
        },
    )
    .await;
    change_while_waiting(
        &a,
        group,
        invite(&pass, group, c.id),
        Request::AppRevoke { request_id },
    )
    .await;
    for peer in [&a, &b] {
        assert_eq!(
            request(peer, Request::GroupInvitations).await["invitations"],
            json!([])
        );
        assert_eq!(
            show(peer, group).await["members"].as_array().unwrap().len(),
            2
        );
    }
    // A saved grant can outlive a pin removed from the startup configuration.
    let (_, pass) = grant(&a, "test.groups", c.id).await;
    a.stop().await;
    start(&mut a, &[&b], false, true).await;
    assert_eq!(
        app_call(&a, &invite(&pass, group, c.id)).await.error,
        ungranted.error
    );
    assert_eq!(
        request(&a, Request::GroupInvitations).await["invitations"],
        json!([])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_add_rechecks_the_group_before_reserving_an_invitation() {
    let (mut a, b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c], false, true).await;
    let (_, pass) = grant(&a, "test.groups", c.id).await;
    let group = create_for(&a, &pass).await;
    add(&a, group, &b).await;
    // Suspend the app between its first membership read and reservation.
    // The owner stays an admin, but the signed ancestry is now out of date.
    let state = &a.node().state;
    let held = state.invitations.operations.lock().await;
    let mut pending = std::pin::pin!(state.app_request(invite(&pass, group, c.id)));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(pending.as_mut().poll(&mut cx).is_pending());
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    drop(held);
    assert_eq!(
        pending.await.error.as_deref(),
        Some("group changed; retry the invitation")
    );
    assert_eq!(
        request(&a, Request::GroupInvitations).await["invitations"],
        json!([])
    );
    let query = invite(&pass, group, c.id);
    assert_eq!(
        app_call(&a, &query).await.result,
        Some(json!({"invited":true}))
    );
    let saved = request(&a, Request::GroupInvitations).await;
    // E-74: the group may have several open, but one person only one.
    assert_eq!(
        app_call(&a, &query).await.error.as_deref(),
        Some("this person already has an outstanding invitation to the group")
    );
    assert_eq!(request(&a, Request::GroupInvitations).await, saved);
}

async fn paired(peer: &mut Peer, other: &Peer) {
    start_identity_peer(
        peer,
        &[other],
        vec![Route {
            destination: other.id,
            via: other.addr,
            expected_peer: Some(other.key),
        }],
        true,
        true,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_add_is_an_invitation_and_only_owner_consent_publishes_the_add() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    paired(&mut a, &b).await;
    paired(&mut b, &a).await;
    let (_, pass) = grant(&a, "test.groups", b.id).await;
    let (_, peer_pass) = grant(&b, "test.groups", a.id).await;
    let group = create_for(&a, &pass).await;
    let query = invite(&pass, group, b.id);
    for field in ["label", "via", "card", "channel"] {
        let mut value = serde_json::to_value(&query).unwrap();
        value[field] = json!("not app supplied");
        assert!(serde_json::from_value::<AppRequest>(value).is_err());
    }
    assert_eq!(read(&a, query).await, json!({"invited":true}));
    // The app returns after the local save. Wait for the worker's completed
    // handoff before advancing just the test peers' exchange budgets.
    timeout(Duration::from_secs(10), async {
        loop {
            let sent = request(&a, Request::GroupInvitations).await;
            if sent["invitations"][0]["phase"] == "delivered" {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("contact did not receive the invitation");
    assert_eq!(
        show(&a, group).await["members"].as_array().unwrap().len(),
        1
    );
    assert!(rows(&status_of(&b, &peer_pass, 0).await).is_empty());
    let step = || {
        for peer in [&a, &b] {
            peer.node()
                .state
                .invitations
                .advance_pacing_for_test(Duration::from_millis(groupnet::EXCHANGE_INTERVAL_MS));
        }
    };
    step();
    b.node().state.invitation_pass().await;
    let incoming = request(&b, Request::GroupInvitations).await;
    let row = &incoming["invitations"][0];
    assert_eq!(row["phase"], "ready", "{incoming}");
    let offer: Uuid = serde_json::from_value(row["offer"].clone()).unwrap();
    for command in [
        "group_invite_accept",
        "group_invite_decline",
        "group_key_approve",
        "group_key_reject",
        "group_accept_key_change",
    ] {
        let attempted = json!({"command":command,"pass":peer_pass,"group":group,"offer":offer});
        let error = serde_json::from_value::<AppRequest>(attempted)
            .err()
            .unwrap();
        assert!(error.to_string().contains("unknown variant"), "{error}");
    }
    assert_eq!(
        show(&a, group).await["members"].as_array().unwrap().len(),
        1
    );
    step();
    request(
        &b,
        Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: Some(row["add_event_id"].as_str().unwrap().to_owned()),
        },
    )
    .await;
    assert_eq!(
        show(&a, group).await["members"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        rows(&status_of(&b, &peer_pass, 0).await)[0]["group"],
        json!(group)
    );
    let sent = read(
        &a,
        AppRequest::GroupSend {
            pass,
            group,
            text: "welcome".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    let id = sent["msg_id"].as_str().unwrap();
    wait_delivered(&a, group, id, 1).await;
    assert_eq!(
        read(&b, message(&peer_pass, group, id)).await["text"],
        "welcome"
    );
}
