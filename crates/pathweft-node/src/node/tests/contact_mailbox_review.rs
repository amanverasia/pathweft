use super::*;

fn relay(address: Option<SocketAddr>) -> MailboxRelay {
    MailboxRelay {
        public_key: Identity::generate().unwrap().public_key(),
        address,
    }
}

fn advertise(state: &State, contact: NodeId, relay: MailboxRelay, label: Uuid) {
    let info = mailbox::store::RedeemedInfo {
        labels: vec![label],
        max_labels: mailbox::DEFAULT_INVITE_LABELS,
        max_wait_ms: mailbox::DEFAULT_WAIT_MS,
    };
    {
        let mut client = state.mailbox_client.lock().unwrap();
        let path = storage::state_path(&state.control_socket, ".test-pickup").unwrap();
        client
            .save_active(state.identity.id(), relay, path, &info)
            .unwrap();
        client.set_contact_label(contact, label).unwrap();
    }
    state.record_confirmed_mailbox_labels(&[label]).unwrap();
}

fn signed(
    sender: &Identity,
    destination: NodeId,
    seq: u64,
    target: Option<(MailboxRelay, Uuid)>,
) -> ContactMailbox {
    ContactMailbox::signed(
        sender,
        destination,
        Uuid::new_v4(),
        seq,
        target.map(|(relay, label)| (relay.public_key, relay.address, label)),
    )
    .unwrap()
}

fn plain(sender: &Identity, key: PublicKey, update: ContactMailbox) -> Envelope {
    let id = update.id().unwrap();
    sender
        .seal_with_id(key, Payload::ContactMailbox(update), id)
        .unwrap()
}

#[tokio::test]
async fn contact_mailbox_failed_issue_reconciles_only_on_the_current_relay() {
    let mut node = Peer::new("local");
    let contact = Identity::generate().unwrap();
    start_peer_config(&mut node, |cfg| cfg.contacts = vec![contact.public_key()]).await;
    let state = node.node().state.clone();
    node.stop().await;
    let first = relay(None);
    let current = MailboxRelay {
        address: Some(node.addr),
        ..first
    };
    let stale = Identity::generate().unwrap().id();
    let stale_label = Uuid::new_v4();
    let label = Uuid::new_v4();
    {
        let mut ads = state.advertisements.lock().unwrap();
        ads.begin_issue(contact.id(), first, Uuid::new_v4())
            .unwrap();
        ads.begin_issue(stale, first, stale_label).unwrap();
        ads.begin_issue(contact.id(), current, label).unwrap();
        assert!(
            ads.begin_issue(contact.id(), current, Uuid::new_v4())
                .is_err()
        );
    }
    let info = mailbox::store::RedeemedInfo {
        labels: vec![label, stale_label],
        max_labels: mailbox::DEFAULT_INVITE_LABELS,
        max_wait_ms: mailbox::DEFAULT_WAIT_MS,
    };
    {
        let mut client = state.mailbox_client.lock().unwrap();
        let path = storage::state_path(&state.control_socket, ".test-pickup").unwrap();
        client
            .save_active(state.identity.id(), current, path, &info)
            .unwrap();
        // Reload the intent store to model a lost reply before the contact map was saved.
        *state.advertisements.lock().unwrap() =
            Advertisements::open(&state.control_socket, state.identity.id()).unwrap();
        state
            .confirm_pending_mailbox_labels(&mut client, current, &info.labels)
            .unwrap();
        assert_eq!(client.get().unwrap().contact_labels.len(), 1);
    }
    let original = state
        .advertisements
        .lock()
        .unwrap()
        .get(contact.id())
        .unwrap();
    state
        .advertisements
        .lock()
        .unwrap()
        .begin_issue(contact.id(), current, label)
        .unwrap();
    {
        let mut client = state.mailbox_client.lock().unwrap();
        state
            .confirm_pending_mailbox_labels(&mut client, current, &info.labels)
            .unwrap();
    }
    state.record_confirmed_mailbox_labels(&info.labels).unwrap();
    assert_eq!(
        state
            .advertisements
            .lock()
            .unwrap()
            .get(contact.id())
            .unwrap()
            .id,
        original.id
    );
    {
        let mut ads = state.advertisements.lock().unwrap();
        assert!(ads.pending().is_empty());
        assert_eq!(
            ads.get(contact.id()).unwrap().target,
            Some((current, label))
        );
        ads.begin_issue(contact.id(), current, Uuid::new_v4())
            .unwrap();
    }
    state.mailbox_leave().await.unwrap();
    assert!(state.advertisements.lock().unwrap().pending().is_empty());
}

