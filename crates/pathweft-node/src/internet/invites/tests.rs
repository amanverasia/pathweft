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
        TransportStore::with_random(&self.root, self.id.clone(), random).with_internet_groups(true)
    }
    /// The same store with internet groups explicitly off, as a lab node or an older app version has it.
    fn store_off(&self) -> TransportStore {
        TransportStore::with_random(&self.root, self.id.clone(), random).with_internet_groups(false)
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
        let mut reply = self.store().receive(rx.try_recv()?, false, now).await?;
        // E-121 rule A: a verified Approval is stored as ReadyToFinishInternet until the
        // explicit finish. Store-level E-90 tests act as Ravi confirming immediately, so
        // finish the Ready row and return the queued confirmation Update as before.
        if reply.is_none()
            && let Body::Approval(bytes) = &w.body
            && let Some(id) = bytes.get(1..33).and_then(|b| <[u8; 32]>::try_from(b).ok())
        {
            let rows = self.store().pending_outgoing(now).await?;
            if let Some(row) = rows.ready.into_iter().find(|r| r.invite_id == id) {
                self.store().finish_pending(row.public_key, now).await?;
                reply = self.store().retries(now).await?.into_iter().next();
            }
        }
        Ok(reply)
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
                    sent_at_ms: 0,
                    reply: None,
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
async fn a_replayed_introduction_saves_nothing() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    // One live store per node: the revision counter belongs to the shared queue.
    let (_ha, _hb) = (a.store(), b.store());
    let i = a.store().invite_create(relays(), 3600, NOW).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    a.deliver(&intro).await?;
    let revision = a.store().revision();
    // The same introduction again is a duplicate: no request is added and nothing is saved.
    a.deliver(&intro).await?;
    assert_eq!(a.store().revision(), revision, "a replayed introduction");
    Ok(())
}

#[tokio::test]
async fn a_replayed_approval_saves_nothing() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let (_ha, _hb) = (a.store(), b.store());
    let i = a.store().invite_create(relays(), 3600, NOW).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    a.deliver(&intro).await?;
    a.deliver(&b.store().retries(NOW).await?[0]).await?;
    let id = a.store().requests(NOW).await?[0].id;
    let approval = a.store().request_approve(id, NOW).await?;
    b.deliver(&approval).await?;
    let revision = b.store().revision();
    // A replayed approval is still answered, but changes no stored state.
    assert!(b.deliver(&approval).await?.is_some());
    assert_eq!(b.store().revision(), revision, "a replayed approval");
    Ok(())
}

#[tokio::test]
async fn an_unchanged_update_saves_nothing_but_a_real_change_persists() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let (_ha, _hb) = (a.store(), b.store());
    let i = a.store().invite_create(relays(), 3600, NOW).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    a.deliver(&intro).await?;
    a.deliver(&b.store().retries(NOW).await?[0]).await?;
    let id = a.store().requests(NOW).await?[0].id;
    let approval = a.store().request_approve(id, NOW).await?;
    let confirm = b.deliver(&approval).await?.unwrap();
    a.deliver(&confirm).await?;
    let update = a.store().renew(b.pin(), relays(), true, NOW).await?;
    let ack = b.deliver(&update).await?.unwrap();
    a.deliver(&ack).await?;
    // A descriptor B already holds, sent again: unchanged.
    let snap = b.store().snapshot(NOW).await?;
    let recipient = snap.bindings[0].local.receiving_key;
    let author = snap.bindings[0].remote.receiving_key;
    let current = a.store().snapshot(NOW).await?.bindings.remove(0).local;
    let bytes = current.sign(&a.id, NOW)?;
    let unchanged = || VerifiedControl {
        author,
        recipient,
        body: Body::Update(bytes.clone()),
        created_at: NOW,
    };
    // The first repeat may answer a lost echo; the next one changes nothing.
    b.store().receive(unchanged(), false, NOW).await?;
    let revision = b.store().revision();
    assert!(b.store().receive(unchanged(), false, NOW).await?.is_none());
    assert_eq!(b.store().revision(), revision, "an unchanged update saved");
    // A real update is on disk after the store is reloaded.
    let before = b.store().snapshot(NOW).await?.bindings[0].remote.generation;
    let update = a.store().renew(b.pin(), relays(), true, NOW + 1).await?;
    b.deliver_at(&update, NOW + 1).await?;
    let after = b.store().snapshot(NOW + 1).await?.bindings[0]
        .remote
        .generation;
    assert!(after > before, "the real update was not persisted");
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
async fn group_internet_defaults_on_and_an_explicit_off_still_means_off() -> Result<()> {
    use crate::internet::{authorized::StoreRoutes, service::RouteSource};
    let a = Node::new().await;
    let b = Node::new().await;
    // The shipped default now advertises bit 1 (D-87 on for 0.3.14).
    assert_eq!(TransportStore::new(&a.root, a.id.clone()).capabilities(), 3);
    let off =
        TransportStore::with_random(&a.root, a.id.clone(), random).with_internet_groups(false);
    off.pin(b.pin()).await?;
    b.store().pin(a.pin()).await?;
    let our = off.descriptor_export(b.pin(), relays(), NOW).await?;
    assert_eq!(Descriptor::import(&our, NOW)?.capabilities, 1);
    // An explicitly off store also switches the live verifier off, so group
    // payloads arriving over the internet are refused there.
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    assert!(!CoreEventVerifier::live(off.clone(), tx).internet_groups);
    let their = b.store().descriptor_export(a.pin(), relays(), NOW).await?;
    assert_eq!(Descriptor::import(&their, NOW)?.capabilities, 3);
    off.descriptor_import(b.pin(), their, true, NOW).await?;
    let on = StoreRoutes::new(a.store());
    let delays: std::collections::BTreeSet<_> = (0..256).map(|_| on.group_delay()).collect();
    assert!(delays.len() > 1 && delays.iter().all(|d| *d <= 15));
    on.refresh(NOW).await?;
    assert!(!on.group_support(b.pin().node_id(), NOW));
    a.store().renew(b.pin(), relays(), false, NOW).await?;
    on.refresh(NOW).await?;
    assert!(on.group_support(b.pin().node_id(), NOW));
    let disabled = StoreRoutes::new(off.clone());
    disabled.refresh(NOW).await?;
    assert!(!disabled.group_support(b.pin().node_id(), NOW));
    off.renew(b.pin(), relays(), false, NOW).await?;
    assert_eq!(off.snapshot(NOW).await?.bindings[0].local.capabilities, 1);
    Ok(())
}

