use super::*;
use crate::internet::{
    HORIZON, core_adapter::CoreEventVerifier, descriptors::renewal_due,
    relay_session::EventVerifier,
};
use pathweft_core::{
    Identity, Payload,
    internet::{carrier, keys, nip59},
};
use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

const NOW: u64 = 1_800_000_000;
fn random() -> Secret {
    static N: AtomicU64 = AtomicU64::new(1);
    let mut b = Zeroizing::new([42; 32]);
    b[..8].copy_from_slice(&N.fetch_add(1, Ordering::Relaxed).to_be_bytes());
    b
}
fn relays() -> Vec<String> {
    vec!["wss://a.org/".into()]
}
struct Node {
    root: PathBuf,
    id: Arc<Identity>,
}
impl Drop for Node {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Node {
    async fn new() -> Self {
        let n = Self {
            root: PathBuf::from(format!("/tmp/pw-auth-{}", uuid::Uuid::new_v4())),
            id: Arc::new(Identity::from_seed(*random()).unwrap()),
        };
        n.store().enroll().await.unwrap();
        n
    }
    fn pin(&self) -> PublicKey {
        self.id.public_key()
    }
    fn store(&self) -> TransportStore {
        TransportStore::with_random(&self.root, self.id.clone(), random)
    }
    async fn deliver(&self, w: &ControlWork) -> Result<Option<ControlWork>> {
        self.deliver_at(w, NOW).await
    }
    async fn deliver_at(&self, w: &ControlWork, now: u64) -> Result<Option<ControlWork>> {
        self.deliver_late(w, now, now).await
    }
    /// Deliver a wrap written at `written` (for example a relay replay).
    async fn deliver_late(
        &self,
        w: &ControlWork,
        written: u64,
        now: u64,
    ) -> Result<Option<ControlWork>> {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let verifier = CoreEventVerifier::live(self.store(), tx);
        let gift = nip59::wrap(&w.signer, &w.recipient, &w.body, written)?;
        let event = serde_json::from_str(gift.event_json()?)?;
        assert!(verifier.verify(event, now).await?.is_none());
        self.store().receive(rx.try_recv()?, false, now).await
    }
    async fn data(&self, to: &Self) -> Value {
        let snap = self.store().snapshot(NOW).await.unwrap();
        let dest = to.store().snapshot(NOW).await.unwrap();
        let r = snap.peers.last().unwrap();
        assert_eq!(
            r.sender_transport_key,
            keys::public_key(&dest.peers.last().unwrap().receiving_secret).unwrap()
        );
        let packet = self
            .id
            .seal(
                to.pin(),
                Payload::Text {
                    text: "hello".into(),
                },
            )
            .unwrap();
        wrap(&ControlWork {
            signer: r.receiving_secret.clone(),
            recipient: r.sender_transport_key,
            relays: relays(),
            body: Body::Data(carrier::encode_carrier(&packet).unwrap()),
        })
    }
}
fn wrap(w: &ControlWork) -> Value {
    let gift = nip59::wrap(&w.signer, &w.recipient, &w.body, NOW).unwrap();
    serde_json::from_str(gift.event_json().unwrap()).unwrap()
}
#[tokio::test]
async fn restart_every_transition_and_rotate() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let i = a.store().invite_create(relays(), 3600, NOW).await?;
    let preview = b.store().invite_inspect(&i.text, NOW).await?;
    assert_eq!(preview.identity, a.pin());
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    assert!(b.store().snapshot(NOW).await?.peers.is_empty());
    a.deliver(&intro).await?;
    a.deliver(&b.store().retries(NOW).await?[0]).await?;
    let requests = a.store().requests(NOW).await?;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].preview.verification_code,
        preview.verification_code
    );
    let id = requests[0].id;
    let (x, y) = (a.store(), a.store());
    let (first, second) = tokio::join!(
        x.request_decide(id, Some(relays()), NOW),
        y.request_decide(id, Some(relays()), NOW)
    );
    assert_ne!(first.is_ok(), second.is_ok());
    let approval = first.or(second)?.unwrap();
    assert!(a.deliver(&intro).await.is_err());
    assert!(a.store().requests(NOW).await?.is_empty());
    let confirm = b.deliver(&approval).await?.unwrap();
    let retry = a.store().retries(NOW).await?.remove(0);
    assert_eq!(retry.body.encode(), approval.body.encode());
    assert_eq!(
        b.deliver(&retry).await?.unwrap().body.encode(),
        confirm.body.encode()
    );
    assert!(a.deliver(&confirm).await?.is_none());
    assert!(a.store().retries(NOW).await?.is_empty());
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let v = CoreEventVerifier::live(a.store(), tx.clone());
    let old = b.data(&a).await;
    assert!(v.verify(old.clone(), NOW).await?.is_some());
    assert!(
        CoreEventVerifier::live(b.store(), tx)
            .verify(a.data(&b).await, NOW)
            .await?
            .is_some()
    );
    let mut update = a.store().renew(b.pin(), relays(), true, NOW).await?;
    let signer = update.signer.clone();
    update.signer = random();
    assert!(b.deliver(&update).await.is_err());
    update.signer = signer;
    let ack = b.deliver(&update).await?.unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    assert!(v.verify(old.clone(), NOW).await?.is_some());
    assert_eq!(a.store().snapshot(NOW).await?.peers.len(), 2);
    a.store().revoke_overlap(b.pin()).await?;
    assert!(v.verify(old, NOW).await?.is_none());
    let new = b.data(&a).await;
    assert!(v.verify(new.clone(), NOW).await?.is_some());
    a.store().revoke_contact(b.pin(), true).await?;
    assert!(v.verify(new, NOW).await?.is_none());
    Ok(())
}
#[tokio::test]
async fn limits_decline_revoke_and_expiry() -> Result<()> {
    let a = Node::new().await;
    for n in 0..5 {
        let i = a.store().invite_create(relays(), 60, NOW).await?;
        for k in 0..5 {
            let b = Node::new().await;
            let intro = b
                .store()
                .invite_accept(&i.text, a.pin(), relays(), NOW)
                .await?;
            assert_eq!(a.deliver(&intro).await.is_ok(), n < 4 && k < 4);
        }
    }
    assert_eq!(a.store().requests(NOW).await?.len(), 16);
    let id = a.store().requests(NOW).await?[0].id;
    assert!(a.store().request_decide(id, None, NOW).await?.is_none());
    assert!(a.store().retries(NOW).await?.is_empty());
    assert_eq!(a.store().requests(NOW).await?.len(), 15);
    assert!(a.store().requests(NOW + 60).await?.is_empty());
    assert!(a.store().snapshot(NOW + 60).await?.invitations.is_empty());
    Ok(())
}
#[tokio::test]
async fn invalid_proof_pin_block_revoke_missing_state() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let i = a.store().invite_create(relays(), 60, NOW).await?;
    assert!(b.store().invite_inspect(&i.text, NOW + 60).await.is_err());
    assert!(
        b.store()
            .invite_inspect(&"a".repeat(4097), NOW)
            .await
            .is_err()
    );
    assert!(
        b.store()
            .invite_accept(&i.text, b.pin(), relays(), NOW)
            .await
            .is_err()
    );
    let mut intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    if let Body::Introduction(b) = &mut intro.body {
        *b.last_mut().unwrap() ^= 1;
    }
    assert!(a.deliver(&intro).await.is_err());
    let intro = b.store().retries(NOW).await?.remove(0);
    a.store().revoke_contact(b.pin(), true).await?;
    assert!(a.deliver(&intro).await.is_err());
    a.store().revoke_contact(b.pin(), false).await?;
    a.deliver(&intro).await?;
    a.store().invite_revoke(i.id, NOW).await?;
    assert!(a.store().requests(NOW).await?.is_empty());
    assert!(a.deliver(&intro).await.is_err());
    assert_eq!(
        b.store().snapshot(NOW + 60).await?.incomplete,
        vec![a.pin()]
    );
    let dir = a.root.join(hex::encode(a.id.id().as_bytes()));
    let path = dir.join("authorization");
    fs::remove_file(&path)?;
    assert!(a.store().snapshot(NOW).await.is_err());
    assert!(!path.exists());
    a.store().destroy().await?;
    assert!(!dir.exists());
    Ok(())
}
#[tokio::test]
async fn descriptor_history_consent_and_overlap() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    a.store().pin(b.pin()).await?;
    b.store().pin(a.pin()).await?;
    let first = a.store().descriptor_export(b.pin(), relays(), NOW).await?;
    let other = b.store().descriptor_export(a.pin(), relays(), NOW).await?;
    a.store()
        .descriptor_import(b.pin(), other, true, NOW)
        .await?;
    b.store()
        .descriptor_import(a.pin(), first.clone(), false, NOW)
        .await?;
    assert!(b.store().snapshot(NOW).await?.peers.is_empty());
    for _ in 0..2 {
        b.store()
            .descriptor_import(a.pin(), first.clone(), true, NOW)
            .await?;
    }
    let mut d = Descriptor::import(&first, NOW)?;
    let base = d.generation;
    assert!(renewal_due(d.expires, d.expires - 7 * 86400));
    d.capabilities = 3;
    assert!(
        b.store()
            .descriptor_import(a.pin(), d.export(&a.id, NOW)?, true, NOW)
            .await
            .is_err()
    );
    d.sequence += 1;
    let second = d.export(&a.id, NOW)?;
    d.receiving_key = keys::public_key(&random())?;
    assert!(
        b.store()
            .descriptor_import(a.pin(), d.export(&a.id, NOW)?, true, NOW)
            .await
            .is_err()
    );
    b.store()
        .descriptor_import(a.pin(), second, true, NOW)
        .await?;
    assert!(
        b.store()
            .descriptor_import(a.pin(), first, true, NOW)
            .await
            .is_err()
    );
    a.store().renew(b.pin(), relays(), true, NOW).await?;
    assert_eq!(a.store().snapshot(NOW + HORIZON).await?.peers.len(), 1);
    a.store().revoke_contact(b.pin(), false).await?;
    let fresh = a.store().descriptor_export(b.pin(), relays(), NOW).await?;
    assert_eq!(Descriptor::import(&fresh, NOW)?.generation, base + 2);
    Ok(())
}