#[tokio::test]
async fn contact_mailbox_missing_ordering_is_reported_and_stays_manual_after_restart() {
    for (missing, field) in [
        (".mailbox-drops.json", "receive_ordering_lost"),
        (".mailbox-advertisements.json", "send_ordering_lost"),
    ] {
        let mut node = Peer::new("local");
        let contact = Identity::generate().unwrap();
        let config = |cfg: &mut Config| {
            cfg.contacts = vec![contact.public_key()];
            cfg.forward_secrecy = true;
        };
        start_peer_config(&mut node, config).await;
        let state = &node.node().state;
        assert_eq!(state.mailbox_drop_status(contact.id())[field], false);
        let path = storage::state_path(&state.control_socket, missing).unwrap();
        node.stop().await;
        fs::remove_file(path).unwrap();
        for _ in 0..2 {
            start_peer_config(&mut node, config).await;
            let state = &node.node().state;
            assert_eq!(state.mailbox_drop_status(contact.id())[field], true);
            assert_eq!(
                state.mailbox_drop_status(contact.id())["state"],
                "manual_only"
            );
            let target = relay(Some(node.addr));
            state
                .mailbox_drop_set(contact.id(), target, Uuid::new_v4())
                .unwrap();
            assert_eq!(state.effective_drop(contact.id()).unwrap().relay, target);
            let response = state
                .request(Request::MailboxDropAutomatic {
                    contact: contact.id(),
                })
                .await;
            assert_eq!(response.ok, field == "send_ordering_lost");
            if !response.ok {
                assert_eq!(state.effective_drop(contact.id()).unwrap().relay, target);
            }
            node.stop().await;
        }
    }
}

#[tokio::test]
async fn contact_mailbox_block_cancels_outbound_and_unblock_queues_latest_clear() {
    let mut node = Peer::new("local");
    let contact = Identity::generate().unwrap();
    start_peer_config(&mut node, |cfg| cfg.contacts = vec![contact.public_key()]).await;
    let state = node.node().state.clone();
    node.stop().await;
    let target = relay(Some(node.addr));
    advertise(&state, contact.id(), target, Uuid::new_v4());
    let now = outbox::now_ms().unwrap();
    state.drive_mailbox_updates(now).await;
    let set = state
        .outbox
        .lock()
        .unwrap()
        .contact_mailbox_entry(contact.id())
        .unwrap()
        .message_id();
    state.contact_block(contact.id()).await.unwrap();
    let retry = state
        .request(Request::MailboxDropRetry {
            contact: contact.id(),
        })
        .await;
    assert!(retry.error.unwrap().contains("blocked"));
    state.drive_mailbox_updates(now).await;
    assert!(
        state
            .outbox
            .lock()
            .unwrap()
            .contact_mailbox_entry(contact.id())
            .is_none()
    );
    let clear = state
        .advertisements
        .lock()
        .unwrap()
        .get(contact.id())
        .unwrap();
    assert!(clear.target.is_none());
    assert_ne!(clear.id, set);
    state.contact_unblock(contact.id()).unwrap();
    state.drive_mailbox_updates(now).await;
    assert_eq!(
        state
            .outbox
            .lock()
            .unwrap()
            .contact_mailbox_entry(contact.id())
            .unwrap()
            .message_id(),
        clear.id
    );
    let fresh_label = Uuid::new_v4();
    advertise(&state, contact.id(), target, fresh_label);
    state.drive_mailbox_updates(now).await;
    let latest = state
        .advertisements
        .lock()
        .unwrap()
        .get(contact.id())
        .unwrap();
    assert_eq!(latest.target, Some((target, fresh_label)));
    assert!(latest.seq > clear.seq);
    assert_eq!(
        state
            .outbox
            .lock()
            .unwrap()
            .contact_mailbox_entry(contact.id())
            .unwrap()
            .message_id(),
        latest.id
    );
}

