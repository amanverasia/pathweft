use super::*;

fn relay(address: Option<SocketAddr>) -> MailboxRelay {
    MailboxRelay {
        public_key: Identity::generate().unwrap().public_key(),
        address,
    }
}

fn direct_relay() -> MailboxRelay {
    relay(Some(SocketAddr::new(
        std::net::Ipv4Addr::new(192, 168, 253, 253).into(),
        47001,
    )))
}

fn learned_envelope(
    contact: &Identity,
    state: &State,
    seq: u64,
    target: Option<(MailboxRelay, Uuid)>,
) -> Envelope {
    let update = ContactMailbox::signed(
        contact,
        state.identity.id(),
        Uuid::new_v4(),
        seq,
        target.map(|(relay, label)| (relay.public_key, relay.address, label)),
    )
    .unwrap();
    let id = update.id().unwrap();
    contact
        .seal_with_id(
            state.identity.public_key(),
            Payload::ContactMailbox(update),
            id,
        )
        .unwrap()
}

async fn start_local(protected_links: bool, contact: &Identity) -> (Peer, Arc<State>) {
    let mut node = Peer::new("local");
    start_peer_config(&mut node, |cfg| {
        cfg.contacts = vec![contact.public_key()];
        cfg.protected_links = protected_links;
    })
    .await;
    let state = node.node().state.clone();
    node.stop().await;
    (node, state)
}

fn ordering_config(contact: &Identity, cfg: &mut Config) {
    cfg.contacts = vec![contact.public_key()];
    cfg.protected_links = true;
    cfg.forward_secrecy = true;
}