#[tokio::test]
async fn control_key_separation_rate_and_first_data_confirmation() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let i = a.store().invite_create(relays(), 120, NOW).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    a.deliver(&intro).await?;
    let id = a.store().requests(NOW).await?[0].id;
    let approval = a
        .store()
        .request_decide(id, Some(relays()), NOW)
        .await?
        .unwrap();
    b.deliver(&approval).await?;
    let event = b.data(&a).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let verifier = CoreEventVerifier::live(a.store(), tx);
    assert!(verifier.verify(event, NOW).await?.is_some());
    assert!(a.store().retries(NOW).await?.is_empty());
    let unknown = ControlWork {
        recipient: keys::public_key(&approval.signer)?,
        relays: relays(),
        signer: random(),
        body: approval.body,
    };
    assert!(verifier.verify(wrap(&unknown), NOW).await?.is_none());
    assert!(rx.try_recv().is_err());
    let i = a.store().invite_create(relays(), 120, NOW).await?;
    let packet = b.id.seal(
        a.pin(),
        Payload::Text {
            text: "early".into(),
        },
    )?;
    let wrong = ControlWork {
        recipient: i.inbox,
        signer: intro.signer,
        relays: relays(),
        body: Body::Data(carrier::encode_carrier(&packet)?),
    };
    assert!(verifier.verify(wrap(&wrong), NOW).await?.is_none());
    assert!(rx.try_recv().is_err());
    // Five attempts per minute per inbox, before decryption, in memory only.
    let revision = a.store().revision();
    for _ in 0..4 {
        assert!(verifier.verify(wrap(&wrong), NOW).await?.is_none());
    }
    let c = Node::new().await;
    let fresh = c
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    assert!(verifier.verify(wrap(&fresh), NOW + 59).await?.is_none());
    assert!(rx.try_recv().is_err());
    assert_eq!(a.store().revision(), revision);
    assert!(verifier.verify(wrap(&fresh), NOW + 60).await?.is_none());
    assert!(rx.try_recv().is_ok());
    Ok(())
}