#[tokio::test]
async fn contact_mailbox_plain_rules_and_secure_requeue() {
    let mut node = Peer::new("local");
    let contact = Identity::generate().unwrap();
    start_peer_config(&mut node, |cfg| {
        cfg.contacts = vec![contact.public_key()];
        cfg.forward_secrecy = true;
    })
    .await;
    let state = node.node().state.clone();
    node.stop().await;
    let update = signed(&contact, node.id, 2, None);
    let plain_id = update.id().unwrap();
    state
        .received(plain(&contact, node.key, update))
        .await
        .unwrap();

    let conflict = signed(&contact, node.id, 2, Some((relay(None), Uuid::new_v4())));
    let conflict_id = conflict.id().unwrap();
    state
        .received(plain(&contact, node.key, conflict))
        .await
        .unwrap();
    assert_eq!(
        state
            .drops
            .lock()
            .unwrap()
            .receipt(contact.id(), conflict_id),
        None
    );
    assert_eq!(
        state.drops.lock().unwrap().receipt(contact.id(), plain_id),
        Some(false)
    );

    advertise(&state, contact.id(), relay(Some(node.addr)), Uuid::new_v4());
    let now = outbox::now_ms().unwrap();
    state.drive_mailbox_updates(now).await;
    let queued = state
        .outbox
        .lock()
        .unwrap()
        .contact_mailbox_entry(contact.id())
        .unwrap()
        .clone();
    assert!(!queued.has_secure_inner());

    let (session, header, ciphertext) =
        ratchet::start_session(&contact, node.key, None, *random_secret(), *random_secret())
            .unwrap()
            .encrypt(
                &Inner::ContactMailbox(signed(&contact, node.id, 1, None))
                    .to_bytes()
                    .unwrap(),
            )
            .unwrap();
    let packet = contact
        .seal(node.key, Payload::secure(&header, &ciphertext))
        .unwrap();
    state.received(packet).await.unwrap();
    assert!(state.mailbox_secure_required(contact.id()).await.unwrap());

    let now = outbox::now_ms().unwrap();
    state
        .outbox
        .lock()
        .unwrap()
        .attempt(queued.packet.id, now - 1000, None)
        .unwrap();
    assert!(
        state
            .outbox
            .lock()
            .unwrap()
            .begin_transmission(queued.packet.id, now)
            .unwrap()
    );
    let updates = node.events_named("dropped").len();
    for payload in [
        Payload::Receipt {
            message_id: queued.message_id(),
        },
        Payload::ReceiptRequest {
            message_id: plain_id,
        },
    ] {
        state
            .received(contact.seal(node.key, payload).unwrap())
            .await
            .unwrap();
    }
    assert_eq!(node.events_named("dropped").len(), updates);
    assert_eq!(
        state.mailbox_drop_status(contact.id())["outbound"],
        "waiting"
    );
    assert_ne!(
        state
            .outbox
            .lock()
            .unwrap()
            .contact_mailbox_entry(contact.id())
            .unwrap()
            .state,
        DeliveryState::Delivered
    );

    let rejected = signed(&contact, node.id, 3, None);
    let rejected_id = rejected.id().unwrap();
    state
        .received(plain(&contact, node.key, rejected))
        .await
        .unwrap();
    assert_eq!(
        state
            .drops
            .lock()
            .unwrap()
            .receipt(contact.id(), rejected_id),
        None
    );

    // A secure update at the existing sequence with different signed contents also loses.
    let conflict = signed(&contact, node.id, 2, Some((relay(None), Uuid::new_v4())));
    let conflict_id = conflict.id().unwrap();
    let (_, header, ciphertext) = session
        .encrypt(&Inner::ContactMailbox(conflict).to_bytes().unwrap())
        .unwrap();
    let packet = contact
        .seal(node.key, Payload::secure(&header, &ciphertext))
        .unwrap();
    state.received(packet).await.unwrap();
    assert_eq!(
        state
            .drops
            .lock()
            .unwrap()
            .receipt(contact.id(), conflict_id),
        None
    );
    assert_eq!(
        state.drops.lock().unwrap().receipt(contact.id(), plain_id),
        Some(false)
    );
    state
        .outbox
        .lock()
        .unwrap()
        .unconfirmed(queued.packet.id, Failure::Interrupted)
        .unwrap();
    state.process_outbox().await.unwrap();
    assert!(
        state
            .outbox
            .lock()
            .unwrap()
            .contact_mailbox_entry(contact.id())
            .is_none()
    );
    state.drive_mailbox_updates(now).await;
    let prepared = state
        .outbox
        .lock()
        .unwrap()
        .contact_mailbox_entry(contact.id())
        .unwrap()
        .clone();
    assert!(prepared.has_secure_inner());
    assert_eq!(prepared.message_id(), queued.message_id());
    let session_path = SessionStore::dir_for(&state.control_socket)
        .unwrap()
        .join(format!("{}.json", contact.id()));
    let mut raw: Value = serde_json::from_slice(&fs::read(&session_path).unwrap()).unwrap();
    raw["sessions"] = json!([]);
    raw["active"] = Value::Null;
    fs::write(&session_path, serde_json::to_vec(&raw).unwrap()).unwrap();
    let sessions = state.sessions.as_ref().unwrap();
    let guard = sessions.lock(contact.id()).await.unwrap();
    assert_eq!(
        state
            .reencrypt_locked(sessions, &guard, contact.id(), contact.public_key())
            .unwrap(),
        1
    );
    let repaired = state
        .outbox
        .lock()
        .unwrap()
        .contact_mailbox_entry(contact.id())
        .unwrap()
        .clone();
    assert_eq!(repaired.message_id(), prepared.message_id());
    assert_eq!(repaired.lifetime(), prepared.lifetime());
    assert_ne!(repaired.packet.id, prepared.packet.id);
}

