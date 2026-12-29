//! E-68: state saved before the node's first start is not taken for lost mailbox ordering state.
//! That is a block made while the node is stopped (the Android bridge, network off), or a first
//! start that failed part way. A real loss of an ordering file is still found as before.

use super::*;

fn configure(cfg: &mut Config, contact: PublicKey, forward_secrecy: bool) {
    cfg.contacts = vec![contact];
    cfg.protected_links = true;
    cfg.forward_secrecy = forward_secrecy;
}

/// A relay address the node may use by itself (not loopback, link-local or its own).
fn direct_relay() -> MailboxRelay {
    MailboxRelay {
        public_key: Identity::generate().unwrap().public_key(),
        address: Some(SocketAddr::new(
            std::net::Ipv4Addr::new(192, 168, 253, 253).into(),
            47001,
        )),
    }
}

/// A signed update from `contact` naming `target`, as it arrives over the endpoint path.
fn update(contact: &Identity, state: &State, seq: u64, target: (MailboxRelay, Uuid)) -> Envelope {
    let (relay, label) = target;
    let update = ContactMailbox::signed(
        contact,
        state.identity.id(),
        Uuid::new_v4(),
        seq,
        Some((relay.public_key, relay.address, label)),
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

/// What the Android bridge's `contact_block` does while the node is stopped, in the same order.
/// Returns whether the ordering files were created.
fn block_while_stopped(peer: &Peer, contact: NodeId) -> bool {
    let control = peer.dir.0.join("control.sock");
    let prepared = crate::stopped_prepare_ordering(&control, peer.id).unwrap();
    assert!(
        crate::BlockList::open(&control, peer.id)
            .unwrap()
            .block(contact)
            .unwrap()
    );
    crate::stopped_cancel_waiting_for_contact(&control, peer.id, contact).unwrap();
    crate::stopped_queue_label_removal(&control, peer.id, contact).unwrap();
    prepared
}

fn exists(peer: &Peer, suffix: &str) -> bool {
    storage::state_path(&peer.dir.0.join("control.sock"), suffix)
        .unwrap()
        .exists()
}

/// Start the node, check that drop-off for `contact` is automatic, that the contact's update is
/// learned and used, and that the owner may switch back to automatic drop-off. Then stop it.
async fn assert_learns(peer: &mut Peer, contact: &Identity, seq: u64) {
    let key = contact.public_key();
    start_peer_config(peer, |cfg| configure(cfg, key, true)).await;
    let state = peer.node().state.clone();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["receive_ordering_lost"], false, "{status}");
    assert_eq!(status["send_ordering_lost"], false, "{status}");
    assert_ne!(status["state"], "manual_only", "{status}");
    let target = (direct_relay(), Uuid::new_v4());
    state
        .received(update(contact, &state, seq, target))
        .await
        .unwrap();
    let status = state.mailbox_drop_status(contact.id());
    assert_eq!(status["source"], "learned", "{status}");
    assert!(status["reason"].is_null(), "{status}");
    let used = state.effective_drop(contact.id()).unwrap();
    assert_eq!((used.relay, used.label), target);
    let automatic = state
        .request(Request::MailboxDropAutomatic {
            contact: contact.id(),
        })
        .await;
    assert!(automatic.ok, "{:?}", automatic.error);
    peer.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_block_before_the_first_start_leaves_mailbox_drop_off_automatic() {
    let contact = Identity::generate().unwrap();
    let mut node = Peer::new("local");
    assert!(block_while_stopped(
        &node,
        Identity::generate().unwrap().id()
    ));
    assert!(exists(&node, ".mailbox-drops.json"));
    assert!(exists(&node, ".mailbox-advertisements.json"));
    // The outbox and the mailbox client file are changed only when they already exist.
    assert!(!exists(&node, ".outbox.json"));
    assert!(!exists(&node, ".mailbox-client.json"));
    assert_learns(&mut node, &contact, 1).await;
    // After a start the files are there: a later block while stopped leaves them alone.
    let saved = fs::read(
        storage::state_path(&node.dir.0.join("control.sock"), ".mailbox-drops.json").unwrap(),
    )
    .unwrap();
    assert!(!block_while_stopped(
        &node,
        Identity::generate().unwrap().id()
    ));
    assert_eq!(
        fs::read(
            storage::state_path(&node.dir.0.join("control.sock"), ".mailbox-drops.json").unwrap()
        )
        .unwrap(),
        saved
    );
    assert_learns(&mut node, &contact, 2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_block_and_unblock_before_the_first_start_leave_mailbox_drop_off_automatic() {
    let contact = Identity::generate().unwrap();
    let other = Identity::generate().unwrap().id();
    let mut node = Peer::new("local");
    assert!(block_while_stopped(&node, other));
    // The bridge's `contact_unblock` while the node is stopped.
    let control = node.dir.0.join("control.sock");
    assert!(
        crate::BlockList::open(&control, node.id)
            .unwrap()
            .unblock(other)
            .unwrap()
    );
    assert!(exists(&node, ".blocks.json"));
    assert_learns(&mut node, &contact, 1).await;
}

/// A first start that failed after it created `.sessions` (here at a damaged group folder) used
/// to leave that folder without the ordering files, and the next start took them for lost.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_start_that_fails_part_way_leaves_mailbox_drop_off_automatic() {
    let contact = Identity::generate().unwrap();
    let mut node = Peer::new("local");
    let control = node.dir.0.join("control.sock");
    let groups = storage::state_path(&control, ".groups").unwrap();
    fs::write(&groups, b"not a folder").unwrap();
    let mut config = Config {
        name: node.name.clone(),
        identity: node.dir.0.join("identity.json"),
        control_socket: control.clone(),
        listen: node.addr,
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
    };
    configure(&mut config, contact.public_key(), true);
    assert!(Node::start(config, Arc::new(|_| {})).await.is_err());
    assert!(exists(&node, ".sessions"), "it failed after the sessions");
    assert!(exists(&node, ".mailbox-drops.json"));
    assert!(exists(&node, ".mailbox-advertisements.json"));
    fs::remove_file(&groups).unwrap();
    assert_learns(&mut node, &contact, 1).await;
}

/// A real loss is still found after a block made while the node was stopped: beside session state
/// (forward secrecy on), and beside nothing but the other ordering file (forward secrecy off,
/// nothing sent), where the block list reveals it, as before E-68.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_ordering_file_is_still_found_after_a_block_while_stopped() {
    for (missing, field) in [
        (".mailbox-drops.json", "receive_ordering_lost"),
        (".mailbox-advertisements.json", "send_ordering_lost"),
    ] {
        for forward_secrecy in [true, false] {
            let contact = Identity::generate().unwrap();
            let key = contact.public_key();
            let mut node = Peer::new("local");
            start_peer_config(&mut node, |cfg| configure(cfg, key, forward_secrecy)).await;
            let state = node.node().state.clone();
            let old = update(&contact, &state, 1, (direct_relay(), Uuid::new_v4()));
            state.received(old.clone()).await.unwrap();
            let newer = (direct_relay(), Uuid::new_v4());
            state
                .received(update(&contact, &state, 2, newer))
                .await
                .unwrap();
            node.stop().await;
            assert_eq!(exists(&node, ".sessions"), forward_secrecy);
            if !forward_secrecy {
                for sibling in [".outbox.json", ".mailbox-client.json", ".blocks.json"] {
                    assert!(!exists(&node, sibling), "{sibling}");
                }
            }
            fs::remove_file(
                storage::state_path(&node.dir.0.join("control.sock"), missing).unwrap(),
            )
            .unwrap();
            assert!(!block_while_stopped(
                &node,
                Identity::generate().unwrap().id()
            ));
            assert!(!exists(&node, missing), "the block did not recreate it");
            start_peer_config(&mut node, |cfg| configure(cfg, key, forward_secrecy)).await;
            let state = node.node().state.clone();
            let status = state.mailbox_drop_status(contact.id());
            assert_eq!(status[field], true, "{missing} {forward_secrecy} {status}");
            assert_eq!(status["state"], "manual_only", "{status}");
            if field == "receive_ordering_lost" {
                // The replayed older update is not learned.
                state.received(old).await.unwrap();
                assert!(state.effective_drop(contact.id()).is_none());
                assert_eq!(state.mailbox_drop_status(contact.id())["source"], "unset");
            }
            node.stop().await;
        }
    }
}