#[tokio::test]
async fn timeout_stops_replies_and_expiry_disables_routes() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let i = a
        .store()
        .invite_create_with_secret(relays(), 60, false, NOW)
        .await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    a.deliver(&intro).await?;
    let id = a.store().requests(NOW).await?[0].id;
    let work = a
        .store()
        .request_decide(id, Some(relays()), NOW)
        .await?
        .unwrap();
    assert_eq!(a.store().retries(NOW + 59).await?.len(), 1);
    assert!(a.store().retries(NOW + 60).await?.is_empty());
    assert_eq!(
        a.store().snapshot(NOW + 60).await?.incomplete,
        vec![b.pin()]
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let v = CoreEventVerifier::live(b.store(), tx);
    assert!(v.verify(wrap(&work), NOW + 60).await?.is_none());
    assert!(rx.try_recv().is_err());
    assert!(a.store().snapshot(NOW + 30 * 86400).await?.peers.is_empty());
    Ok(())
}

/// Review of the block sync: an approval near the end of the invite's lifetime
/// must not lose a pairing whose confirmation arrives after the expiry.
#[tokio::test]
async fn a_confirmation_after_the_invite_expired_still_completes_the_pairing() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let i = a
        .store()
        .invite_create_with_secret(relays(), 60, false, NOW)
        .await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    a.deliver(&intro).await?;
    let id = a.store().requests(NOW).await?[0].id;
    let approval = a
        .store()
        .request_decide(id, Some(relays()), NOW)
        .await?
        .unwrap();
    let confirm = b.deliver(&approval).await?.unwrap();
    // A notices the expiry before the confirmation arrives.
    assert_eq!(
        a.store().snapshot(NOW + 61).await?.incomplete,
        vec![b.pin()]
    );
    a.deliver_at(&confirm, NOW + 61).await?;
    let snap = a.store().snapshot(NOW + 61).await?;
    assert!(snap.peers.iter().any(|r| r.sender_public_key == b.pin()));
    assert!(snap.bindings.iter().any(|x| x.remote.identity == b.pin()));
    Ok(())
}