#[tokio::test]
async fn contact_mailbox_protected_dial_policy_and_target_changes_in_outbox() {
    let contact = Identity::generate().unwrap();
    let mut node = Peer::new("local");
    let direct = relay(Some(SocketAddr::new(
        std::net::Ipv4Addr::new(192, 168, 253, 253).into(),
        node.addr.port(),
    )));
    let route = relay(None);
    let route_identity = node.dir.0.join("route-identity");
    storage::save_identity(&route_identity, &Identity::generate().unwrap()).unwrap();
    let config = |cfg: &mut Config| {
        cfg.contacts = vec![contact.public_key()];

        cfg.discovery = true;
        cfg.mailbox_route = Some(mailbox::MailboxRoute {
            relay_key: route.public_key,
            identity: route_identity.clone(),
        });
    };
    start_peer_config(&mut node, |cfg| config(cfg)).await;
    let state = node.node().state.clone();
    node.stop().await;
    let mut seq = 0;
    let mut update_target = |target| {
        seq += 1;
        plain(
            &contact,
            state.identity.public_key(),
            signed(&contact, state.identity.id(), seq, target),
        )
    };
    let label = Uuid::new_v4();
    state
        .received(update_target(Some((relay(Some(node.addr)), label))))
        .await
        .unwrap();
    assert!(state.effective_drop(contact.id()).is_none());
    state
        .received(update_target(Some((route, label))))
        .await
        .unwrap();
    assert_eq!(state.effective_drop(contact.id()).unwrap().relay, route);
    state
        .received(update_target(Some((direct, label))))
        .await
        .unwrap();
    assert_eq!(state.effective_drop(contact.id()).unwrap().relay, direct);

    let attach = |accepted| {
        let packet = state
            .identity
            .seal(contact.public_key(), Payload::text("mail".into(), None, 0))
            .unwrap();
        let id = packet.id;
        let now = outbox::now_ms().unwrap();
        let mut outbox = state.outbox.lock().unwrap();
        outbox.set_give_up_tries(1);
        outbox.enqueue(packet, outbox::MAX_TTL_MS, now).unwrap();
        outbox
            .attempt(id, now.saturating_sub(60_000), Some(Failure::NoRoute))
            .unwrap();
        let entry = outbox.ready(now).unwrap().unwrap();
        assert_eq!(entry.packet.id, id);
        drop(outbox);
        assert!(state.try_drop_off(&entry, now));
        let mut outbox = state.outbox.lock().unwrap();
        let attached = outbox.ready(now).unwrap().unwrap();
        assert_eq!(attached.mailbox.as_ref().unwrap().label, label);
        assert_eq!(attached.mailbox.as_ref().unwrap().relay, direct);
        if accepted {
            assert!(outbox.begin_mailbox_attempt(id, now).unwrap());
            outbox
                .finish_mailbox_attempt(id, Some(mailbox::DepositResult::Stored))
                .unwrap();
        }
        id
    };

    let cleared = attach(false);
    state.received(update_target(None)).await.unwrap();
    state.process_outbox().await.unwrap();
    {
        let history = state.outbox.lock().unwrap().list();
        assert!(
            outbox_entry(&history, &cleared.to_string())
                .get("mailbox")
                .is_none()
        );
        state.outbox.lock().unwrap().cancel(cleared).unwrap();
    }
    state
        .received(update_target(Some((direct, label))))
        .await
        .unwrap();
    let accepted = attach(true);
    let abandoned = attach(false);

    drop(state);
    start_peer_config(&mut node, |cfg| config(cfg)).await;
    let state = node.node().state.clone();
    node.stop().await;
    assert_eq!(state.effective_drop(contact.id()).unwrap().relay, direct);
    // Clearing the target afterwards clears only the waiting entry, not the stored copy.
    seq += 1;
    state
        .received(plain(
            &contact,
            state.identity.public_key(),
            signed(&contact, state.identity.id(), seq, None),
        ))
        .await
        .unwrap();
    // Startup can run the worker before shutdown. Run it again to complete any ready transition.
    state.process_outbox().await.unwrap();
    state.process_outbox().await.unwrap();
    assert!(state.effective_drop(contact.id()).is_none());
    let list = state.outbox.lock().unwrap().list();
    assert!(
        outbox_entry(&list, &abandoned.to_string())
            .get("mailbox")
            .is_none()
    );
    assert_eq!(
        outbox_entry(&list, &accepted.to_string())["mailbox"]["relay_result"],
        "stored"
    );
    let routed = signed(&contact, node.id, seq + 1, Some((route, label)));
    state
        .received(plain(&contact, node.key, routed))
        .await
        .unwrap();
    assert_eq!(state.effective_drop(contact.id()).unwrap().relay, route);
}

