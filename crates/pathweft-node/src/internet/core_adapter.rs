//! Wires `pathweft-core::internet` cryptography, carriers and endpoint checks
//! into `pathweft-node::internet` session traits.

use super::{
    bindings::Snapshot,
    journal::VerifiedWork,
    relay_session::{EventVerifier, NostrSigner, parse},
    transport_store::{Key, TransportStore},
};
use anyhow::{Result, anyhow, ensure};
use pathweft_core::{
    Identity, Payload, PublicKey,
    internet::{carrier, keys, nip59, records::Body},
};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};
use zeroize::Zeroizing;

/// Signs NIP-42 AUTH (`kind: 22242`) challenges with a single approved
/// secp256k1 transport key matching the session's scoped identity.
pub struct CoreAuthSigner {
    secret: Zeroizing<[u8; 32]>,
    pubkey: [u8; 32],
}

impl CoreAuthSigner {
    pub fn new(secret: Zeroizing<[u8; 32]>) -> Result<Self> {
        let pubkey = keys::public_key(&secret).map_err(|_| anyhow!("invalid transport key"))?;
        Ok(Self { secret, pubkey })
    }
}

impl NostrSigner for CoreAuthSigner {
    fn pubkey(&self) -> [u8; 32] {
        self.pubkey
    }

    async fn sign(&self, unsigned: Value) -> Result<Value> {
        ensure!(unsigned["kind"].as_u64() == Some(22242), "auth kind");
        ensure!(unsigned["content"].as_str() == Some(""), "auth content");
        let created_at = unsigned["created_at"]
            .as_u64()
            .ok_or_else(|| anyhow!("auth time"))?;
        let tags = unsigned["tags"]
            .as_array()
            .ok_or_else(|| anyhow!("auth tags"))?;
        ensure!(tags.len() == 2, "auth tag count");
        let tag_pair = |idx: usize, key: &str| -> Result<&str> {
            let pair = tags[idx].as_array().ok_or_else(|| anyhow!("auth tag"))?;
            ensure!(
                pair.len() == 2 && pair[0].as_str() == Some(key),
                "auth tag name"
            );
            pair[1].as_str().ok_or_else(|| anyhow!("auth tag value"))
        };
        let relay = tag_pair(0, "relay")?;
        let challenge = tag_pair(1, "challenge")?;
        let signed = nip59::sign_auth(&self.secret, relay, challenge, created_at)
            .map_err(|_| anyhow!("sign auth"))?;
        parse(signed.as_bytes())
    }
}

/// Authorized peer route binding a local receiving key to one pinned sender.
pub struct PeerRoute {
    pub receiving_secret: Zeroizing<[u8; 32]>,
    pub sender_transport_key: [u8; 32],
    pub sender_public_key: PublicKey,
}

/// Only constructed after authenticating a gift wrap on the correct inbox.
pub struct VerifiedControl {
    pub(super) recipient: Key,
    pub(super) author: Key,
    pub(super) body: Body,
    /// Authenticated rumor time (the sender's clock).
    pub(super) created_at: u64,
}
impl VerifiedControl {
    pub fn body(&self) -> &Body {
        &self.body
    }
}
struct Live {
    store: TransportStore,
    controls: tokio::sync::mpsc::Sender<VerifiedControl>,
    cache: std::sync::Mutex<Option<Arc<Snapshot>>>,
    /// In-memory budget of control attempts per invitation or pending inbox
    /// (spec: five per minute before expensive processing). Never persisted,
    /// so hostile attempts cost no disk writes and bump no store revision.
    attempts: std::sync::Mutex<BTreeMap<[u8; 32], Vec<u64>>>,
}
impl Live {
    fn admit(&self, inbox: [u8; 32], now: u64) -> bool {
        let mut all = self.attempts.lock().unwrap();
        all.retain(|_, t| t.iter().any(|t| now.saturating_sub(*t) < 60));
        if all.len() >= 64 && !all.contains_key(&inbox) {
            return false;
        }
        let t = all.entry(inbox).or_default();
        t.retain(|t| now.saturating_sub(*t) < 60);
        if t.len() >= 5 {
            return false;
        }
        t.push(now);
        true
    }
}
impl Live {
    async fn routes(&self, now: u64) -> Result<Arc<Snapshot>> {
        if let Some(routes) = self.cache.lock().unwrap().as_ref()
            && routes.revision == self.store.revision()
            && routes.valid_until > now
        {
            return Ok(routes.clone());
        }
        let routes = Arc::new(self.store.snapshot(now).await?);
        *self.cache.lock().unwrap() = Some(routes.clone());
        Ok(routes)
    }
}
/// Strictly verifies incoming `kind: 1059` gift wraps, opens the inner
/// `kind: 7997` `pw1.` carrier, enforces endpoint-only ingress, authenticates
/// the Pathweft envelope (and any nested `Payload::Redelivery` packet) against
/// the pinned `sender_public_key` via `Identity::open`, and enforces the Phase 2
/// endpoint payload allowlist before returning `VerifiedWork`. (Double Ratchet
/// decryption of `Payload::Secure` and endpoint session/inbox commits stay in
/// the Phase 2 endpoint dispatcher.)
pub struct CoreEventVerifier {
    local_identity: Arc<Identity>,
    live: Option<Live>,
    routes: BTreeMap<[u8; 32], PeerRoute>,
    pub(super) internet_groups: bool,
}