async fn pair(a: &Node, b: &Node) -> Result<()> {
    let i = a.store().invite_create(relays(), 3600, NOW).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    a.deliver(&intro).await?;
    let id = a.store().requests(NOW).await?[0].id;
    let approval = a
        .store()
        .request_decide(id, Some(relays()), NOW)
        .await?
        .unwrap();
    let confirm = b.deliver(&approval).await?.unwrap();
    assert!(a.deliver(&confirm).await?.is_none());
    assert!(a.store().retries(NOW).await?.is_empty());
    assert!(b.store().retries(NOW).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn declined_and_mismatched_requests_stay_closed() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let i = a.store().invite_create(relays(), 3600, NOW).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    a.deliver(&intro).await?;
    let id = a.store().requests(NOW).await?[0].id;
    // The importer only accepts the relays it was invited with.
    let other = vec!["wss://b.org/".to_string()];
    assert!(
        a.store()
            .request_decide(id, Some(other), NOW)
            .await
            .is_err()
    );
    assert_eq!(a.store().requests(NOW).await?.len(), 1);
    assert!(a.store().request_decide(id, None, NOW).await?.is_none());
    // The importer's durable retries cannot resurrect a declined request.
    let retries = b.store().retries(NOW).await?;
    assert!(!retries.is_empty());
    for w in &retries {
        a.deliver(w).await?;
    }
    assert!(a.store().requests(NOW).await?.is_empty());
    // Nor can a fresh introduction from the same identity.
    let again = Node {
        root: PathBuf::from(format!("/tmp/pw-auth-{}", uuid::Uuid::new_v4())),
        id: b.id.clone(),
    };
    again.store().enroll().await?;
    let fresh = again
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    a.deliver(&fresh).await?;
    assert!(a.store().requests(NOW).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn approvals_are_only_heard_while_an_import_is_unanswered() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let i = a.store().invite_create(relays(), 3600, NOW).await?;
    b.store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    assert_eq!(b.store().snapshot(NOW).await?.pending.len(), 1);
    let (a2, b2) = (Node::new().await, Node::new().await);
    pair(&a2, &b2).await?;
    let snap = b2.store().snapshot(NOW).await?;
    assert!(snap.pending.is_empty());
    assert_eq!(snap.peers.len(), 1);
    Ok(())
}

#[tokio::test]
async fn relay_change_waits_for_owner_consent() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let other = vec!["wss://b.org/".to_string()];
    let update = a.store().renew(b.pin(), other.clone(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    let held = b.store().relay_updates(NOW).await?;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].relays, other);
    assert_eq!(held[0].identity, a.pin());
    let routes = b.store().snapshot(NOW).await?;
    assert_eq!(routes.bindings[0].remote.relays, relays());
    // Still unconfirmed on the sender, so it keeps retrying.
    assert_eq!(a.store().retries(NOW).await?.len(), 1);
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(b.store().relay_updates(NOW).await?.is_empty());
    let routes = b.store().snapshot(NOW).await?;
    assert_eq!(routes.bindings[0].remote.relays, other);
    assert!(a.deliver(&ack).await?.is_none());
    assert!(a.store().retries(NOW).await?.is_empty());
    // A discarded change leaves the old binding in place.
    let update = a.store().renew(b.pin(), relays(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    let routes = b.store().snapshot(NOW).await?;
    assert_eq!(routes.bindings[0].remote.relays, other);
    Ok(())
}

#[tokio::test]
async fn a_lost_relay_moves_the_binding_and_keeps_the_relays_still_in_use() -> Result<()> {
    // Phase 4.1 (R3): only a relay that left the eligible set moves a binding.
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let start = vec![url("a"), url("b")];
    let update = a.store().renew(b.pin(), start.clone(), false, NOW).await?;
    b.deliver(&update).await?;
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    assert!(a.store().retries(NOW).await?.is_empty());
    // A new preferred relay is no reason to move: no prompt, no write.
    let revision = a.store().revision();
    let all = vec![url("c"), url("a"), url("b")];
    assert!(a.store().reconcile_relays(all, 3, NOW).await?.is_empty());
    assert_eq!(a.store().revision(), revision);
    // Relay a is gone: b stays, c and d fill up, in sorted order.
    let eligible = vec![url("c"), url("b"), url("d"), url("e")];
    let moved = a.store().reconcile_relays(eligible.clone(), 3, NOW).await?;
    assert_eq!(moved.len(), 1);
    // In flight: no second update, and the retry is the same one.
    assert!(
        a.store()
            .reconcile_relays(eligible.clone(), 3, NOW)
            .await?
            .is_empty()
    );
    let retry = a.store().retries(NOW).await?;
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].body.encode(), moved[0].body.encode());
    // The peer's owner approves it like any relay change.
    assert!(b.deliver(&moved[0]).await?.is_none());
    let held = b.store().relay_updates(NOW).await?;
    assert_eq!(held[0].relays, vec![url("b"), url("c"), url("d")]);
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    let routes = b.store().snapshot(NOW).await?;
    assert_eq!(
        routes.bindings[0].remote.relays,
        vec![url("b"), url("c"), url("d")]
    );
    assert!(
        a.store()
            .reconcile_relays(eligible, 3, NOW)
            .await?
            .is_empty()
    );
    // With no eligible relay at all there is nothing to move to.
    assert!(a.store().reconcile_relays(vec![], 3, NOW).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_refused_relay_change_is_not_asked_again_but_a_new_one_is() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let moved = a
        .store()
        .reconcile_relays(vec![url("b"), url("c")], 3, NOW)
        .await?;
    assert_eq!(moved.len(), 1, "relay a was lost");
    assert!(b.deliver(&moved[0]).await?.is_none());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    // A keeps retrying the unconfirmed update; B's owner is not asked again.
    let retry = a.store().retries(NOW).await?;
    assert_eq!(retry.len(), 1);
    assert!(b.deliver(&retry[0]).await?.is_none());
    assert!(b.store().relay_updates(NOW).await?.is_empty());
    assert_eq!(
        b.store().snapshot(NOW).await?.bindings[0].remote.relays,
        relays()
    );
    // A already names the relays it uses, so it does not move again. Once B's
    // copy of A is within a week of expiry, the same retry asks B again, so the
    // contact is not lost without a second chance.
    let week = NOW + 22 * 86400;
    let none = vec![url("b"), url("c")];
    assert!(a.store().reconcile_relays(none, 3, week).await?.is_empty());
    let retry = a.store().retries(week).await?;
    assert!(b.deliver_at(&retry[0], week).await?.is_none());
    assert!(
        b.store().relay_updates(week).await?.is_empty(),
        "still refused"
    );
    let later = NOW + 24 * 86400;
    let retry = a.store().retries(later).await?;
    assert!(b.deliver_at(&retry[0], later).await?.is_none());
    assert_eq!(b.store().relay_updates(later).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_contact_short_of_relays_is_topped_up() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    // Paired on one relay; two more are eligible now.
    let moved = a
        .store()
        .reconcile_relays(vec![url("c"), url("a"), url("b")], 3, NOW)
        .await?;
    assert_eq!(moved.len(), 1);
    assert!(b.deliver(&moved[0]).await?.is_none());
    let held = b.store().relay_updates(NOW).await?;
    assert_eq!(held[0].relays, vec![url("a"), url("b"), url("c")]);
    // With exactly one eligible relay that it already names, nothing moves.
    let (c, d) = (Node::new().await, Node::new().await);
    pair(&c, &d).await?;
    assert!(
        c.store()
            .reconcile_relays(relays(), 3, NOW)
            .await?
            .is_empty()
    );
    // Two named relays have a spare: a third eligible one asks nobody.
    let two = vec![url("a"), url("b")];
    let update = c.store().renew(d.pin(), two.clone(), false, NOW).await?;
    d.deliver(&update).await?;
    let ack = d
        .store()
        .relay_update_decide(c.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(c.deliver(&ack).await?.is_none());
    let three = vec![url("a"), url("b"), url("c")];
    assert!(c.store().reconcile_relays(three, 3, NOW).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn renewal_retries_until_the_peer_confirms() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    assert!(a.store().renew_due(NOW).await?.is_empty());
    let t = NOW + 24 * 86400;
    for (x, y) in [(&a, &b), (&b, &a)] {
        let due = x.store().renew_due(t).await?;
        assert_eq!(due.len(), 1);
        assert!(x.store().renew_due(t).await?.is_empty());
        let retry = x.store().retries(t).await?;
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].body.encode(), due[0].body.encode());
        let ack = y.deliver_at(&retry[0], t).await?.unwrap();
        assert!(x.deliver_at(&ack, t).await?.is_none());
        assert!(x.store().retries(t + 60).await?.is_empty());
    }
    // Both renewed bindings outlive the original 30-day expiry.
    let later = NOW + 31 * 86400;
    assert_eq!(a.store().snapshot(later).await?.peers.len(), 1);
    assert_eq!(b.store().snapshot(later).await?.peers.len(), 1);
    Ok(())
}

#[tokio::test]
async fn rotated_update_is_signed_with_the_key_the_peer_knows() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    a.store().renew(b.pin(), relays(), true, NOW).await?;
    // Lost; the next rotation still signs with the key b holds.
    let update = a.store().renew(b.pin(), relays(), true, NOW).await?;
    let ack = b.deliver(&update).await?.unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    let update = a.store().renew(b.pin(), relays(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn re_enrolled_device_pairs_again_with_an_old_peer() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    for _ in 0..3 {
        let update = a.store().renew(b.pin(), relays(), true, NOW).await?;
        let ack = b.deliver(&update).await?.unwrap();
        assert!(a.deliver(&ack).await?.is_none());
    }
    // Same identity, wiped internet state: generations restart from a newer epoch.
    fs::remove_dir_all(&a.root)?;
    a.store().enroll().await?;
    a.store().pin(b.pin()).await?;
    let fresh = a.store().descriptor_export(b.pin(), relays(), NOW).await?;
    b.store()
        .descriptor_import(a.pin(), fresh, true, NOW)
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_lost_echo_is_answered_again_and_renewal_resumes() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let t = NOW + 24 * 86400;
    let due = b.store().renew_due(t).await?;
    assert_eq!(due.len(), 1);
    // a stores the renewal; its echo is lost on the way back.
    assert!(a.deliver_at(&due[0], t).await?.is_some());
    let retry = b.store().retries(t).await?;
    assert_eq!(retry.len(), 1);
    let echo = a.deliver_at(&retry[0], t).await?.unwrap();
    // Repeats are answered at most once per interval.
    assert!(a.deliver_at(&retry[0], t + 1).await?.is_none());
    assert!(b.deliver_at(&echo, t).await?.is_none());
    assert!(b.store().retries(t + 60).await?.is_empty());
    // Nothing due: the periodic tick neither writes nor bumps the revision.
    let revision = b.store().revision();
    assert!(b.store().renew_due(t).await?.is_empty());
    assert_eq!(b.store().revision(), revision);
    Ok(())
}

#[tokio::test]
async fn a_lost_echo_after_rotation_recovers_with_the_new_key() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let update = a.store().renew(b.pin(), relays(), true, NOW).await?;
    assert!(b.deliver(&update).await?.is_some());
    // Retries go out under both the old and the new key.
    let retries = a.store().retries(NOW).await?;
    assert_eq!(retries.len(), 2);
    let mut echoes = vec![];
    for r in &retries {
        if let Ok(Some(e)) = b.deliver(r).await {
            echoes.push(e);
        }
    }
    assert_eq!(echoes.len(), 1);
    assert!(a.deliver(&echoes[0]).await?.is_none());
    assert!(a.store().retries(NOW + 60).await?.is_empty());
    // Confirmed: later updates are signed with the new key only.
    let next = a.store().renew(b.pin(), relays(), false, NOW).await?;
    assert!(b.deliver(&next).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn a_superseded_relay_change_is_dropped() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let other = vec!["wss://b.org/".to_string()];
    let held = a.store().renew(b.pin(), other, false, NOW).await?;
    assert!(b.deliver(&held).await?.is_none());
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    let newer = a.store().renew(b.pin(), relays(), false, NOW).await?;
    assert!(b.deliver(&newer).await?.is_some());
    assert!(b.store().relay_updates(NOW).await?.is_empty());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), true, NOW)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn a_replayed_peer_update_does_not_confirm_ours() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    // b's authentic update, as a relay may keep and replay it for days.
    let old = b.store().renew(a.pin(), relays(), false, NOW).await?;
    let echo = a.deliver(&old).await?.unwrap();
    assert!(b.deliver(&echo).await?.is_none());
    let t = NOW + 3600;
    a.store().renew(b.pin(), relays(), true, t).await?;
    assert!(a.deliver_late(&old, NOW, t).await?.is_none());
    let retries = a.store().retries(t).await?;
    assert!(!retries.is_empty());
    // A one-sided out-of-band import does not confirm it either.
    let theirs = b.store().descriptor_export(a.pin(), relays(), t).await?;
    a.store()
        .descriptor_import(b.pin(), theirs, true, t)
        .await?;
    assert_eq!(a.store().retries(t + 60).await?.len(), retries.len());
    // The real echo does.
    let mut echoes = vec![];
    for r in &retries {
        if let Ok(Some(e)) = b.deliver_at(r, t).await {
            echoes.push(e);
        }
    }
    // The old-key copy is stored (changed); the new-key copy is then a repeat.
    assert_eq!(echoes.len(), 2);
    assert!(a.deliver_at(&echoes[0], t).await?.is_none());
    assert!(a.store().retries(t + 180).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_skewed_peer_clock_neither_blocks_confirmation_nor_renewal() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let t = NOW + 24 * 86400;
    // a's clock runs ten minutes slow: its echo still confirms.
    let due = b.store().renew_due(t).await?;
    let echo = a.deliver_late(&due[0], t, t - 600).await?.unwrap();
    assert!(b.deliver_late(&echo, t - 600, t).await?.is_none());
    assert!(b.store().retries(t).await?.is_empty());
    // An update that never gets confirmed does not stop the next renewal.
    let due = a.store().renew_due(t).await?;
    assert_eq!(due.len(), 1);
    assert_eq!(a.store().retries(t).await?.len(), 1);
    assert!(a.store().renew_due(t + 6 * 86400).await?.is_empty());
    assert_eq!(a.store().renew_due(t + 24 * 86400).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn descriptor_retries_double_across_restarts_and_reset_on_renewal() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    a.store().renew(b.pin(), relays(), true, NOW).await?;
    // Each store is reopened from disk. The control loop ignores the return
    // from renew_due and gets the initial publication from retries.
    let mut t = NOW;
    assert_eq!(a.store().retries(t).await?.len(), 2);
    for minutes in [1, 2, 4, 8, 16, 32, 64, 128, 256, 360, 360] {
        t += minutes * 60;
        let store = a.store();
        let revision = store.revision();
        assert!(store.retries(t - 1).await?.is_empty());
        assert_eq!(store.revision(), revision);
        drop(store);
        assert_eq!(a.store().retries(t).await?.len(), 2);
    }
    a.store().renew(b.pin(), relays(), false, t).await?;
    assert_eq!(a.store().retries(t).await?.len(), 2);
    assert_eq!(a.store().retries(t + 60).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn reconcile_reports_failed_descriptor_updates() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let (updates, skipped) = a
        .store()
        .reconcile_relays_report(vec!["invalid".into()], 1, NOW)
        .await?;
    assert!(updates.is_empty());
    assert_eq!((skipped.invalid_record, skipped.other), (1, 0));
    Ok(())
}

#[tokio::test]
async fn a_retry_deep_in_the_back_off_still_confirms() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    a.store().renew(b.pin(), relays(), true, NOW).await?;
    let mut t = NOW;
    let mut retry = a.store().retries(t).await?;
    for minutes in [1, 2, 4, 8, 16, 32, 64, 128, 256, 360] {
        t += minutes * 60;
        assert!(a.store().retries(t - 1).await?.is_empty());
        retry = a.store().retries(t).await?;
        assert_eq!(retry.len(), 2);
    }
    let mut echoes = vec![];
    for r in &retry {
        if let Some(echo) = b.deliver_at(r, t).await? {
            echoes.push(echo);
        }
    }
    for echo in &echoes {
        a.deliver_at(echo, t).await?;
    }
    assert!(a.store().retries(t + 6 * 3600).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_dropped_submission_or_a_clock_put_back_makes_the_update_due_again() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    a.store().renew(b.pin(), relays(), true, NOW).await?;
    let mut t = NOW;
    assert_eq!(a.store().retries(t).await?.len(), 2);
    for minutes in [1, 2, 4, 8] {
        t += minutes * 60;
        assert_eq!(a.store().retries(t).await?.len(), 2);
    }
    // The next one is due in 16 minutes, unless a submission was dropped.
    assert!(a.store().retries(t + 60).await?.is_empty());
    // Only the contacts named are made due again.
    a.store()
        .retry_updates_now(t + 60, Some(vec![a.pin()]))
        .await?;
    assert!(a.store().retries(t + 60).await?.is_empty());
    a.store()
        .retry_updates_now(t + 60, Some(vec![b.pin()]))
        .await?;
    assert_eq!(a.store().retries(t + 60).await?.len(), 2);
    // Now due at t + 120. A clock put back ten minutes need not wait for it.
    assert_eq!(a.store().retries(t + 60 - 600).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn compacted_contexts_stay_above_their_old_generations() -> Result<()> {
    let a = Node::new().await;
    let old = a
        .store()
        .transaction(NOW, true, |_, st| {
            st.next("first".into())?;
            let old = st.next("first".into())?;
            for n in 0..1024 {
                st.next(format!("context-{n}"))?;
            }
            Ok(old)
        })
        .await?;
    a.store()
        .transaction(NOW, false, move |_, st| {
            assert!(st.generations.len() <= 256);
            assert!(!st.generations.contains_key("first"));
            assert!(st.next("first".into())? > old);
            Ok(())
        })
        .await
}

#[tokio::test(start_paused = true)]
async fn control_loop_retries_every_update_on_start_then_only_the_dropped_one() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    pair(&a, &b).await?;
    pair(&a, &c).await?;
    let store = a.store();
    for pin in [b.pin(), c.pin()] {
        store.renew(pin, relays(), false, NOW).await?;
    }
    let work = store.retries(NOW).await?;
    assert_eq!(work.len(), 2);
    assert!(store.retries(NOW).await?.is_empty());
    crate::internet::service::check_control_ticks(
        store,
        || NOW,
        [work[0].recipient, work[1].recipient],
    )
    .await
}