#[tokio::test]
async fn contact_mailbox_pickup_releases_updates_and_secure_restart_requires_approval() {
    let mut relay_node = Peer::new("relay");
    let mut node = Peer::new("local");
    let contact = Identity::generate().unwrap();
    start_peer_config(&mut relay_node, |cfg| {
        cfg.public_relay = true;
        cfg.mailbox = Some(MailboxConfig {
            max_wait_ms: crate::DEFAULT_WAIT_MS,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        });
    })
    .await;
    start_peer_config(&mut node, |cfg| {
        cfg.contacts = vec![contact.public_key()];
        cfg.forward_secrecy = true;
        cfg.strict_contacts = vec![contact.id()];
    })
    .await;
    let state = node.node().state.clone();
    node.stop().await;
    let pickup_relay = MailboxRelay {
        address: Some(relay_node.addr),
        public_key: relay_node.key,
    };
    let pickup_key = Identity::generate().unwrap();
    let label = Uuid::new_v4();
    assert!(
        relay_node
            .node()
            .request(Request::RegisterMailbox {
                label,
                public_key: pickup_key.public_key(),
            })
            .await
            .ok
    );
    let pickup = PickupRuntime {
        relay: pickup_relay,
        identity: Arc::new(pickup_key),
        labels: vec![label],
    };

    let ordinary = plain(&contact, node.key, signed(&contact, node.id, 1, None));
    let update = signed(&contact, node.id, 2, Some((relay(None), Uuid::new_v4())));
    let id = update.id().unwrap();
    let (_, header, ciphertext) =
        ratchet::start_session(&contact, node.key, None, *random_secret(), *random_secret())
            .unwrap()
            .encrypt(&Inner::ContactMailbox(update).to_bytes().unwrap())
            .unwrap();
    let secure = contact
        .seal_with_id(node.key, Payload::secure(&header, &ciphertext), id)
        .unwrap();
    let scoped = pathweft_core::ScopedGroup::sign(
        &contact,
        node.key,
        node.id,
        pathweft_core::ScopedGroupKind::Capability,
        &[],
    )
    .unwrap();
    let scoped = contact
        .seal(node.key, Payload::ScopedGroup(scoped))
        .unwrap();
    for packet in [ordinary, secure.clone(), scoped] {
        let deposit = Deposit::new(pickup_relay, label, node.key, &packet).unwrap();
        let now = outbox::now_ms().unwrap();
        assert_eq!(
            mailbox::protocol::deposit(
                state.mailbox_transport(pickup_relay).await.unwrap(),
                &deposit,
                now + outbox::MAX_TTL_MS,
                outbox::MAX_TTL_MS,
                &|| true,
            )
            .await
            .unwrap(),
            mailbox::DepositResult::Stored
        );
        assert!(
            state
                .pickup_mailbox_page(&pickup, label, &mut None)
                .await
                .unwrap()
        );
        assert!(
            !state
                .pickup_mailbox_page(&pickup, label, &mut None)
                .await
                .unwrap()
        );
        assert_eq!(state.mailbox_drop_status(contact.id())["state"], "unset");
    }

    assert_eq!(state.status()["group_network"]["dropped"]["non_direct"], 1);
    assert!(node.events_named("restart_requested").is_empty());
    state.received(secure.clone()).await.unwrap();
    assert_eq!(state.drops.lock().unwrap().receipt(contact.id(), id), None);
    let path = SessionStore::dir_for(&state.control_socket)
        .unwrap()
        .join(format!("{}.json", contact.id()));
    let raw: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    state
        .approve_restart(
            contact.id(),
            raw["restart_request"]["received_ms"].as_u64().unwrap(),
        )
        .await
        .unwrap();
    // A new transport ID lets the approved first flight pass the normal duplicate filter.
    let approved = contact
        .seal(node.key, Payload::secure(&header, &ciphertext))
        .unwrap();
    state.received(approved.clone()).await.unwrap();
    assert_eq!(
        state.drops.lock().unwrap().receipt(contact.id(), id),
        Some(true)
    );

    let (_, new_header, mut ciphertext) =
        ratchet::start_session(&contact, node.key, None, *random_secret(), *random_secret())
            .unwrap()
            .encrypt(
                &Inner::ContactMailbox(signed(&contact, node.id, 2, None))
                    .to_bytes()
                    .unwrap(),
            )
            .unwrap();
    ciphertext[0] ^= 1;
    let retry = contact
        .seal_with_id(
            node.key,
            Payload::secure(&new_header, &ciphertext),
            approved.id,
        )
        .unwrap();
    assert!(matches!(
        state
            .secure_step(
                state.sessions.as_ref().unwrap(),
                contact.public_key(),
                &retry,
                &new_header,
                &ciphertext,
                Some(false),
                None,
                false,
            )
            .await
            .unwrap(),
        SecureStep::Undecryptable(..)
    ));
    relay_node.stop().await;
}