/// A group copy and a membership batch arriving over the internet at a store with internet
/// groups explicitly off are refused by the verifier, leaving no control and no store change;
/// the same events at an on store are accepted, so the refusal is the setting, not the wraps.
#[tokio::test]
async fn group_payloads_are_refused_at_an_off_store_and_leave_nothing() -> Result<()> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use pathweft_core::{GroupMessageCopy, group::GroupMessage};
    let a = Node::new().await;
    let b = Node::new().await;
    pair_off(&a, &b).await?;
    let snap = a.store_off().snapshot(NOW).await?;
    let r = snap.peers.last().unwrap();
    let group = a.id.id();
    let message = GroupMessage::sign(
        &a.id,
        *group.as_bytes(),
        1,
        &[],
        &[[1; 8]],
        [7; 16],
        "hello",
    )?;
    let copy = GroupMessageCopy::new(uuid::Uuid::new_v4(), group, message.wire())?;
    let payloads = [
        Payload::GroupMsg(copy),
        Payload::GroupEvents {
            group_id: group,
            events: vec![URL_SAFE_NO_PAD.encode([1, 2, 3])],
        },
    ];
    for payload in payloads {
        let packet = a.id.seal(b.pin(), payload)?;
        let event = wrap(&ControlWork {
            signer: r.receiving_secret.clone(),
            recipient: r.sender_transport_key,
            relays: relays(),
            body: Body::Data(carrier::encode_carrier(&packet)?),
        });
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let off = CoreEventVerifier::live(b.store_off(), tx.clone());
        assert!(
            !off.internet_groups,
            "the off store switches its verifier off"
        );
        let revision = b.store_off().revision();
        assert!(off.verify(event.clone(), NOW).await?.is_none());
        assert!(
            rx.try_recv().is_err(),
            "no control is queued for a refused payload"
        );
        assert_eq!(b.store_off().revision(), revision, "nothing is left behind");
        let on = CoreEventVerifier::live(b.store(), tx);
        assert!(
            on.verify(event, NOW).await?.is_some(),
            "the same wrap passes when on"
        );
    }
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
    use crate::internet::{authorized::StoreRoutes, service::RouteSource};
    let routes = StoreRoutes::new(b.store());
    routes.refresh(NOW).await?;
    assert!(routes.group_support(a.pin().node_id(), NOW));
    let initial = routes.version();
    let mut d = Descriptor::import(&first, NOW)?;
    let base = d.generation;
    assert!(renewal_due(d.expires, d.expires - 7 * 86400));
    assert_eq!(d.capabilities, 3);
    d.capabilities = 1;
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
    routes.refresh(NOW).await?;
    assert_ne!(routes.version(), initial);
    assert!(!routes.group_support(a.pin().node_id(), NOW));
    let ours = StoreRoutes::new(a.store());
    ours.refresh(NOW).await?;
    assert!(ours.group_support(b.pin().node_id(), NOW));
    assert!(
        b.store()
            .descriptor_import(a.pin(), first, true, NOW)
            .await
            .is_err()
    );
    a.store().renew(b.pin(), relays(), true, NOW).await?;
    assert_eq!(a.store().snapshot(NOW + HORIZON).await?.peers.len(), 1);
    a.store().revoke_contact(b.pin(), false).await?;
    ours.refresh(NOW).await?;
    assert!(!ours.group_support(b.pin().node_id(), NOW));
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
            sent_at_ms: 0,
            reply: None,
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
    let i = a.store().invite_create(relays(), 60, NOW).await?;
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
    let i = a.store().invite_create(relays(), 60, NOW).await?;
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
    let (sa, sb) = (a.store(), b.store());
    pair_with(a, b, &sa, &sb).await
}
/// Pair using the given stores, so a test can pair with internet groups off.
async fn pair_with(a: &Node, b: &Node, sa: &TransportStore, sb: &TransportStore) -> Result<()> {
    let i = sa.invite_create(relays(), 3600, NOW).await?;
    let intro = sb.invite_accept(&i.text, a.pin(), relays(), NOW).await?;
    a.deliver(&intro).await?;
    let id = sa.requests(NOW).await?[0].id;
    let approval = sa.request_decide(id, Some(relays()), NOW).await?.unwrap();
    let confirm = b.deliver(&approval).await?.unwrap();
    assert!(a.deliver(&confirm).await?.is_none());
    assert!(sa.retries(NOW).await?.is_empty());
    assert!(sb.retries(NOW).await?.is_empty());
    Ok(())
}
/// A pair whose descriptors were issued with internet groups off.
async fn pair_off(a: &Node, b: &Node) -> Result<()> {
    let (sa, sb) = (a.store_off(), b.store_off());
    pair_with(a, b, &sa, &sb).await
}
async fn binding_caps(n: &Node) -> (u16, u16) {
    let snap = n.store().snapshot(NOW).await.unwrap();
    let b = &snap.bindings[0];
    (b.local.capabilities, b.remote.capabilities)
}
async fn caps_for(n: &Node, peer: PublicKey) -> (u16, u16) {
    let snap = n.store().snapshot(NOW).await.unwrap();
    let b = snap
        .bindings
        .iter()
        .find(|b| b.remote.identity == peer)
        .unwrap();
    (b.local.capabilities, b.remote.capabilities)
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
async fn held_default_relay_change_is_accepted_without_asking() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let longer = vec![url("a"), url("b"), url("c")];
    let update = a.store().renew(b.pin(), longer.clone(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    // Not allowed yet: nothing qualifies, nothing is written, still held.
    let revision = b.store().revision();
    assert!(
        b.store()
            .accept_default_relay_changes(vec![], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(b.store().revision(), revision, "no qualifying change wrote");
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    assert_eq!(
        a.store().retries(NOW).await?.len(),
        1,
        "sender still retries"
    );
    // The next pass with the defaults allowed accepts without a decision.
    let (got, _) = b
        .store()
        .accept_default_relay_changes(vec![url("b"), url("c")], usize::MAX, NOW)
        .await?;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, a.pin());
    assert!(b.store().relay_updates(NOW).await?.is_empty());
    let routes = b.store().snapshot(NOW).await?;
    assert_eq!(routes.bindings[0].remote.relays, longer);
    // The confirmation reaches the sender, which stops retrying.
    assert!(a.deliver(&got[0].1).await?.is_none());
    assert!(a.store().retries(NOW).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn held_change_with_a_custom_relay_still_asks() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    // One allowed default and one relay nobody allowed.
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b"), url("custom")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    let revision = b.store().revision();
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b"), url("c")], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(b.store().revision(), revision);
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1, "still asked");
    let routes = b.store().snapshot(NOW).await?;
    assert_eq!(routes.bindings[0].remote.relays, relays());
    Ok(())
}

#[tokio::test]
async fn held_drop_only_relay_change_is_accepted_without_asking() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let two = vec![url("a"), url("b")];
    let update = a.store().renew(b.pin(), two, false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    // Dropping a relay names nothing new: accepted whenever the silent
    // pass is enabled, but an empty allowed list disables the pass.
    let update = a.store().renew(b.pin(), relays(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    let (got, _) = b
        .store()
        .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
        .await?;
    assert_eq!(got.len(), 1);
    assert!(b.store().relay_updates(NOW).await?.is_empty());
    assert_eq!(
        b.store().snapshot(NOW).await?.bindings[0].remote.relays,
        relays()
    );
    assert!(a.deliver(&got[0].1).await?.is_none());
    assert!(a.store().retries(NOW).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn declined_relay_change_is_not_silently_accepted_on_resend() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    let allowed = vec![url("b")];
    // The sender retries the refused update: dropped, never held again.
    let retry = a.store().retries(NOW).await?;
    assert!(b.deliver(&retry[0]).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(allowed.clone(), usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    // Near expiry the same update is held for a fresh decision (as today),
    // but the silent pass must still refuse it: the owner declined it.
    let later = NOW + 24 * 86400;
    let retry = a.store().retries(later).await?;
    assert!(b.deliver_at(&retry[0], later).await?.is_none());
    assert_eq!(b.store().relay_updates(later).await?.len(), 1);
    assert!(
        b.store()
            .accept_default_relay_changes(allowed, usize::MAX, later)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(
        b.store().relay_updates(later).await?.len(),
        1,
        "still asked"
    );
    assert_eq!(
        b.store().snapshot(later).await?.bindings[0].remote.relays,
        relays()
    );
    Ok(())
}

#[tokio::test]
async fn declined_relays_stay_refused_when_resigned_with_a_new_sequence() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let refused = vec![url("a"), url("b")];
    let update = a
        .store()
        .renew(b.pin(), refused.clone(), false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    // A renewal re-signs the refused relays with the next sequence. It is
    // held for the owner again (the pair no longer matches), but the silent
    // pass must still refuse it by relay list.
    let update = a.store().renew(b.pin(), refused, false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1, "asks again");
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    assert_eq!(
        b.store().snapshot(NOW).await?.bindings[0].remote.relays,
        relays()
    );
    // A different default set may go through silently, but a silent
    // acceptance never forgets the refusal: the once-refused set still
    // asks afterwards.
    let other = vec![url("a"), url("c")];
    let update = a.store().renew(b.pin(), other.clone(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    let (got, _) = b
        .store()
        .accept_default_relay_changes(vec![url("b"), url("c")], usize::MAX, NOW)
        .await?;
    assert_eq!(got.len(), 1);
    assert!(a.deliver(&got[0].1).await?.is_none());
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
            .await?
            .0
            .is_empty(),
        "refused relays stay refused after a different silent acceptance"
    );
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1, "still asks");
    assert_eq!(
        b.store().snapshot(NOW).await?.bindings[0].remote.relays,
        other
    );
    Ok(())
}

#[tokio::test]
async fn legacy_declined_refusal_asks_permanently() -> Result<()> {
    // A refusal stored by 0.3.13 has the pair but no relay list: some
    // refused relays are unknown, so this contact asks for every change
    // permanently. Refusing again only updates the pair, and approving
    // by hand leaves the refusal untouched.
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    let pin = a.pin();
    b.store()
        .transaction(NOW, true, move |_, st| {
            st.contacts.get_mut(&pin).unwrap().declined_relays.clear();
            Ok(())
        })
        .await?;
    // Re-signed refused relays and a different set both ask.
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("c")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b"), url("c")], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    // Refusing again only updates the pair; the list stays empty.
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    let pin = a.pin();
    let stored = b
        .store()
        .transaction(NOW, false, move |_, st| {
            let c = &st.contacts[&pin];
            Ok((c.declined.is_some(), c.declined_relays.clone()))
        })
        .await?;
    assert_eq!(stored, (true, vec![]), "further refusal leaves always-ask");
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
            .await?
            .0
            .is_empty(),
        "still asks after a further refusal"
    );
    // Approving by hand also leaves the refusal untouched.
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    let pin = a.pin();
    let stored = b
        .store()
        .transaction(NOW, false, move |_, st| {
            let c = &st.contacts[&pin];
            Ok((c.declined.is_some(), c.declined_relays.clone()))
        })
        .await?;
    assert_eq!(
        stored,
        (true, vec![]),
        "approval leaves always-ask untouched"
    );
    let update = a.store().renew(b.pin(), relays(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("c")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b"), url("c")], usize::MAX, NOW)
            .await?
            .0
            .is_empty(),
        "still asks after further approvals"
    );
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    assert_eq!(
        b.store().snapshot(NOW).await?.bindings[0].remote.relays,
        relays()
    );
    Ok(())
}

#[tokio::test]
async fn refused_superset_and_subset_changes_stay_refused() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    // A superset naming a refused relay (b) is not silently accepted.
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b"), url("c")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b"), url("c")], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    assert_eq!(
        b.store().snapshot(NOW).await?.bindings[0].remote.relays,
        relays()
    );
    // Refusing the superset adds c to the remembered relays; a subset of
    // the remembered list naming a refused relay still asks.
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b"), url("c")], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    assert_eq!(
        b.store().snapshot(NOW).await?.bindings[0].remote.relays,
        relays()
    );
    Ok(())
}

#[tokio::test]
async fn refused_removal_renews_as_refused() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let three = vec![url("a"), url("b"), url("c")];
    let update = a.store().renew(b.pin(), three.clone(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    // The owner refuses a change that only removes a relay, and a renewal
    // re-signs that removal: every relay of the change was refused, so
    // the silent pass refuses it even though it names nothing new.
    let two = vec![url("a"), url("b")];
    let update = a.store().renew(b.pin(), two.clone(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    let update = a.store().renew(b.pin(), two, false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1, "asks again");
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b"), url("c")], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    assert_eq!(
        b.store().snapshot(NOW).await?.bindings[0].remote.relays,
        three
    );
    Ok(())
}

#[tokio::test]
async fn manual_approval_removes_only_its_own_relays_from_the_refusal() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    // Manual approval of {a,c} removes only a and c from the refusal:
    // b stays refused.
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("c")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
            .await?
            .0
            .is_empty(),
        "b is still refused"
    );
    // Manual approval of b itself empties the list and clears the refusal.
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    let update = a.store().renew(b.pin(), relays(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    let (got, _) = b
        .store()
        .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
        .await?;
    assert_eq!(got.len(), 1);
    assert!(a.deliver(&got[0].1).await?.is_none());
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    let (got, _) = b
        .store()
        .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
        .await?;
    assert_eq!(got.len(), 1, "refusal cleared by approving b itself");
    assert_eq!(
        b.store().snapshot(NOW).await?.bindings[0].remote.relays,
        vec![url("a"), url("b")]
    );
    Ok(())
}

#[tokio::test]
async fn refusal_list_is_bounded_at_32_and_then_asks_for_everything() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    // Refuse {a, x1} .. {a, x31}: the remembered list holds 32 relays.
    for i in 1..=31 {
        let update = a
            .store()
            .renew(
                b.pin(),
                vec![url("a"), format!("wss://x{i}.org/")],
                false,
                NOW,
            )
            .await?;
        assert!(b.deliver(&update).await?.is_none());
        assert!(
            b.store()
                .relay_update_decide(a.pin(), false, NOW)
                .await?
                .is_none(),
            "refusal {i} held"
        );
    }
    // One more distinct relay would exceed the bound: the stored list
    // becomes empty, which means always ask.
    let update = a
        .store()
        .renew(
            b.pin(),
            vec![url("a"), "wss://x32.org/".to_string()],
            false,
            NOW,
        )
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    let pin = a.pin();
    let stored = b
        .store()
        .transaction(NOW, false, move |_, st| {
            let c = &st.contacts[&pin];
            Ok((c.declined.is_some(), c.declined_relays.clone()))
        })
        .await?;
    assert_eq!(
        stored,
        (true, vec![]),
        "bound overflow stores an empty list"
    );
    // Always ask, even for a relay never refused before.
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("new")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("new")], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    // Refusing again only updates the pair: the list stays empty, so
    // the first refused relay (x1) still asks.
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    let pin = a.pin();
    let stored = b
        .store()
        .transaction(NOW, false, move |_, st| {
            let c = &st.contacts[&pin];
            Ok((c.declined.is_some(), c.declined_relays.clone()))
        })
        .await?;
    assert_eq!(
        stored,
        (true, vec![]),
        "further refusal leaves the list empty"
    );
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("x1")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("x1")], usize::MAX, NOW)
            .await?
            .0
            .is_empty(),
        "first refused relay still asks after a further refusal"
    );
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    // Approving by hand also leaves the empty-list refusal untouched.
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    let pin = a.pin();
    let stored = b
        .store()
        .transaction(NOW, false, move |_, st| {
            let c = &st.contacts[&pin];
            Ok((c.declined.is_some(), c.declined_relays.clone()))
        })
        .await?;
    assert_eq!(
        stored,
        (true, vec![]),
        "approval leaves always-ask untouched"
    );
    let update = a.store().renew(b.pin(), relays(), false, NOW).await?;
    assert!(b.deliver(&update).await?.is_none());
    let ack = b
        .store()
        .relay_update_decide(a.pin(), true, NOW)
        .await?
        .unwrap();
    assert!(a.deliver(&ack).await?.is_none());
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("x1")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("x1")], usize::MAX, NOW)
            .await?
            .0
            .is_empty(),
        "first refused relay still asks after further approvals"
    );
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    assert_eq!(
        b.store().snapshot(NOW).await?.bindings[0].remote.relays,
        relays()
    );
    Ok(())
}