async fn learn_direct(contact: &Identity, state: &State) {
    state
        .received(learned_envelope(
            contact,
            state,
            1,
            Some((direct_relay(), Uuid::new_v4())),
        ))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_blocked() {
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(true, &contact).await;
    learn_direct(&contact, &state).await;
    assert!(state.mailbox_drop_status(contact.id())["reason"].is_null());
    state.blocks.lock().unwrap().block(contact.id()).unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["state"], "blocked");
    assert_eq!(status["reason"], "blocked");
    assert!(state.effective_drop(contact.id()).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_pin_needed() {
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(true, &contact).await;
    learn_direct(&contact, &state).await;
    assert!(state.mailbox_drop_status(contact.id())["reason"].is_null());
    state.contacts.write().unwrap().remove(&contact.id());
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["state"], "pin_needed");
    assert_eq!(status["reason"], "pin_needed");
    assert!(state.effective_drop(contact.id()).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_receive_ordering_lost() {
    let contact = Identity::generate().unwrap();
    let mut node = Peer::new("local");
    start_peer_config(&mut node, |cfg| ordering_config(&contact, cfg)).await;
    let state = node.node().state.clone();
    learn_direct(&contact, &state).await;
    assert!(state.mailbox_drop_status(contact.id())["reason"].is_null());
    node.stop().await;
    let path = storage::state_path(&state.control_socket, ".mailbox-drops.json").unwrap();
    fs::remove_file(path).unwrap();
    start_peer_config(&mut node, |cfg| ordering_config(&contact, cfg)).await;
    let state = node.node().state.clone();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["state"], "manual_only");
    assert_eq!(status["receive_ordering_lost"], true);
    assert_eq!(status["reason"], "receive_ordering_lost");
    assert!(state.effective_drop(contact.id()).is_none());
    node.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_manual_only() {
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(true, &contact).await;
    learn_direct(&contact, &state).await;
    state
        .advertisements
        .lock()
        .unwrap()
        .require_manual(contact.id())
        .unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "learned");
    assert_eq!(status["state"], "manual_only");
    assert_eq!(status["reason"], "manual_only");
    assert!(state.effective_drop(contact.id()).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_manual_override() {
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(true, &contact).await;
    learn_direct(&contact, &state).await;
    let manual = relay(Some(SocketAddr::new(
        std::net::Ipv4Addr::LOCALHOST.into(),
        47002,
    )));
    let manual_label = Uuid::new_v4();
    state
        .mailbox_drop_set(contact.id(), manual, manual_label)
        .unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "manual");
    assert_eq!(status["state"], "manual");
    assert_eq!(status["reason"], "manual_override");
    let want = serde_json::to_value(DropTarget {
        contact: contact.id(),
        relay: manual,
        label: manual_label,
    })
    .unwrap();
    assert_eq!(status["target"], want);
    let effective = state.effective_drop(contact.id()).unwrap();
    assert_eq!(effective.relay, manual);
    assert_eq!(effective.label, manual_label);
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_manual_clear_paused() {
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(true, &contact).await;
    learn_direct(&contact, &state).await;
    state.mailbox_drop_clear(contact.id()).unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "suppressed");
    assert_eq!(status["state"], "suppressed");
    assert_eq!(status["reason"], "manual_clear_paused");
    assert!(state.effective_drop(contact.id()).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_withdrawn() {
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(true, &contact).await;
    learn_direct(&contact, &state).await;
    state
        .received(learned_envelope(&contact, &state, 2, None))
        .await
        .unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "withdrawn");
    assert_eq!(status["state"], "withdrawn");
    assert_eq!(status["reason"], "withdrawn");
    assert!(state.effective_drop(contact.id()).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_protected_links_off() {
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(false, &contact).await;
    learn_direct(&contact, &state).await;
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "learned");
    assert_eq!(status["state"], "route_or_approval_needed");
    assert_eq!(status["reason"], "protected_links_off");
    assert!(state.effective_drop(contact.id()).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_route_needed() {
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(true, &contact).await;
    state
        .received(learned_envelope(
            &contact,
            &state,
            1,
            Some((relay(None), Uuid::new_v4())),
        ))
        .await
        .unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "learned");
    assert_eq!(status["state"], "route_or_approval_needed");
    assert_eq!(status["reason"], "route_needed");
    assert!(state.effective_drop(contact.id()).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_address_not_direct() {
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(true, &contact).await;
    let local = relay(Some(SocketAddr::new(
        std::net::Ipv4Addr::LOCALHOST.into(),
        47003,
    )));
    state
        .received(learned_envelope(
            &contact,
            &state,
            1,
            Some((local, Uuid::new_v4())),
        ))
        .await
        .unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "learned");
    assert_eq!(status["state"], "route_or_approval_needed");
    assert_eq!(status["reason"], "address_not_direct");
    assert!(state.effective_drop(contact.id()).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_route_key_with_protected_links_off_is_null() {
    let contact = Identity::generate().unwrap();
    let route = relay(None);
    let mut node = Peer::new("local");
    let route_identity = node.dir.0.join("route-identity");
    storage::save_identity(&route_identity, &Identity::generate().unwrap()).unwrap();
    start_peer_config(&mut node, |cfg| {
        cfg.contacts = vec![contact.public_key()];
        cfg.protected_links = false;
        cfg.discovery = true;
        cfg.mailbox_route = Some(mailbox::MailboxRoute {
            relay_key: route.public_key,
            identity: route_identity.clone(),
        });
    })
    .await;
    let state = node.node().state.clone();
    node.stop().await;
    let label = Uuid::new_v4();
    state
        .received(learned_envelope(&contact, &state, 1, Some((route, label))))
        .await
        .unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "learned");
    assert!(status["reason"].is_null(), "{status}");
    assert!(status["target"].is_object());
    assert!(status["target"]["relay"]["address"].is_null());
    let target = state.effective_drop(contact.id()).unwrap();
    assert_eq!(target.relay.public_key, route.public_key);
    assert_eq!(target.relay.address, None);
    assert_eq!(target.label, label);
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_outgoing_ordering_lost_keeps_usable_learned_target() {
    let contact = Identity::generate().unwrap();
    let mut node = Peer::new("local");
    start_peer_config(&mut node, |cfg| ordering_config(&contact, cfg)).await;
    let state = node.node().state.clone();
    let label = Uuid::new_v4();
    let direct = direct_relay();
    state
        .received(learned_envelope(&contact, &state, 1, Some((direct, label))))
        .await
        .unwrap();
    assert!(state.mailbox_drop_status(contact.id())["reason"].is_null());
    node.stop().await;
    let path = storage::state_path(&state.control_socket, ".mailbox-advertisements.json").unwrap();
    fs::remove_file(path).unwrap();
    start_peer_config(&mut node, |cfg| ordering_config(&contact, cfg)).await;
    let state = node.node().state.clone();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "learned");
    assert_eq!(status["state"], "manual_only");
    assert_eq!(status["send_ordering_lost"], true);
    assert_eq!(status["receive_ordering_lost"], false);
    assert!(status["reason"].is_null(), "{status}");
    assert_eq!(status["target"]["label"], json!(label));
    let target = state.effective_drop(contact.id()).unwrap();
    assert_eq!(target.label, label);
    assert_eq!(target.relay, direct);
    node.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_precedence_with_overlapping_conditions() {
    // A missing address with no matching route and Protected Links off reports route_needed.
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(false, &contact).await;
    state
        .received(learned_envelope(
            &contact,
            &state,
            1,
            Some((relay(None), Uuid::new_v4())),
        ))
        .await
        .unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["reason"], "route_needed");
    assert!(status["target"].is_null());
    assert!(state.effective_drop(contact.id()).is_none());

    // A per-contact manual-only setting wins over Protected Links being off.
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(false, &contact).await;
    learn_direct(&contact, &state).await;
    state
        .advertisements
        .lock()
        .unwrap()
        .require_manual(contact.id())
        .unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["state"], "manual_only");
    assert_eq!(status["reason"], "manual_only");
    assert!(status["target"].is_null());
    assert!(state.effective_drop(contact.id()).is_none());

    // A block wins over the manual override and the saved learned target.
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(true, &contact).await;
    learn_direct(&contact, &state).await;
    state
        .mailbox_drop_set(
            contact.id(),
            relay(Some(SocketAddr::new(
                std::net::Ipv4Addr::LOCALHOST.into(),
                47004,
            ))),
            Uuid::new_v4(),
        )
        .unwrap();
    assert_eq!(
        state.mailbox_drop_status(contact.id())["reason"],
        "manual_override"
    );
    state.blocks.lock().unwrap().block(contact.id()).unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["state"], "blocked");
    assert_eq!(status["reason"], "blocked");
    assert!(status["target"].is_null());
    assert!(state.effective_drop(contact.id()).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_is_absent_when_learned_target_is_usable() {
    let contact = Identity::generate().unwrap();
    let (_node, state) = start_local(true, &contact).await;
    assert!(state.mailbox_drop_status(contact.id())["reason"].is_null());
    learn_direct(&contact, &state).await;
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "learned");
    assert!(status["target"].is_object());
    assert!(status["reason"].is_null());
    assert!(state.effective_drop(contact.id()).is_some());
}

/// E-37: the exact reason is owner-only. Apps have no request for it and their replies never
/// include it, on both the desktop app protocol and the Android in-process path.
#[tokio::test(flavor = "multi_thread")]
async fn mailbox_drop_reason_is_not_exposed_to_the_app_interface() {
    let contact = Identity::generate().unwrap();
    let mut node = Peer::new("local");
    start_manual_peer(&mut node, &[], Vec::new(), false, true).await;
    let added = node
        .node()
        .request(Request::AddContact {
            public_key: contact.public_key(),
        })
        .await;
    assert!(added.ok, "{:?}", added.error);
    let state = node.node().state.clone();
    let chat: AppChannel = "org.example.chat".parse().unwrap();
    let mut requested = state
        .apps()
        .unwrap()
        .lock()
        .unwrap()
        .request(chat.clone())
        .unwrap();
    let request_id: Uuid = serde_json::from_value(requested["request_id"].take()).unwrap();
    let approved = node
        .node()
        .request(Request::AppApprove {
            request_id,
            contacts: vec![contact.id()],
        })
        .await;
    assert!(approved.ok, "{:?}", approved.error);

    state
        .advertisements
        .lock()
        .unwrap()
        .require_manual(contact.id())
        .unwrap();
    let owner = node
        .node()
        .request(Request::MailboxDropStatus {
            contact: contact.id(),
        })
        .await;
    assert_eq!(owner.result.unwrap()["reason"], "manual_only");

    let queued = node
        .node()
        .request_for_app(
            chat.clone(),
            &[contact.id()],
            AppOperation::Queue {
                to: contact.id(),
                message: "app message".into(),
                lifetime_ms: None,
                hops: None,
            },
        )
        .await;
    assert!(queued.ok, "{:?}", queued.error);
    assert!(!queued.result.unwrap().to_string().contains("\"reason\""));
    let outbox = node
        .node()
        .request_for_app(chat.clone(), &[contact.id()], AppOperation::Outbox {})
        .await;
    assert!(outbox.ok, "{:?}", outbox.error);
    let outbox_text = outbox.result.unwrap().to_string();
    assert!(!outbox_text.contains("\"reason\""));
    assert!(!outbox_text.contains("\"mailbox\""));

    let pass = "ab".repeat(32);
    for command in [
        "mailbox_drop_status",
        "mailbox_drop_reason",
        "mailbox_drop_set",
        "mailbox_drop_clear",
        "mailbox_drop_automatic",
        "mailbox_drop_manual_only",
        "mailbox_drop_retry",
        "mailbox_drops",
    ] {
        assert!(
            serde_json::from_value::<AppRequest>(json!({
                "command": command,
                "pass": pass,
                "contact": contact.id()
            }))
            .is_err(),
            "desktop app protocol accepted {command}"
        );
        assert!(
            serde_json::from_value::<AppOperation>(json!({
                "command": command,
                "contact": contact.id()
            }))
            .is_err(),
            "Android app operation accepted {command}"
        );
    }
    assert!(
        !crate::APP_FEATURES
            .iter()
            .any(|feature| feature.contains("mailbox"))
    );
    node.stop().await;
}