impl CoreEventVerifier {
    pub fn new(local_identity: Arc<Identity>) -> Self {
        Self {
            local_identity,
            live: None,
            routes: BTreeMap::new(),
            internet_groups: false,
        }
    }

    /// Bounded channel is exclusively for TransportStore::receive.
    pub fn live(
        store: TransportStore,
        controls: tokio::sync::mpsc::Sender<VerifiedControl>,
    ) -> Self {
        let mut v = Self::new(store.id.clone());
        v.internet_groups = store.internet_groups;
        v.live = Some(Live {
            store,
            controls,
            cache: Default::default(),
            attempts: Default::default(),
        });
        v
    }
    pub fn add_route(&mut self, route: PeerRoute) -> Result<[u8; 32]> {
        let receiving_pubkey = keys::public_key(&route.receiving_secret)
            .map_err(|_| anyhow!("invalid receiving key"))?;
        self.routes.insert(receiving_pubkey, route);
        Ok(receiving_pubkey)
    }
}

fn single_p_tag(event: &Value) -> Option<[u8; 32]> {
    let tags = event["tags"].as_array()?;
    if tags.len() != 1 {
        return None;
    }
    let tag = tags[0].as_array()?;
    if tag.len() != 2 || tag[0].as_str() != Some("p") {
        return None;
    }
    let hex_str = tag[1].as_str()?;
    if hex_str.len() != 64 || hex_str.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let mut key = [0_u8; 32];
    hex::decode_to_slice(hex_str, &mut key).ok()?;
    Some(key)
}