#[tokio::test]
async fn expired_manual_approval_leaves_the_refusal_unchanged() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    let pin = a.pin();
    let before = b
        .store()
        .transaction(NOW, false, move |_, st| {
            let c = &st.contacts[&pin];
            Ok((c.declined, c.declined_relays.clone()))
        })
        .await?;
    assert_eq!(before.1, vec![url("a"), url("b")]);
    assert!(before.0.is_some());
    // A new change is held, then approved only after it has expired:
    // the approval fails (nothing is accepted or confirmed) and the
    // stored refusal is exactly as it was.
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("c")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    let later = NOW + 31 * 86400;
    assert!(
        b.store()
            .relay_update_decide(a.pin(), true, later)
            .await?
            .is_none(),
        "expired change cannot be approved"
    );
    assert!(b.store().relay_updates(later).await?.is_empty());
    let pin = a.pin();
    let after = b
        .store()
        .transaction(later, false, move |_, st| {
            let c = &st.contacts[&pin];
            Ok((c.declined, c.declined_relays.clone()))
        })
        .await?;
    assert_eq!(
        after, before,
        "failed approval leaves the refusal unchanged"
    );
    Ok(())
}

#[tokio::test]
async fn silent_pass_respects_the_caller_limit() -> Result<()> {
    let (a, b, c) = (Node::new().await, Node::new().await, Node::new().await);
    pair(&a, &b).await?;
    pair(&c, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    let update = c
        .store()
        .renew(b.pin(), vec![url("a"), url("c")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 2);
    let (got, more) = b
        .store()
        .accept_default_relay_changes(vec![url("b"), url("c")], 1, NOW)
        .await?;
    assert_eq!(got.len(), 1, "at most the limit is accepted");
    assert!(more, "the rest is reported left behind");
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    let (got, more) = b
        .store()
        .accept_default_relay_changes(vec![url("b"), url("c")], 16, NOW)
        .await?;
    assert_eq!(got.len(), 1);
    assert!(!more);
    assert!(b.store().relay_updates(NOW).await?.is_empty());
    let snap = b.store().snapshot(NOW).await?;
    let mut lists: Vec<_> = snap
        .bindings
        .iter()
        .map(|x| x.remote.relays.clone())
        .collect();
    lists.sort();
    assert_eq!(
        lists,
        vec![vec![url("a"), url("b")], vec![url("a"), url("c")]]
    );
    Ok(())
}

#[tokio::test]
async fn held_change_with_expired_current_descriptor_is_not_silently_accepted() -> Result<()> {
    // The accepted descriptor has expired while the held change and our
    // own descriptor are still valid. Without the current-pair guard in
    // `qualifies` this change would be silently accepted.
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let day = 86400;
    // B renews its own descriptor at +20d (valid to +50d); A's accepted
    // descriptor on B still expires at +30d.
    let t20 = NOW + 20 * day;
    let update = b.store().renew(a.pin(), relays(), false, t20).await?;
    let echo = a.deliver_at(&update, t20).await?.unwrap();
    assert!(b.deliver_at(&echo, t20).await?.is_none());
    // At +25d A proposes a longer list (valid to +55d): held on B.
    let t25 = NOW + 25 * day;
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, t25)
        .await?;
    assert!(b.deliver_at(&update, t25).await?.is_none());
    assert_eq!(b.store().relay_updates(t25).await?.len(), 1);
    // At +35d the accepted descriptor is expired: no silent acceptance,
    // and the still-valid held change remains listed for the owner.
    let t35 = NOW + 35 * day;
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b")], usize::MAX, t35)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(b.store().relay_updates(t35).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn held_change_for_a_blocked_contact_is_not_silently_accepted() -> Result<()> {
    // The blocked flag normally clears any held change (revoke), and a
    // node-level block is applied by reconcile_blocks at the start of
    // every transaction, so this state is constructed directly to prove
    // the `current` guard in `qualifies`: without it the blocked
    // contact's proposal would be taken and discarded when the other
    // contact's acceptance triggers the save.
    let (a, b, c) = (Node::new().await, Node::new().await, Node::new().await);
    pair(&a, &b).await?;
    pair(&c, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    let update = c
        .store()
        .renew(b.pin(), vec![url("a"), url("c")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 2);
    let pin = a.pin();
    b.store()
        .transaction(NOW, true, move |_, st| {
            st.contacts.get_mut(&pin).unwrap().blocked = true;
            Ok(())
        })
        .await?;
    let (got, _) = b
        .store()
        .accept_default_relay_changes(vec![url("b"), url("c")], usize::MAX, NOW)
        .await?;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, c.pin(), "only the unblocked contact is accepted");
    let held = b.store().relay_updates(NOW).await?;
    assert_eq!(held.len(), 1, "blocked contact's change is still held");
    assert_eq!(held[0].identity, a.pin());
    let snap = b.store().snapshot(NOW).await?;
    assert!(
        snap.bindings.iter().all(|x| x.remote.identity != a.pin()),
        "blocked contact has no binding"
    );
    Ok(())
}

#[tokio::test]
async fn blocked_or_expired_contact_change_is_never_silently_accepted() -> Result<()> {
    let (a, b) = (Node::new().await, Node::new().await);
    pair(&a, &b).await?;
    let url = |name: &str| format!("wss://{name}.org/");
    let update = a
        .store()
        .renew(b.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(b.deliver(&update).await?.is_none());
    b.store().revoke_contact(a.pin(), true).await?;
    assert!(
        b.store()
            .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert!(b.store().snapshot(NOW).await?.bindings.is_empty());
    // Expired: a proposal held past its descriptor expiry is not accepted.
    let (c, d) = (Node::new().await, Node::new().await);
    pair(&c, &d).await?;
    let update = c
        .store()
        .renew(d.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(d.deliver(&update).await?.is_none());
    let later = NOW + 31 * 86400;
    assert!(
        d.store()
            .accept_default_relay_changes(vec![url("b")], usize::MAX, later)
            .await?
            .0
            .is_empty()
    );
    assert!(d.store().relay_updates(later).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn silent_pass_never_approves_invites_or_first_pairing() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let i = a.store().invite_create(relays(), 3600, NOW).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    // The import side: nothing to accept silently, still waiting for them.
    assert!(
        b.store()
            .accept_default_relay_changes(relays(), usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(b.store().snapshot(NOW).await?.pending.len(), 1);
    a.deliver(&intro).await?;
    // The inviter side: the introduction still needs the owner's decision.
    assert!(
        a.store()
            .accept_default_relay_changes(relays(), usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(a.store().requests(NOW).await?.len(), 1);
    // The owner approves the request. On A the pairing now waits for B's
    // first update (exchange in Reply, approval retried until then).
    let id = a.store().requests(NOW).await?[0].id;
    let approval = a
        .store()
        .request_decide(id, Some(relays()), NOW)
        .await?
        .unwrap();
    let confirm = b.deliver(&approval).await?.unwrap();
    assert!(
        !a.store().retries(NOW).await?.is_empty(),
        "pairing still in flight on a"
    );
    // Before that first update confirms the pairing, B proposes a relay
    // change: held on A. The silent pass must not accept it, or it would
    // meddle with a pairing completion that belongs to the update path.
    let url = |name: &str| format!("wss://{name}.org/");
    let moved = b
        .store()
        .renew(a.pin(), vec![url("a"), url("b")], false, NOW)
        .await?;
    assert!(a.deliver(&moved).await?.is_none());
    assert_eq!(a.store().relay_updates(NOW).await?.len(), 1);
    assert!(
        a.store()
            .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(
        a.store().relay_updates(NOW).await?.len(),
        1,
        "held change untouched while pairing waits"
    );
    assert!(
        !a.store().retries(NOW).await?.is_empty(),
        "pairing still waiting for the first update"
    );
    // The first update completes the pairing the normal way; only then
    // may the silent pass take the held change.
    assert!(a.deliver(&confirm).await?.is_none());
    assert!(a.store().retries(NOW).await?.is_empty());
    let (got, _) = a
        .store()
        .accept_default_relay_changes(vec![url("b")], usize::MAX, NOW)
        .await?;
    assert_eq!(got.len(), 1);
    assert!(b.deliver(&got[0].1).await?.is_none());
    assert!(b.store().retries(NOW).await?.is_empty());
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
async fn capability_change_renews_both_sides() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_off(&a, &b).await?;
    assert_eq!(binding_caps(&a).await, (1, 1));
    // An app update reopens both stores with internet groups on.
    let (sa, sb) = (a.store(), b.store());
    let (ua, ub) = (sa.renew_due(NOW).await?, sb.renew_due(NOW).await?);
    assert_eq!((ua.len(), ub.len()), (1, 1));
    // One change is one renewal, not one a minute.
    assert!(sa.renew_due(NOW).await?.is_empty());
    assert!(sb.renew_due(NOW).await?.is_empty());
    let echo_b = b.deliver(&ua[0]).await?.unwrap();
    let echo_a = a.deliver(&ub[0]).await?.unwrap();
    assert!(a.deliver(&echo_b).await?.is_none());
    assert!(b.deliver(&echo_a).await?.is_none());
    assert_eq!(binding_caps(&a).await, (3, 3));
    assert_eq!(binding_caps(&b).await, (3, 3));
    // Renewing the descriptor is not a relay change: nobody is asked.
    assert!(sa.relay_updates(NOW).await?.is_empty());
    assert!(sb.relay_updates(NOW).await?.is_empty());
    // Settled: the next tick neither renews nor writes.
    let revision = sa.revision();
    assert!(sa.renew_due(NOW).await?.is_empty());
    assert_eq!(sa.revision(), revision);
    Ok(())
}

#[tokio::test]
async fn one_sided_capability_change_is_accepted_without_asking() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_off(&a, &b).await?;
    // Only a gets the update that turns internet groups on.
    let sa = a.store();
    let sb = b.store_off();
    let update = sa.renew_due(NOW).await?;
    assert_eq!(update.len(), 1);
    let echo = b.deliver(&update[0]).await?.unwrap();
    assert!(a.deliver(&echo).await?.is_none());
    // b accepts the new capabilities without asking its owner.
    assert!(b.store().relay_updates(NOW).await?.is_empty());
    assert_eq!(binding_caps(&a).await, (3, 1));
    assert_eq!(binding_caps(&b).await, (1, 3));
    // Neither side keeps renewing: each advertises what its own store offers.
    assert!(sa.renew_due(NOW).await?.is_empty());
    assert!(sb.renew_due(NOW).await?.is_empty());
    // A real relay change is still held for the owner's consent.
    let moved = sa
        .renew(b.pin(), vec!["wss://b.org/".into()], false, NOW)
        .await?;
    assert!(b.deliver(&moved).await?.is_none());
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn crossed_capability_renewals_settle() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_off(&a, &b).await?;
    let (sa, sb) = (a.store(), b.store());
    // Both renew at the same moment, before either update is delivered.
    let (ua, ub) = (sa.renew_due(NOW).await?, sb.renew_due(NOW).await?);
    assert_eq!((ua.len(), ub.len()), (1, 1));
    let echo_b = b.deliver(&ua[0]).await?.unwrap();
    let echo_a = a.deliver(&ub[0]).await?.unwrap();
    // Each echo repeats the descriptor the other side now holds.
    assert!(a.deliver(&echo_b).await?.is_none());
    assert!(b.deliver(&echo_a).await?.is_none());
    assert_eq!(binding_caps(&a).await, (3, 3));
    assert_eq!(binding_caps(&b).await, (3, 3));
    // updating cleared on both: no retries are left and nothing renews.
    assert!(sa.retries(NOW).await?.is_empty());
    assert!(sb.retries(NOW).await?.is_empty());
    assert!(sa.renew_due(NOW).await?.is_empty());
    assert!(sb.renew_due(NOW).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn descriptor_export_after_the_setting_is_turned_on_has_the_new_capability() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_off(&a, &b).await?;
    let text = a.store().descriptor_export(b.pin(), relays(), NOW).await?;
    assert_eq!(Descriptor::import(&text, NOW)?.capabilities, 3);
    Ok(())
}

#[tokio::test]
async fn turning_capabilities_off_renews_back_to_one() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair(&a, &b).await?;
    assert_eq!(binding_caps(&a).await, (3, 3));
    // The setting is turned off again: both stores advertise 1.
    let (sa, sb) = (a.store_off(), b.store_off());
    let (ua, ub) = (sa.renew_due(NOW).await?, sb.renew_due(NOW).await?);
    assert_eq!((ua.len(), ub.len()), (1, 1));
    let echo_b = b.deliver(&ua[0]).await?.unwrap();
    let echo_a = a.deliver(&ub[0]).await?.unwrap();
    assert!(a.deliver(&echo_b).await?.is_none());
    assert!(b.deliver(&echo_a).await?.is_none());
    assert_eq!(binding_caps(&a).await, (1, 1));
    assert_eq!(binding_caps(&b).await, (1, 1));
    assert!(sa.renew_due(NOW).await?.is_empty());
    assert!(sb.renew_due(NOW).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_capability_renewal_after_an_unconfirmed_rotation_uses_the_seal() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_off(&a, &b).await?;
    // Rotate the key and lose the update: b still knows the old generation.
    a.store_off().renew(b.pin(), relays(), true, NOW).await?;
    // A week later the stuck update no longer blocks a renewal, and the
    // advertised capabilities changed in the meantime.
    let t = NOW + 7 * 86400 + 1;
    let renewed = a.store().renew_due(t).await?;
    assert_eq!(renewed.len(), 1);
    // b accepts it: signed with the generation b holds, not the rotated one.
    assert!(b.deliver_at(&renewed[0], t).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn one_failing_contact_does_not_stop_or_half_change_another() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    pair_off(&a, &b).await?;
    pair_off(&a, &c).await?;
    // A real failure: generation 0 cannot be derived. It is planted as the
    // seal an unconfirmed rotation would leave.
    let pin = b.pin();
    a.store_off()
        .transaction(NOW, true, move |_, st| {
            st.contacts.get_mut(&pin).unwrap().seal = Some(0);
            Ok(())
        })
        .await?;
    let sa = a.store();
    let renewed = sa.renew_due(NOW).await?;
    assert_eq!(renewed.len(), 1);
    // The failing contact is untouched: no new descriptor, nothing to retry.
    assert_eq!(caps_for(&a, b.pin()).await, (1, 1));
    assert_eq!(sa.retries(NOW).await?.len(), 1);
    // The healthy contact renewed.
    assert_eq!(caps_for(&a, c.pin()).await, (3, 1));
    // With every contact failing, nothing is written or bumped each minute.
    let pin = c.pin();
    sa.transaction(NOW, true, move |_, st| {
        st.contacts.get_mut(&pin).unwrap().seal = Some(0);
        Ok(())
    })
    .await?;
    let revision = sa.revision();
    assert!(sa.renew_due(NOW).await?.is_empty());
    assert_eq!(sa.revision(), revision);
    Ok(())
}

#[tokio::test]
async fn an_export_that_issues_a_descriptor_is_delivered_by_retries() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_off(&a, &b).await?;
    let sa = a.store();
    // The export issues a new descriptor because the capabilities changed.
    let text = sa.descriptor_export(b.pin(), relays(), NOW).await?;
    assert_eq!(Descriptor::import(&text, NOW)?.capabilities, 3);
    let retry = sa.retries(NOW).await?;
    assert_eq!(retry.len(), 1);
    let echo = b.deliver(&retry[0]).await?.unwrap();
    assert!(a.deliver(&echo).await?.is_none());
    assert!(sa.retries(NOW + 60).await?.is_empty());
    // A first export for a contact with no peer starts no useless retries.
    let c = Node::new().await;
    let d = Node::new().await;
    c.store().pin(d.pin()).await?;
    c.store().descriptor_export(d.pin(), relays(), NOW).await?;
    assert!(c.store().retries(NOW).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn no_renewal_when_both_stores_stay_off() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_off(&a, &b).await?;
    let (sa, sb) = (a.store_off(), b.store_off());
    let revision = sa.revision();
    assert!(sa.renew_due(NOW).await?.is_empty());
    assert!(sb.renew_due(NOW).await?.is_empty());
    assert_eq!(sa.revision(), revision);
    Ok(())
}

#[tokio::test]
async fn an_unconfirmed_update_blocks_a_capability_renewal() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_off(&a, &b).await?;
    let sa = a.store();
    let first = sa.renew_due(NOW).await?;
    assert_eq!(first.len(), 1);
    // Still in flight: even a new capability change (turning it back off)
    // waits for the peer's confirmation.
    assert!(a.store_off().renew_due(NOW + 60).await?.is_empty());
    let echo = b.deliver(&first[0]).await?.unwrap();
    assert!(a.deliver(&echo).await?.is_none());
    // Confirmed: the pending capability change renews now.
    assert_eq!(a.store_off().renew_due(NOW + 120).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn held_and_refused_relay_changes_survive_a_capability_renewal() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_off(&a, &b).await?;
    let other = vec!["wss://b.org/".to_string()];
    let moved = a.store_off().renew(b.pin(), other, false, NOW).await?;
    assert!(b.deliver(&moved).await?.is_none());
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    // b's capabilities change: the held relay change stays held.
    let renew = b.store().renew_due(NOW).await?;
    assert_eq!(renew.len(), 1);
    let echo = a.deliver(&renew[0]).await?.unwrap();
    assert!(b.deliver(&echo).await?.is_none());
    assert_eq!(b.store().relay_updates(NOW).await?.len(), 1);
    // Refuse it, then change capabilities again (after the week's escape):
    // the refusal is remembered instead of asking again.
    assert!(
        b.store()
            .relay_update_decide(a.pin(), false, NOW)
            .await?
            .is_none()
    );
    assert!(b.store().relay_updates(NOW).await?.is_empty());
    let t = NOW + 7 * 86400 + 1;
    let back = b.store_off().renew_due(t).await?;
    assert_eq!(back.len(), 1);
    let echo = a.deliver_at(&back[0], t).await?.unwrap();
    assert!(b.deliver_at(&echo, t).await?.is_none());
    assert!(b.store().relay_updates(t).await?.is_empty());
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

/// A verified control event for `w`, so a replay can reach `receive` even when the
/// verifier would not hand the same wrap over twice.
fn control(w: &ControlWork, now: u64) -> VerifiedControl {
    let body = match &w.body {
        Body::Introduction(b) => Body::Introduction(b.clone()),
        Body::Approval(b) => Body::Approval(b.clone()),
        Body::Update(b) => Body::Update(b.clone()),
        Body::Data(_) => unreachable!("a control never carries data"),
    };
    VerifiedControl {
        author: keys::public_key(&w.signer).unwrap(),
        recipient: w.recipient,
        body,
        created_at: now,
    }
}

/// Run one operation and require the saved state to have changed exactly when the
/// store revision moved. This checks the dirty flag of every path at once.
async fn checked<T>(node: &Node, f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    let store = node.store();
    let before_revision = store.revision();
    let before = serde_json::to_vec(&store.load()?)?;
    let out = f.await?;
    let after_revision = store.revision();
    let after = serde_json::to_vec(&store.load()?)?;
    assert_eq!(
        before != after,
        before_revision != after_revision,
        "state changed: {}, revision changed: {}",
        before != after,
        before_revision != after_revision
    );
    Ok(out)
}

#[tokio::test]
async fn every_control_save_matches_the_state_it_changed() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let i = a.store().invite_create(relays(), 3600, NOW).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), NOW)
        .await?;
    checked(&a, a.deliver(&intro)).await?;
    checked(&a, a.deliver(&intro)).await?; // a duplicate introduction
    checked(&a, a.deliver(&b.store().retries(NOW).await?[0])).await?;
    let id = a.store().requests(NOW).await?[0].id;
    let approval = a.store().request_approve(id, NOW).await?;
    let confirm = checked(&b, b.deliver(&approval)).await?.unwrap();
    checked(&b, b.deliver(&approval)).await?; // a replayed approval
    checked(&a, a.deliver(&confirm)).await?;
    let update = a.store().renew(b.pin(), relays(), true, NOW).await?;
    let ack = checked(&b, b.deliver(&update)).await?.unwrap();
    checked(&a, a.deliver(&ack)).await?;
    // An update B already holds: its first repeat answers a lost echo, the next is a no-op.
    let snap = b.store().snapshot(NOW).await?;
    let recipient = snap.bindings[0].local.receiving_key;
    let author = snap.bindings[0].remote.receiving_key;
    let current = a.store().snapshot(NOW).await?.bindings.remove(0).local;
    let bytes = current.sign(&a.id, NOW)?;
    let unchanged = || VerifiedControl {
        author,
        recipient,
        body: Body::Update(bytes.clone()),
        created_at: NOW,
    };
    checked(&b, b.store().receive(unchanged(), false, NOW)).await?;
    checked(&b, b.store().receive(unchanged(), false, NOW)).await?;
    // A relay change waits for consent: holding it saves, a replay saves nothing.
    let proposal = a
        .store()
        .renew(b.pin(), vec!["wss://b.example.org/".into()], false, NOW + 1)
        .await?;
    checked(&b, b.deliver_at(&proposal, NOW + 1)).await?;
    checked(
        &b,
        b.store()
            .receive(control(&proposal, NOW + 1), false, NOW + 1),
    )
    .await?;
    Ok(())
}

// ---- E-90: late invite approval against an already-live contact ----

async fn pair_at(a: &Node, b: &Node, t: u64) -> Result<()> {
    let i = a.store().invite_create(relays(), 3600, t).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), t)
        .await?;
    a.deliver_at(&intro, t).await?;
    let id = a.store().requests(t).await?[0].id;
    let approval = a
        .store()
        .request_decide(id, Some(relays()), t)
        .await?
        .unwrap();
    let confirm = b.deliver_at(&approval, t).await?.unwrap();
    assert!(a.deliver_at(&confirm, t).await?.is_none());
    Ok(())
}

/// Live pair, then A invites again and approves at `t`. Returns the approval
/// work (not yet delivered) and the invite expiry.
async fn second_approval(a: &Node, b: &Node, ttl: u64, t: u64) -> Result<(ControlWork, u64)> {
    let i = a.store().invite_create(relays(), ttl, t).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), relays(), t)
        .await?;
    a.deliver_at(&intro, t).await?;
    let id = a.store().requests(t).await?[0].id;
    let approval = a
        .store()
        .request_decide(id, Some(relays()), t)
        .await?
        .unwrap();
    Ok((approval, i.expires))
}

async fn gens_at(n: &Node, peer: PublicKey, now: u64) -> (u64, u64) {
    let snap = n.store().snapshot(now).await.unwrap();
    let b = snap
        .bindings
        .iter()
        .find(|x| x.remote.identity == peer)
        .unwrap();
    (b.local.generation, b.remote.generation)
}

async fn data_at(from: &Node, to: &Node, now: u64) -> Value {
    let snap = from.store().snapshot(now).await.unwrap();
    let binding = snap
        .bindings
        .iter()
        .find(|x| x.remote.identity == to.pin())
        .unwrap();
    let route = snap
        .peers
        .iter()
        .find(|r| {
            keys::public_key(&r.receiving_secret).is_ok_and(|k| k == binding.local.receiving_key)
        })
        .unwrap();
    let packet = from
        .id
        .seal(
            to.pin(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "hello".into(),
            },
        )
        .unwrap();
    let gift = nip59::wrap(
        &route.receiving_secret,
        &binding.remote.receiving_key,
        &Body::Data(carrier::encode_carrier(&packet).unwrap()),
        now,
    )
    .unwrap();
    serde_json::from_str(gift.event_json().unwrap()).unwrap()
}

async fn verify_data(n: &Node, event: Value, now: u64) -> bool {
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    CoreEventVerifier::live(n.store(), tx)
        .verify(event, now)
        .await
        .unwrap()
        .is_some()
}

#[tokio::test]
async fn e90_b_offline_past_expiry_repairs_both_ways() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let g1b_local = gens_at(&b, a.pin(), NOW).await.0;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    // B stays offline: approval never delivered. A passes expiry.
    let now = exp + 10;
    let snap = a.store().snapshot(now).await?;
    assert!(
        snap.incomplete.is_empty(),
        "E-90: live contact must not be left incomplete"
    );
    assert_eq!(
        gens_at(&a, b.pin(), now).await.1,
        g1b_local,
        "peer restored to g1"
    );
    // Repair: normal Update retries sealed with A's old generation to B's g1 inbox.
    let retries = a.store().retries(now).await?;
    assert!(!retries.is_empty(), "E-90: repair update must be retried");
    let mut done = false;
    let mut used_repair = None;
    for (idx, w) in retries.iter().enumerate() {
        if let Ok(Some(echo)) = b.deliver_at(w, now).await {
            a.deliver_at(&echo, now + 1).await?;
            used_repair = Some(idx);
            done = true;
        }
    }
    assert!(done, "a repair update completed the echo");
    // Restart: fresh store handles reload from disk and see the completed pairing.
    assert_eq!(a.store().snapshot(now + 2).await?.bindings.len(), 1);
    // Replay for case 1: the repair update again and the old approval change nothing.
    let before_replay = (
        gens_at(&a, b.pin(), now + 2).await,
        gens_at(&b, a.pin(), now + 2).await,
    );
    if let Some(idx) = used_repair {
        let _ = b.deliver_at(&retries[idx], now + 2).await;
    }
    let _ = b.deliver_late(&approval, NOW, now + 2).await;
    assert_eq!(
        (
            gens_at(&a, b.pin(), now + 2).await,
            gens_at(&b, a.pin(), now + 2).await
        ),
        before_replay,
        "replayed repair/approval after case 1 changes nothing"
    );
    assert!(a.store().retries(now + 2).await?.is_empty());
    // Keys match: A local=gA2, B peer=gA2; B local=g1b, A peer=g1b.
    assert_eq!(
        gens_at(&a, b.pin(), now + 2).await,
        (gens_at(&b, a.pin(), now + 2).await.1, g1b_local)
    );
    assert_eq!(gens_at(&b, a.pin(), now + 2).await.0, g1b_local);
    assert!(
        verify_data(&b, data_at(&a, &b, now + 2).await, now + 2).await,
        "A->B data"
    );
    assert!(
        verify_data(&a, data_at(&b, &a, now + 2).await, now + 2).await,
        "B->A data"
    );
    Ok(())
}

#[tokio::test]
async fn e90_late_confirmation_after_expiry_completes_live_pairing() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let confirm = b.deliver_at(&approval, NOW).await?.unwrap();
    let g2b = gens_at(&b, a.pin(), NOW).await.0;
    let now = exp + 10;
    // B sends data with its new key while A has already expired the Reply.
    let _ = a.store().snapshot(now).await?;
    assert!(
        verify_data(&a, data_at(&b, &a, now).await, now).await,
        "B new-key data in window must not be lost"
    );
    a.deliver_late(&confirm, NOW, now).await?;
    let snap = a.store().snapshot(now).await?;
    assert!(snap.incomplete.is_empty());
    assert_eq!(
        gens_at(&a, b.pin(), now).await.1,
        g2b,
        "pairing completed on new keys"
    );
    assert!(a.store().retries(now).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn e90_lost_confirmation_still_repairs_to_same_keys() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let _confirm = b.deliver_at(&approval, NOW).await?.unwrap(); // confirmation lost
    let g2b = gens_at(&b, a.pin(), NOW).await.0;
    let now = exp + 10;
    let _ = a.store().snapshot(now).await?;
    // Normal update/echo brings both to the same keys.
    let mut done = false;
    for _round in 0..4 {
        for w in a.store().retries(now + _round).await? {
            if let Ok(Some(echo)) = b.deliver_at(&w, now + _round).await
                && a.deliver_at(&echo, now + _round).await.is_ok()
            {
                done = true;
            }
        }
        if done {
            break;
        }
    }
    assert!(done, "update/echo completed the pairing");
    assert_eq!(gens_at(&a, b.pin(), now + 10).await.1, g2b);
    assert_eq!(
        gens_at(&a, b.pin(), now + 10).await.0,
        gens_at(&b, a.pin(), now + 10).await.1
    );
    assert!(verify_data(&b, data_at(&a, &b, now + 10).await, now + 10).await);
    Ok(())
}

#[tokio::test]
async fn e90_revoke_block_and_stop_never_restore() -> Result<()> {
    for block in [false, true] {
        let a = Node::new().await;
        let b = Node::new().await;
        pair_at(&a, &b, NOW).await?;
        let (_approval, exp) = second_approval(&a, &b, 60, NOW).await?;
        let saved_now = exp + 10;
        assert!(
            !a.store().retries(saved_now).await?.is_empty(),
            "restore saved before revoke"
        );
        assert!(
            a.store()
                .snapshot(saved_now)
                .await?
                .bindings
                .iter()
                .any(|x| x.remote.identity == b.pin())
        );
        a.store().revoke_contact(b.pin(), block).await?; // during exchange
        let now = exp + 10;
        let snap = a.store().snapshot(now).await?;
        assert!(snap.incomplete.is_empty() && snap.bindings.is_empty());
        assert!(
            a.store().load()?.contacts[&b.pin()]
                .repair_candidates
                .is_empty()
        );
        assert!(
            a.store().retries(now).await?.is_empty(),
            "no repair after revoke/stop"
        );
    }
    // After expiry (restore already happened): revoke must end it, nothing restored again.
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (_approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let now = exp + 10;
    assert!(
        !a.store().retries(now).await?.is_empty(),
        "restore saved before revoke"
    );
    a.store().revoke_contact(b.pin(), true).await?;
    let snap = a.store().snapshot(now).await?;
    assert!(snap.bindings.is_empty() && a.store().retries(now).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn e90_expired_previous_peer_is_not_restored() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    let t0 = NOW - 29 * 86400;
    pair_at(&a, &b, t0).await?;
    // Previous peer descriptor expires t0+30d = NOW+86400. Invite lives past it.
    let t1 = NOW + 80000;
    let (_approval, exp) = second_approval(&a, &b, 86400, t1).await?;
    let g2 = gens_at(&a, b.pin(), t1).await.1;
    let now = exp + 10;
    assert!(now > NOW + 86400);
    let snap = a.store().snapshot(now).await?;
    assert_eq!(
        snap.incomplete,
        vec![b.pin()],
        "expired previous: defined incomplete, no restore"
    );
    assert_eq!(
        gens_at(&a, b.pin(), now).await.1,
        g2,
        "expired previous descriptor not restored"
    );
    assert!(a.store().retries(now).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn e90_restart_and_store_formats() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (_approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    // Restart: fresh store objects (state is reloaded from disk each time).
    let a2 = a.store();
    let b2 = b.store();
    let now = exp + 10;
    assert!(
        a2.snapshot(now).await?.incomplete.is_empty(),
        "restored state survived restart"
    );
    // Old format (0.3.16): strip the new E-90 fields from the stored JSON; must load.
    let dir = a.root.join(hex::encode(a.id.id().as_bytes()));
    let path = dir.join("authorization");
    let mut v: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert!(
        serde_json::to_string(&v)?.contains("prev_peer"),
        "new fields present before strip"
    );
    for e in v["exchanges"].as_array_mut().unwrap() {
        if let Some(o) = e.as_object_mut() {
            o.remove("prev_peer");
            o.remove("prev_ours_generation");
            o.remove("candidate_peer");
        }
    }
    for c in v["contacts"].as_object_mut().unwrap().values_mut() {
        if let Some(o) = c.as_object_mut() {
            o.remove("repair_candidate");
            o.remove("repair_candidates");
            o.remove("candidate");
        }
    }
    fs::write(&path, serde_json::to_vec(&v)?)?;
    assert!(a2.snapshot(NOW).await.is_ok(), "0.3.16-shaped store loads");
    assert_eq!(
        a2.snapshot(exp + 10).await?.incomplete,
        vec![b.pin()],
        "old-build store without the fields: safe old expiry, no restore"
    );
    // Unknown fields ignored.
    v["exchanges"][0]
        .as_object_mut()
        .unwrap()
        .insert("future_field".into(), Value::from(1));
    fs::write(&path, serde_json::to_vec(&v)?)?;
    assert!(a2.snapshot(NOW).await.is_ok(), "unknown fields ignored");
    let _ = b2;
    Ok(())
}

#[tokio::test]
async fn e90_queued_data_packet_survives_repair() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (_approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    // A queues a sealed packet while the Reply is pending. The journal keeps
    // the envelope and the publisher re-wraps it with the current route on
    // every attempt (`publisher.rs`: target derived per attempt, carrier
    // re-encoded from the stored packet), so the queued envelope itself --
    // not the stale wrap addressed to B's rotated inbox -- is what retries.
    let packet = a.id.seal(
        b.pin(),
        Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: "hello".into(),
        },
    )?;
    let carrier = carrier::encode_carrier(&packet)?;
    let now = exp + 10;
    let _ = a.store().snapshot(now).await?;
    for w in a.store().retries(now).await? {
        if let Ok(Some(echo)) = b.deliver_at(&w, now).await {
            a.deliver_at(&echo, now + 1).await?;
        }
    }
    // Re-wrap the queued envelope with the post-repair route, as the publisher does.
    let snap = a.store().snapshot(now + 2).await?;
    let binding = &snap.bindings[0];
    let route = snap
        .peers
        .iter()
        .find(|r| {
            keys::public_key(&r.receiving_secret).is_ok_and(|k| k == binding.local.receiving_key)
        })
        .unwrap();
    let gift = nip59::wrap(
        &route.receiving_secret,
        &binding.remote.receiving_key,
        &Body::Data(carrier),
        now + 2,
    )?;
    let event: Value = serde_json::from_str(gift.event_json()?)?;
    assert!(
        verify_data(&b, event, now + 2).await,
        "queued envelope delivered after repair (journal retry layer)"
    );
    Ok(())
}

#[tokio::test]
async fn e90_replayed_old_update_and_approval_change_nothing() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    // Old (g1) B descriptor bytes, as held by A before the second invite.
    let snap0 = a.store().snapshot(NOW).await?;
    let old_recv = snap0.bindings[0].remote.receiving_key;
    let old_bytes = snap0.bindings[0].remote.sign(&b.id, NOW)?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let confirm = b.deliver_at(&approval, NOW).await?.unwrap();
    let now = exp + 10;
    let _ = a.store().snapshot(now).await?;
    a.deliver_late(&confirm, NOW, now).await?;
    let before = gens_at(&a, b.pin(), now).await;
    let rev = a.store().revision();
    // Replayed old Update (g1) directly at the store: refused, no rollback.
    let binding = a.store().snapshot(now).await?.bindings.remove(0);
    let replay = VerifiedControl {
        author: old_recv,
        recipient: binding.local.receiving_key,
        body: Body::Update(old_bytes),
        created_at: now,
    };
    assert!(a.store().receive(replay, false, now).await.is_err());
    assert_eq!(gens_at(&a, b.pin(), now).await, before);
    // Replayed approval at B: answered unchanged, keys unchanged.
    let b_before = gens_at(&b, a.pin(), now).await;
    assert!(
        b.deliver_late(&approval, NOW, now).await.is_err(),
        "replayed approval refused after expiry"
    );
    assert_eq!(gens_at(&b, a.pin(), now).await, b_before);
    let _ = rev;
    Ok(())
}

// ---- E-90 round 2 ----

#[tokio::test]
async fn e90r_candidate_update_with_new_relays_needs_consent() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let _confirm = b.deliver_at(&approval, NOW).await?.unwrap();
    let g2b = gens_at(&b, a.pin(), NOW).await.0;
    let now = exp + 10;
    a.store().retries(now).await?; // saved restore
    assert_ne!(
        gens_at(&a, b.pin(), now).await.1,
        g2b,
        "restored to previous peer"
    );
    // B advances its candidate (same generation, next sequence) with other relays.
    let other = vec!["wss://b.org/".to_string()];
    let upd = b
        .store()
        .renew(a.pin(), other.clone(), false, NOW + 1)
        .await?;
    a.deliver_late(&upd, NOW + 1, now).await?;
    let snap = a.store().snapshot(now).await?;
    let binding = snap
        .bindings
        .iter()
        .find(|x| x.remote.identity == b.pin())
        .unwrap();
    assert_eq!(binding.remote.generation, g2b, "stored candidate promoted");
    assert_eq!(
        binding.remote.sequence, 1,
        "exactly the stored candidate bytes"
    );
    assert_eq!(
        binding.remote.relays,
        relays(),
        "new relays not accepted without consent"
    );
    let held = a.store().relay_updates(now).await?;
    assert_eq!(
        held.len(),
        1,
        "relay change held for consent (LOW7: newer proposed kept)"
    );
    assert_eq!(held[0].relays, other);
    Ok(())
}

#[tokio::test]
async fn e90r_candidate_update_with_refused_relays_stays_refused() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let _confirm = b.deliver_at(&approval, NOW).await?.unwrap();
    let now = exp + 10;
    a.store().retries(now).await?;
    let other = vec!["wss://b.org/".to_string()];
    let upd = b
        .store()
        .renew(a.pin(), other.clone(), false, NOW + 1)
        .await?;
    a.deliver_late(&upd, NOW + 1, now).await?;
    assert_eq!(a.store().relay_updates(now).await?.len(), 1);
    a.store().relay_update_decide(b.pin(), false, now).await?;
    assert!(a.store().relay_updates(now).await?.is_empty());
    // The same refused update again: declined pair, not asked again, peer stays candidate.
    a.deliver_late(&upd, NOW + 1, now + 1).await?;
    assert!(
        a.store().relay_updates(now + 1).await?.is_empty(),
        "refused relays not re-asked"
    );
    let snap = a.store().snapshot(now + 1).await?;
    assert_eq!(snap.bindings[0].remote.relays, relays());
    assert_eq!(snap.bindings[0].remote.sequence, 1);
    Ok(())
}

#[tokio::test]
async fn e90r_second_late_approval_b_offline() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let g1b = gens_at(&b, a.pin(), NOW).await.0;
    let (_ap1, exp1) = second_approval(&a, &b, 60, NOW).await?;
    let t2 = exp1 + 5;
    assert!(
        !a.store().retries(t2).await?.is_empty(),
        "first restore saved"
    );
    assert_eq!(gens_at(&a, b.pin(), t2).await.1, g1b);
    let (_ap2, exp2) = second_approval(&a, &b, 60, t2).await?;
    let now = exp2 + 5;
    a.store().retries(now).await?;
    assert_eq!(
        gens_at(&a, b.pin(), now).await.1,
        g1b,
        "restored again after second expiry"
    );
    let mut done = false;
    for round in 0..4 {
        for w in a.store().retries(now + round).await? {
            if let Ok(Some(echo)) = b.deliver_at(&w, now + round).await
                && a.deliver_at(&echo, now + round).await.is_ok()
            {
                done = true;
            }
        }
        if done {
            break;
        }
        a.store().retry_updates_now(now + round, None).await?;
    }
    assert!(done, "repair completed after second late approval");
    assert_eq!(
        gens_at(&a, b.pin(), now + 10).await.0,
        gens_at(&b, a.pin(), now + 10).await.1
    );
    assert_eq!(gens_at(&a, b.pin(), now + 10).await.1, g1b);
    Ok(())
}

#[tokio::test]
async fn e90r_second_late_approval_b_got_first() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (ap1, exp1) = second_approval(&a, &b, 86400, NOW).await?;
    let _c1 = b.deliver_at(&ap1, NOW).await?.unwrap(); // B on gB2, knows our gA2; confirmation lost
    let g2b = gens_at(&b, a.pin(), NOW).await.0;
    let g2b_recv = b.store().snapshot(NOW).await?.bindings[0]
        .local
        .receiving_key;
    let ga2_recv = a.store().snapshot(NOW).await?.bindings[0]
        .local
        .receiving_key;
    let t2 = exp1 + 5;
    a.store().retries(t2).await?;
    let (_ap2, exp2) = second_approval(&a, &b, 86400, t2).await?;
    // B returns after its 24h overlap for gB1 ended; it listens only on gB2
    // and holds our gA2 descriptor, not the gA3 from the second approval.
    let now = exp2 + 5;
    let retries = a.store().retries(now).await?;
    assert!(
        retries
            .iter()
            .any(|w| w.recipient == g2b_recv
                && keys::public_key(&w.signer).is_ok_and(|k| k == ga2_recv)),
        "candidate copy also signed with the entry's own generation (gA2)"
    );
    let mut done = false;
    for round in 0..6 {
        for w in a.store().retries(now + round).await? {
            if let Ok(Some(echo)) = b.deliver_at(&w, now + round).await
                && a.deliver_at(&echo, now + round).await.is_ok()
            {
                done = true;
            }
        }
        if done {
            break;
        }
        a.store().retry_updates_now(now + round, None).await?;
    }
    assert!(
        done,
        "earlier candidate (gB2) completed the pairing via its own generation"
    );
    assert_eq!(
        gens_at(&a, b.pin(), now + 10).await.1,
        g2b,
        "B still on gB2"
    );
    assert_eq!(
        gens_at(&a, b.pin(), now + 10).await.0,
        gens_at(&b, a.pin(), now + 10).await.1
    );
    assert_eq!(gens_at(&b, a.pin(), now + 10).await.0, g2b);
    assert!(
        verify_data(&a, data_at(&b, &a, now + 10).await, now + 10).await,
        "B->A data"
    );
    assert!(
        verify_data(&b, data_at(&a, &b, now + 10).await, now + 10).await,
        "A->B data"
    );
    Ok(())
}

#[tokio::test]
async fn e90r_lost_confirmation_24h_b_returns_after_overlap() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 86400, NOW).await?;
    let _confirm = b.deliver_at(&approval, NOW).await?.unwrap(); // lost
    let b_g2_recv = b.store().snapshot(NOW).await?.bindings[0]
        .local
        .receiving_key;
    let now = exp + 600; // B's 24h overlap for its old key has ended
    let retries = a.store().retries(now).await?;
    assert!(
        retries.iter().any(|w| w.recipient == b_g2_recv),
        "repair also addressed to the candidate key at its relays"
    );
    let mut done = false;
    for w in &retries {
        if let Ok(Some(echo)) = b.deliver_at(w, now).await
            && a.deliver_at(&echo, now + 1).await.is_ok()
        {
            done = true;
        }
    }
    assert!(done, "candidate-addressed repair echo completed it");
    assert!(
        verify_data(&a, data_at(&b, &a, now + 2).await, now + 2).await,
        "B->A"
    );
    assert!(
        verify_data(&b, data_at(&a, &b, now + 2).await, now + 2).await,
        "A->B"
    );
    Ok(())
}

#[tokio::test]
async fn e90r_completion_by_data_alone() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let _confirm = b.deliver_at(&approval, NOW).await?.unwrap(); // confirmation never sent on
    let g2b = gens_at(&b, a.pin(), NOW).await.0;
    let now = exp + 10;
    a.store().retries(now).await?;
    let snap = a.store().snapshot(now).await?;
    assert!(snap.confirming.is_empty(), "nothing confirming");
    assert_ne!(snap.bindings[0].remote.generation, g2b, "restored peer");
    // Data alone, under B's new key, completes the pairing.
    assert!(verify_data(&a, data_at(&b, &a, now).await, now).await);
    assert_eq!(gens_at(&a, b.pin(), now).await.1, g2b, "promoted by data");
    assert!(a.store().snapshot(now).await?.incomplete.is_empty());
    assert!(
        a.store().retries(now).await?.is_empty(),
        "updating ended (ours unchanged since approval)"
    );
    Ok(())
}