#[tokio::test]
async fn contact_mailbox_queue_errors_isolate_contacts_and_finished_status_recovers() {
    let mut node = Peer::new("local");
    let mut contacts = [Identity::generate().unwrap(), Identity::generate().unwrap()];
    contacts.sort_by_key(Identity::id);
    let [bad, good] = contacts;
    start_peer_config(&mut node, |cfg| {
        cfg.contacts = vec![bad.public_key(), good.public_key()];
        cfg.forward_secrecy = true;
    })
    .await;
    let state = node.node().state.clone();
    node.stop().await;
    let target = relay(Some(node.addr));
    let labels = [Uuid::new_v4(), Uuid::new_v4()];
    let info = mailbox::store::RedeemedInfo {
        labels: labels.to_vec(),
        max_labels: mailbox::DEFAULT_INVITE_LABELS,
        max_wait_ms: mailbox::DEFAULT_WAIT_MS,
    };
    {
        let mut client = state.mailbox_client.lock().unwrap();
        let path = storage::state_path(&state.control_socket, ".test-pickup").unwrap();
        client
            .save_active(state.identity.id(), target, path, &info)
            .unwrap();
        client.set_contact_label(bad.id(), labels[0]).unwrap();
        client.set_contact_label(good.id(), labels[1]).unwrap();
    }
    state.record_confirmed_mailbox_labels(&labels).unwrap();
    let path = SessionStore::dir_for(&state.control_socket)
        .unwrap()
        .join(format!("{}.json", bad.id()));
    let saved = fs::read(&path).ok();
    fs::write(&path, b"invalid").unwrap();
    let now = outbox::now_ms().unwrap();
    state.drive_mailbox_updates(now).await;
    assert_eq!(
        node.events_named("contact_mailbox_queue_error")
            .last()
            .unwrap()["details"]["contact"],
        json!(bad.id())
    );
    {
        let outbox = state.outbox.lock().unwrap();
        assert!(outbox.contact_mailbox_entry(bad.id()).is_none());
        assert!(outbox.contact_mailbox_entry(good.id()).is_some());
    }
    if let Some(saved) = saved {
        fs::write(&path, saved).unwrap();
    } else {
        fs::remove_file(path).unwrap();
    }
    state.drive_mailbox_updates(now).await;
    {
        let mut outbox = state.outbox.lock().unwrap();
        assert!(outbox.contact_mailbox_entry(bad.id()).is_some());
        let id = outbox.contact_mailbox_entry(good.id()).unwrap().packet.id;
        outbox.attempt(id, now, None).unwrap();
        assert!(outbox.begin_transmission(id, now).unwrap());
        assert!(outbox.confirm(id, good.id(), Uuid::new_v4()).unwrap());
    }
    *state.crash.lock().unwrap() = Some(CrashPoint::AfterMailboxStatus);
    assert!(state.drive_mailbox_update(good.id(), now).await.is_err());
    assert_eq!(
        state.mailbox_drop_status(good.id())["outbound"],
        "confirmed"
    );
    assert!(
        state
            .outbox
            .lock()
            .unwrap()
            .contact_mailbox_entry(good.id())
            .is_some()
    );
    *state.advertisements.lock().unwrap() =
        Advertisements::open(&state.control_socket, state.identity.id()).unwrap();
    state.drive_mailbox_update(good.id(), now).await.unwrap();
    assert!(
        state
            .outbox
            .lock()
            .unwrap()
            .contact_mailbox_entry(good.id())
            .is_none()
    );
    assert_eq!(
        state.mailbox_drop_status(good.id())["outbound"],
        "confirmed"
    );
}