impl EventVerifier for CoreEventVerifier {
    async fn verify(&self, event: Value, now: u64) -> Result<Option<VerifiedWork>> {
        let Some(p_tag) = single_p_tag(&event) else {
            return Ok(None);
        };
        let snapshot = match &self.live {
            Some(l) => Some(l.routes(now).await?),
            None => None,
        };
        let route = match &snapshot {
            Some(s) => s
                .index
                .get(&p_tag)
                .and_then(|idx| idx.first())
                .map(|idx| &s.peers[*idx]),
            None => self.routes.get(&p_tag),
        };
        // E-90: after a restore two peer routes share our receiving key (the
        // restored peer and the repair candidate); the bound route is the one
        // whose sender key actually signed this wrap (chosen below).
        let invite = snapshot
            .as_ref()
            .and_then(|s| s.invitations.iter().find(|r| r.key == p_tag));
        let pending = snapshot
            .as_ref()
            .and_then(|s| s.pending.iter().find(|r| r.key == p_tag));
        let Some(secret) = route
            .map(|r| &r.receiving_secret)
            .or_else(|| invite.or(pending).map(|r| &r.secret))
        else {
            return Ok(None);
        };
        if let Some(l) = &self.live
            && route.is_none()
            && (invite.is_some() || pending.is_some())
            && !l.admit(p_tag, now)
        {
            return Ok(None);
        }
        let raw = serde_json::to_string(&event)?;
        let Ok(opened) = nip59::unwrap(secret, &raw, now) else {
            return Ok(None);
        };
        let bound = match &snapshot {
            Some(s) => s.index.get(&p_tag).and_then(|idxs| {
                idxs.iter()
                    .map(|i| &s.peers[*i])
                    .find(|r| r.sender_transport_key == opened.author)
            }),
            None => route.filter(|r| r.sender_transport_key == opened.author),
        };
        let carrier_bytes = match opened.body {
            Body::Data(bytes) if bound.is_some() => bytes,
            body => {
                let allowed = match &body {
                    Body::Introduction(_) => invite.is_some(),
                    // A duplicate approval after activation arrives on the bound pair route.
                    Body::Approval(_) => pending.is_some() || bound.is_some(),
                    Body::Update(_) => bound.is_some(),
                    _ => false,
                };
                if allowed && let Some(l) = &self.live {
                    // A full queue drops the control. Senders retry durably, and
                    // an error here would tear down the relay session.
                    let _ = l.controls.try_send(VerifiedControl {
                        recipient: p_tag,
                        author: opened.author,
                        body,
                        created_at: opened.created_at,
                    });
                }
                return Ok(None);
            }
        };
        let route = bound.unwrap();
        let Ok(envelope) = carrier::decode_carrier(&carrier_bytes) else {
            return Ok(None);
        };
        // Strictly reject transit/forwarding regardless of remaining_hops.
        if envelope.source != route.sender_public_key.node_id()
            || envelope.destination != self.local_identity.id()
        {
            return Ok(None);
        }
        // Authenticate the outer envelope against the pinned sender key before
        // returning VerifiedWork so unauthenticated packets never enter dedup.
        let Ok(payload) = self.local_identity.open(route.sender_public_key, &envelope) else {
            return Ok(None);
        };
        let message_id = match payload {
            Payload::GroupMsg(_)
            | Payload::GroupMsgReceipt(_)
            | Payload::GroupMsgReceiptRequest(_)
            | Payload::GroupEvents { .. }
            | Payload::GroupHave { .. }
            | Payload::GroupInvitation(_)
                if self.internet_groups =>
            {
                envelope.id
            }
            Payload::Text { .. }
            | Payload::Receipt { .. }
            | Payload::ReceiptRequest { .. }
            | Payload::Hello { .. }
            | Payload::Secure { .. }
            | Payload::SessionReset { .. } => envelope.id,
            // Delivery check (D-94): the first messages may leave before a session exists. No
            // other app channel crosses the internet.
            Payload::AppText { ref channel, .. }
                if crate::node::check::is_check_channel(channel) =>
            {
                envelope.id
            }
            Payload::Redelivery { packet } => {
                if packet.source != envelope.source
                    || packet.destination != envelope.destination
                    || packet.id == envelope.id
                {
                    return Ok(None);
                }
                let Ok(inner) = self.local_identity.open(route.sender_public_key, &packet) else {
                    return Ok(None);
                };
                if !self.internet_groups
                    && matches!(
                        inner,
                        Payload::GroupMsg(_)
                            | Payload::GroupEvents { .. }
                            | Payload::GroupHave { .. }
                    )
                {
                    return Ok(None);
                }
                let check_text = matches!(&inner, Payload::AppText { channel, .. }
                    if crate::node::check::is_check_channel(channel));
                if !check_text
                    && !matches!(
                        inner,
                        Payload::Text { .. }
                            | Payload::GroupMsg(_)
                            | Payload::GroupEvents { .. }
                            | Payload::GroupHave { .. }
                            | Payload::Hello { .. }
                            | Payload::Secure { .. }
                            | Payload::SessionReset { .. }
                    )
                {
                    return Ok(None);
                }
                packet.id
            }
            _ => return Ok(None),
        };
        if let (Some(l), Some(snapshot)) = (&self.live, &snapshot) {
            // Bookkeeping writes also move the revision. Only reject when this
            // exact binding is gone, never tear down the session over it.
            let fresh = if snapshot.revision == l.store.revision() {
                snapshot.clone()
            } else {
                let Ok(fresh) = l.routes(now).await else {
                    return Ok(None);
                };
                fresh
            };
            let still = fresh.index.get(&p_tag).is_some_and(|idxs| {
                idxs.iter().any(|i| {
                    let r = &fresh.peers[*i];
                    r.sender_transport_key == opened.author
                        && r.sender_public_key == route.sender_public_key
                })
            });
            if !still {
                return Ok(None);
            }
            // HIGH3a: the envelope is verified against the pin above and the
            // route is still current. If it arrived on a repair-candidate
            // route (sender key differs from the current peer descriptor),
            // promote the stored candidate and complete the pairing -- also
            // when nothing is confirming.
            let candidate_route = fresh
                .bindings
                .iter()
                .find(|b| b.remote.identity == route.sender_public_key)
                .is_some_and(|b| b.remote.receiving_key != opened.author);
            if candidate_route {
                let _ = l
                    .store
                    .promote_repair_candidate(route.sender_public_key, opened.author, now)
                    .await;
            }
            if fresh.confirming.contains(&route.sender_public_key) {
                let _ = l
                    .store
                    .confirmed(route.sender_public_key, p_tag, opened.author, now)
                    .await;
            }
        }
        let (packet_id, content_hash) = carrier::carrier_packet_id(&envelope);
        let replay = serde_json::to_string(&envelope)?;
        Ok(Some(VerifiedWork {
            outer: opened.id,
            sender: opened.author,
            packet: *packet_id.as_bytes(),
            hash: content_hash,
            source: *envelope.source.as_bytes(),
            message: *message_id.as_bytes(),
            replay,
        }))
    }
}