#[tokio::test]
async fn e90r_stale_echo_at_old_key_must_not_confirm() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let a_old_local = a.store().snapshot(NOW).await?.bindings[0].local.generation;
    let a_old_recv = a.store().snapshot(NOW).await?.bindings[0]
        .local
        .receiving_key;
    let b_old_recv = a.store().snapshot(NOW).await?.bindings[0]
        .remote
        .receiving_key;
    let b_old_bytes = a.store().snapshot(NOW).await?.bindings[0]
        .remote
        .sign(&b.id, NOW)?;
    let (_approval, exp) = second_approval(&a, &b, 60, NOW).await?; // B offline, never learns new key
    let now = exp + 10;
    a.store().retries(now).await?; // saved restore, seal set, updating
    // B re-sends its unchanged descriptor, addressed to A's OLD receiving key.
    let stale = VerifiedControl {
        author: b_old_recv,
        recipient: a_old_recv,
        body: Body::Update(b_old_bytes),
        created_at: now,
    };
    a.store().receive(stale, false, now).await?;
    a.store().retry_updates_now(now, None).await?;
    assert!(
        !a.store().retries(now).await?.is_empty(),
        "echo at our old key must not confirm while seal is set"
    );
    let _ = a_old_local;
    Ok(())
}

#[tokio::test]
async fn e90r_candidate_completion_keeps_updating_when_ours_changed() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let confirm = b.deliver_at(&approval, NOW).await?.unwrap();
    let g2b = gens_at(&b, a.pin(), NOW).await.0;
    let entry_gen = a.store().snapshot(NOW).await?.bindings[0].local.generation;
    let now = exp + 10;
    a.store().retries(now).await?;
    // Our descriptor rotates (changed) while the candidate exists.
    let _renew = a.store().renew(b.pin(), relays(), true, now).await?;
    let rotated_gen = a.store().snapshot(now).await?.bindings[0].local.generation;
    assert_ne!(rotated_gen, entry_gen);
    a.deliver_late(&confirm, NOW, now).await?;
    assert_eq!(
        gens_at(&a, b.pin(), now).await.1,
        g2b,
        "candidate completed"
    );
    // B (low): changed case seals with the entry generation and clears the retry timer.
    let st = a.store().load()?;
    let c = &st.contacts[&b.pin()];
    assert_eq!(c.seal, Some(entry_gen), "seal set to the entry generation");
    assert_eq!(c.update_retry, None, "retry timer cleared");
    assert!(
        !a.store().retries(now).await?.is_empty(),
        "updating continues with the new descriptor"
    );
    // Both sides settle: the rotated descriptor reaches B and its echo confirms.
    let mut settled = false;
    for round in 0..5 {
        for w in a.store().retries(now + round).await? {
            if let Ok(Some(echo)) = b.deliver_at(&w, now + round).await
                && a.deliver_at(&echo, now + round).await.is_ok()
            {
                settled = true;
            }
        }
        if settled {
            break;
        }
        a.store().retry_updates_now(now + round, None).await?;
    }
    assert!(
        settled,
        "both sides settle after the changed-case completion"
    );
    assert!(a.store().retries(now + 10).await?.is_empty());
    assert!(b.store().retries(now + 10).await?.is_empty());
    assert_eq!(
        gens_at(&a, b.pin(), now + 10).await.0,
        gens_at(&b, a.pin(), now + 10).await.1
    );
    Ok(())
}

#[tokio::test]
async fn e90r_b_outstanding_retry_during_repair() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    // B has its own outstanding (unconfirmed) renewal before the second invite.
    let b_renewal = b.store().renew(a.pin(), relays(), false, NOW).await?;
    let (_approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let now = exp + 10;
    a.store().retries(now).await?;
    assert!(a.store().snapshot(now).await?.incomplete.is_empty());
    // B's outstanding retry reaches A during the repair window.
    if let Ok(Some(echo)) = b.deliver_late(&b_renewal, NOW, now).await {
        a.deliver_at(&echo, now).await?;
    }
    let mut done = false;
    for round in 0..4 {
        for w in a.store().retries(now + round).await? {
            if let Ok(Some(echo)) = b.deliver_at(&w, now + round).await
                && a.deliver_at(&echo, now + round).await.is_ok()
            {
                done = true;
            }
        }
        if done {
            break;
        }
        a.store().retry_updates_now(now + round, None).await?;
    }
    assert!(done);
    assert_eq!(
        gens_at(&a, b.pin(), now + 10).await.0,
        gens_at(&b, a.pin(), now + 10).await.1
    );
    assert_eq!(
        gens_at(&a, b.pin(), now + 10).await.1,
        gens_at(&b, a.pin(), now + 10).await.0
    );
    Ok(())
}

#[tokio::test]
async fn e90r_offer_while_candidate_exists() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let confirm = b.deliver_at(&approval, NOW).await?.unwrap();
    let g2b = gens_at(&b, a.pin(), NOW).await.0;
    let now = exp + 10;
    a.store().retries(now).await?;
    let before = a.store().snapshot(now).await?.bindings[0].remote.generation;
    assert_ne!(before, g2b, "restored peer while candidate exists");
    // B's current descriptor arrives as an automatic offer: live contact, not newer.
    let offer = b.store().descriptor_export(a.pin(), relays(), NOW).await?;
    let decision = a.store().offer_receive(b.pin(), offer, false, now).await?;
    // The offered descriptor is newer than the restored peer, but internet
    // chat is off here: it is held as a pending offer, never imported over
    // the candidate.
    assert_eq!(decision, crate::internet::offers::OfferDecision::Pending);
    assert_eq!(a.store().snapshot(now).await?.pending_offers, vec![b.pin()]);
    // Candidate intact: the late confirmation still completes it.
    a.deliver_late(&confirm, NOW, now).await?;
    assert_eq!(gens_at(&a, b.pin(), now).await.1, g2b);
    Ok(())
}

#[tokio::test]
async fn e90r3_stop_and_block_during_pending_reply() -> Result<()> {
    for block in [false, true] {
        let a = Node::new().await;
        let b = Node::new().await;
        pair_at(&a, &b, NOW).await?;
        let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
        let confirm = b.deliver_at(&approval, NOW).await?.unwrap();
        a.store().revoke_contact(b.pin(), block).await?; // during the Reply, before expiry
        let now = exp + 10;
        let snap = a.store().snapshot(now).await?;
        assert!(snap.bindings.is_empty() && snap.incomplete.is_empty());
        assert!(
            a.store().load()?.contacts[&b.pin()]
                .repair_candidates
                .is_empty()
        );
        assert!(
            a.store().retries(now).await?.is_empty(),
            "nothing restored or retried"
        );
        let _ = a.deliver_late(&confirm, NOW, now).await;
        assert!(a.store().snapshot(now).await?.bindings.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn e90r3_accepted_offer_drops_candidate() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let confirm = b.deliver_at(&approval, NOW).await?.unwrap();
    let now = exp + 10;
    a.store().retries(now).await?; // candidate exists on A
    // B sets up again with fresh keys and offers; internet chat is ready here.
    b.store().revoke_contact(a.pin(), false).await?;
    let offer = b.store().descriptor_export(a.pin(), relays(), NOW).await?;
    let new_b_gen = Descriptor::import(&offer, NOW)?.generation;
    let sa = a.store();
    sa.set_offer_policy(crate::internet::offers::OfferPolicy {
        ready: true,
        advertised: relays(),
        default_allowed: relays(),
        stopped: vec![],
    });
    let decision = sa.offer_receive(b.pin(), offer, false, now).await?;
    assert!(matches!(
        decision,
        crate::internet::offers::OfferDecision::Imported { .. }
    ));
    assert_eq!(
        gens_at(&a, b.pin(), now).await.1,
        new_b_gen,
        "offer accepted"
    );
    // Candidate dropped: B's candidate-era confirmation changes nothing.
    let before = gens_at(&a, b.pin(), now).await;
    let _ = a.deliver_late(&confirm, NOW, now).await;
    assert_eq!(gens_at(&a, b.pin(), now).await, before);
    Ok(())
}

#[tokio::test]
async fn e90r3_refusal_before_promotion() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let _confirm = b.deliver_at(&approval, NOW).await?.unwrap();
    // While the Reply is pending, B advances the candidate with other relays;
    // A holds it for consent and the owner refuses it.
    let other = vec!["wss://b.org/".to_string()];
    let upd = b
        .store()
        .renew(a.pin(), other.clone(), false, NOW + 1)
        .await?;
    a.deliver_at(&upd, NOW + 1).await?;
    assert_eq!(a.store().relay_updates(NOW + 1).await?.len(), 1);
    a.store()
        .relay_update_decide(b.pin(), false, NOW + 1)
        .await?;
    // The Reply expires (restore), then B re-sends the refused update: the
    // stored candidate is promoted exactly, and the refused pair is not re-asked.
    let now = exp + 10;
    a.store().retries(now).await?;
    a.deliver_late(&upd, NOW + 1, now).await?;
    let snap = a.store().snapshot(now).await?;
    assert_eq!(
        snap.bindings[0].remote.relays,
        relays(),
        "promoted candidate relays"
    );
    assert_eq!(
        snap.bindings[0].remote.sequence, 1,
        "exactly the stored candidate"
    );
    assert!(
        a.store().relay_updates(now).await?.is_empty(),
        "refusal before promotion still binds"
    );
    Ok(())
}

#[tokio::test]
async fn e90r3_candidate_expiry_bounds_valid_until() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let g1 = {
        let r = &a.store().snapshot(NOW).await?.bindings[0].remote;
        (r.generation, r.sequence, r.receiving_key, r.capabilities)
    };
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let _confirm = b.deliver_at(&approval, NOW).await?.unwrap();
    let cand_expires = b.store().snapshot(NOW).await?.bindings[0].local.expires;
    let now = exp + 10;
    a.store().retries(now).await?; // saved restore: peer is g1 again, candidate pending
    // Renew the restored peer (g1, sequence 2, signed by B) 20 days later, so
    // its expiry (and our renewed descriptor's) falls AFTER the candidate's.
    let t20 = NOW + 20 * 86400;
    let renewed_peer = Descriptor {
        identity: b.pin(),
        target: a.id.id(),
        mode: 1,
        generation: g1.0,
        sequence: g1.1 + 1,
        receiving_key: g1.2,
        relays: relays(),
        capabilities: g1.3,
        created: t20,
        expires: t20 + 30 * 86400,
    };
    let a_recv = a.store().snapshot(now).await?.bindings[0]
        .local
        .receiving_key;
    let upd = VerifiedControl {
        author: g1.2,
        recipient: a_recv,
        body: Body::Update(renewed_peer.sign(&b.id, t20)?),
        created_at: t20,
    };
    a.store().receive(upd, false, t20).await?;
    // Renew our own descriptor at the same later time.
    a.store().renew(b.pin(), relays(), false, t20).await?;
    let snap = a.store().snapshot(t20 + 86400).await?;
    assert_eq!(
        snap.valid_until, cand_expires,
        "candidate expiry is the binding constraint"
    );
    Ok(())
}

#[tokio::test]
async fn e90r3_ordinary_renewal_unchanged_by_overlap_extras() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    // Two confirmed rotations: overlap accumulates the older generations.
    for t in [NOW + 1, NOW + 2] {
        let upd = a.store().renew(b.pin(), relays(), true, t).await?;
        let ack = b.deliver_at(&upd, t).await?.unwrap();
        a.deliver_at(&ack, t).await?;
    }
    let seal_recv = a.store().snapshot(NOW + 3).await?.bindings[0]
        .local
        .receiving_key;
    let _upd = a.store().renew(b.pin(), relays(), true, NOW + 3).await?;
    let cur_recv = a.store().snapshot(NOW + 3).await?.bindings[0]
        .local
        .receiving_key;
    assert_ne!(seal_recv, cur_recv);
    let retries = a.store().retries(NOW + 3).await?;
    let mut signers: Vec<[u8; 32]> = retries
        .iter()
        .map(|w| keys::public_key(&w.signer).unwrap())
        .collect();
    signers.sort();
    let mut expect = vec![seal_recv, cur_recv];
    expect.sort();
    assert_eq!(
        retries.len(),
        2,
        "ordinary renewal: exactly seal + current copies"
    );
    assert_eq!(
        signers, expect,
        "no extra overlap signing keys on an ordinary renewal"
    );
    Ok(())
}

#[tokio::test]
async fn e90r3_snapshot_exposes_candidate_relays() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    // Second invite where B advertises a candidate-only relay.
    let cand_relays = vec!["wss://cand.example.org/".to_string()];
    let i = a.store().invite_create(relays(), 60, NOW).await?;
    let intro = b
        .store()
        .invite_accept(&i.text, a.pin(), cand_relays.clone(), NOW)
        .await?;
    a.deliver_at(&intro, NOW).await?;
    let id = a.store().requests(NOW).await?[0].id;
    let _approval = a
        .store()
        .request_decide(id, Some(relays()), NOW)
        .await?
        .unwrap();
    let now = i.expires + 10;
    a.store().retries(now).await?; // saved restore; candidate exists
    let snap = a.store().snapshot(now).await?;
    assert_eq!(
        snap.candidate_relays, cand_relays,
        "candidate relays exposed"
    );
    assert_ne!(
        snap.bindings[0].remote.relays, cand_relays,
        "restored peer has the old relays"
    );
    Ok(())
}

#[tokio::test]
async fn e90r4_second_late_approval_after_entry_gen_left_overlap() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (ap1, exp1) = second_approval(&a, &b, 86400, NOW).await?;
    let _c1 = b.deliver_at(&ap1, NOW).await?.unwrap(); // B on gB2, knows gA2
    let g2b = gens_at(&b, a.pin(), NOW).await.0;
    let g2b_recv = b.store().snapshot(NOW).await?.bindings[0]
        .local
        .receiving_key;
    let ga2_recv = a.store().snapshot(NOW).await?.bindings[0]
        .local
        .receiving_key;
    let t2 = exp1 + 5;
    a.store().retries(t2).await?;
    let (_ap2, exp2) = second_approval(&a, &b, 86400, t2).await?;
    a.store().retries(exp2 + 5).await?; // second restore saved
    // B returns more than 9 days after the second approval: gA2 has left
    // overlap on A, but the gB2 candidate is still live (30-day life).
    let now = t2 + 9 * 86400 + 7200;
    let retries = a.store().retries(now).await?;
    assert!(
        retries
            .iter()
            .any(|w| w.recipient == g2b_recv
                && keys::public_key(&w.signer).is_ok_and(|k| k == ga2_recv)),
        "candidate copy signed with the entry generation even out of overlap"
    );
    let mut done = false;
    for round in 0..6 {
        for w in a.store().retries(now + round).await? {
            if let Ok(Some(echo)) = b.deliver_at(&w, now + round).await
                && a.deliver_at(&echo, now + round).await.is_ok()
            {
                done = true;
            }
        }
        if done {
            break;
        }
        a.store().retry_updates_now(now + round, None).await?;
    }
    assert!(done, "link heals after the entry generation left overlap");
    assert_eq!(gens_at(&a, b.pin(), now + 10).await.1, g2b);
    assert!(
        verify_data(&a, data_at(&b, &a, now + 10).await, now + 10).await,
        "B->A data"
    );
    assert!(
        verify_data(&b, data_at(&a, &b, now + 10).await, now + 10).await,
        "A->B data"
    );
    Ok(())
}

#[tokio::test]
async fn e90r4_data_to_entry_key_promotes_before_any_repair_update() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (ap1, exp1) = second_approval(&a, &b, 60, NOW).await?;
    let _c1 = b.deliver_at(&ap1, NOW).await?.unwrap(); // B on gB2, peer = gA2
    let g2b = gens_at(&b, a.pin(), NOW).await.0;
    let t2 = exp1 + 5;
    a.store().retries(t2).await?;
    let (_ap2, exp2) = second_approval(&a, &b, 60, t2).await?;
    let now = exp2 + 5;
    a.store().retries(now).await?; // second restore saved; NO repair update delivered to B
    // B sends data to A's gA2 key (its stored peer descriptor). The route on
    // that entry-generation key promotes gB2 with no Update exchanged.
    assert!(
        verify_data(&a, data_at(&b, &a, now).await, now).await,
        "data to gA2 arrives"
    );
    assert_eq!(
        gens_at(&a, b.pin(), now).await.1,
        g2b,
        "promoted by data alone"
    );
    Ok(())
}

#[tokio::test]
async fn e90r4_candidate_completion_relay_change_same_key() -> Result<()> {
    let a = Node::new().await;
    let b = Node::new().await;
    pair_at(&a, &b, NOW).await?;
    let (approval, exp) = second_approval(&a, &b, 60, NOW).await?;
    let confirm = b.deliver_at(&approval, NOW).await?.unwrap();
    let g2b = gens_at(&b, a.pin(), NOW).await.0;
    let now = exp + 10;
    a.store().retries(now).await?;
    // Relay change with the SAME key (sequence bump) while the candidate exists.
    let new_relays = vec!["wss://a2.org/".to_string()];
    a.store()
        .renew(b.pin(), new_relays.clone(), false, now)
        .await?;
    a.deliver_late(&confirm, NOW, now).await?;
    assert_eq!(
        gens_at(&a, b.pin(), now).await.1,
        g2b,
        "candidate completed"
    );
    let st = a.store().load()?;
    let c = &st.contacts[&b.pin()];
    assert_eq!(
        c.seal, None,
        "same generation: no seal after changed-case completion"
    );
    assert_eq!(c.update_retry, None, "retry timer cleared");
    assert!(
        !a.store().retries(now).await?.is_empty(),
        "updating continues (ours changed)"
    );
    // Settle: B holds the relay change for consent, approves, its ack confirms.
    let mut settled = false;
    for round in 0..6 {
        a.store().retry_updates_now(now + round, None).await?;
        for w in a.store().retries(now + round).await? {
            let _ = b.deliver_at(&w, now + round).await;
        }
        if !b.store().relay_updates(now + round).await?.is_empty() {
            let ack = b
                .store()
                .relay_update_decide(a.pin(), true, now + round)
                .await?
                .unwrap();
            a.deliver_at(&ack, now + round).await?;
            settled = true;
            break;
        }
    }
    assert!(
        settled,
        "both sides settle after the relay-change completion"
    );
    assert!(a.store().retries(now + 10).await?.is_empty());
    assert_eq!(
        b.store().snapshot(now + 10).await?.bindings[0]
            .remote
            .relays,
        new_relays
    );
    Ok(())
}
