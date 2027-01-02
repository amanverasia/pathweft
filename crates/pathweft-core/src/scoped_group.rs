use crate::link::LinkBinding;
use crate::{Error, FORMAT, Identity, Inner, MAX_PLAINTEXT_BYTES, NodeId, Payload, PublicKey};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

const DOMAIN: &[u8] = b"pathweft/group-scoped";
const LINK_DOMAIN: &[u8] = b"pathweft/group-scoped-link";
const MAX_BODY_BYTES: usize = MAX_PLAINTEXT_BYTES / 4 * 3;

/// The signing discriminator is explicit. The JSON spelling is used only for wire parsing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
#[serde(rename_all = "snake_case")]
pub enum ScopedGroupKind {
    Capability = 0,
    Hello = 1,
    Secure = 2,
    Reset = 3,
    Events = 4,
    Have = 5,
    Receipt = 6,
    ReceiptRequest = 7,
    /// The content-free support signal for group messages (E-7 group messages, step 3b): a probe
    /// or its answer, plain and signed, never inside the ratchet. A build that predates it cannot
    /// parse this kind at all and drops the packet before it changes any state.
    MessageCapability = 8,
}

/// Signed content inside a normal sealed envelope. A signature is required for every kind,
/// including a capability. Callers must open the outer box and check the direct link first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedGroup {
    version: u8,
    #[serde(with = "crate::secure::group_id")]
    group_id: NodeId,
    packet_kind: ScopedGroupKind,
    body: String,
    signature: String,
}

impl ScopedGroup {
    pub fn sign(
        sender: &Identity,
        recipient: PublicKey,
        group: NodeId,
        kind: ScopedGroupKind,
        body: &[u8],
    ) -> Result<Self, Error> {
        Self::sign_with_binding(sender, recipient, group, kind, body, None)
    }

    /// Sign a packet for exactly this completed Protected Link. Only a capability needs this: it
    /// proves who is on the connection. Later packets of the same link are accepted because of it.
    pub fn sign_on_link(
        sender: &Identity,
        recipient: PublicKey,
        group: NodeId,
        kind: ScopedGroupKind,
        body: &[u8],
        link: &LinkBinding,
    ) -> Result<Self, Error> {
        Self::sign_with_binding(sender, recipient, group, kind, body, Some(link))
    }

    fn sign_with_binding(
        sender: &Identity,
        recipient: PublicKey,
        group: NodeId,
        kind: ScopedGroupKind,
        body: &[u8],
        link: Option<&LinkBinding>,
    ) -> Result<Self, Error> {
        check_body(kind, body)?;
        let (domain, message) = signed_bytes(
            FORMAT,
            group,
            sender.id(),
            recipient.node_id(),
            kind,
            body,
            link,
        );
        let signature = sender.sign(domain, &message)?;
        Ok(Self {
            version: FORMAT,
            group_id: group,
            packet_kind: kind,
            body: URL_SAFE_NO_PAD.encode(body),
            signature: URL_SAFE_NO_PAD.encode(signature),
        })
    }

    pub fn group(&self) -> NodeId {
        self.group_id
    }

    pub fn kind(&self) -> ScopedGroupKind {
        self.packet_kind
    }

    /// Verify using the checked sender identity and the recipient's exact node ID.
    pub fn verify(&self, sender: PublicKey, recipient: NodeId) -> Result<Vec<u8>, Error> {
        self.verify_with_binding(sender, recipient, None)
    }

    fn verify_with_binding(
        &self,
        sender: PublicKey,
        recipient: NodeId,
        link: Option<&LinkBinding>,
    ) -> Result<Vec<u8>, Error> {
        let (body, signature) = self.decode()?;
        let (domain, message) = signed_bytes(
            self.version,
            self.group_id,
            sender.node_id(),
            recipient,
            self.packet_kind,
            &body,
            link,
        );
        if !sender.verify(domain, &message, &signature) {
            return Err(Error::Crypto);
        }
        if self.version != FORMAT {
            return Err(Error::FormatMismatch(self.version));
        }
        Ok(body)
    }

    /// Decode a verified body. Empty capability packets return no payload. Every other packet
    /// must match its signed kind, and any group ID in its body must match its signed group.
    pub fn verify_payload(
        &self,
        sender: PublicKey,
        recipient: NodeId,
    ) -> Result<Option<Payload>, Error> {
        let body = self.verify(sender, recipient)?;
        self.decode_payload(&body)
    }

    /// Verify the exact peer and this connection, with no fallback to an unbound signature.
    pub fn verify_payload_on_link(
        &self,
        sender: PublicKey,
        recipient: NodeId,
        link: &LinkBinding,
    ) -> Result<Option<Payload>, Error> {
        let body = self.verify_with_binding(sender, recipient, Some(link))?;
        self.decode_payload(&body)
    }

    fn decode_payload(&self, body: &[u8]) -> Result<Option<Payload>, Error> {
        if self.packet_kind == ScopedGroupKind::Capability {
            return Ok(None);
        }
        let payload: Payload = serde_json::from_slice(body)?;
        let matches_scope = match (self.packet_kind, &payload) {
            (ScopedGroupKind::Events, Payload::GroupEvents { group_id, .. })
            | (ScopedGroupKind::Have, Payload::GroupHave { group_id, .. }) => {
                *group_id == self.group_id
            }
            (ScopedGroupKind::Hello, Payload::Hello { .. })
            | (ScopedGroupKind::Reset, Payload::SessionReset { .. })
            | (ScopedGroupKind::Secure, Payload::Secure { .. })
            | (ScopedGroupKind::Receipt, Payload::Receipt { .. })
            | (ScopedGroupKind::ReceiptRequest, Payload::ReceiptRequest { .. })
            | (ScopedGroupKind::MessageCapability, Payload::GroupMsgCapability(_)) => true,
            _ => false,
        };
        if !matches_scope {
            return Err(Error::InvalidEnvelope(
                "payload does not match signed group or kind",
            ));
        }
        payload.validate()?;
        Ok(Some(payload))
    }

    /// Check plaintext returned from a ratchet in this scope before committing its new state.
    ///
    /// The three group-message inner types (a copy, a receipt and a receipt query) are admitted
    /// only when their group is the wrapper's signed group, and only here: every other scoped
    /// kind refuses them. A copy is parsed but not yet judged: its signed item is checked at
    /// intake, where a malformed one is charged to its sender (the same order as the contact
    /// path).
    pub fn verify_inner(&self, plaintext: &[u8]) -> Result<Inner, Error> {
        if self.packet_kind != ScopedGroupKind::Secure {
            return Err(Error::InvalidEnvelope("not a scoped ratchet packet"));
        }
        let inner = Inner::from_authenticated_bytes(plaintext)?;
        match &inner {
            Inner::GroupEvents { group_id, .. } | Inner::GroupHave { group_id, .. }
                if *group_id == self.group_id =>
            {
                inner.validate()?;
            }
            Inner::GroupMsg(copy) if copy.group_id == self.group_id => {}
            Inner::GroupMsgReceipt(receipt) | Inner::GroupMsgReceiptRequest(receipt)
                if receipt.group_id == self.group_id => {}
            Inner::GroupMsgHave(have) if have.group_id() == self.group_id => {}
            Inner::GroupMsgWant(want) if want.group_id == self.group_id => {}
            Inner::GroupMsgSync(sync) if sync.group_id == self.group_id => {}
            // A group item's offer names this group. A want names only its transfer: the node
            // takes it only for a row of this group sent to this member.
            Inner::ItemOffer {
                group_id: Some(group_id),
                ..
            } if *group_id == self.group_id => {}
            Inner::ItemWant { .. } => {}
            Inner::Receipt { .. } | Inner::ReceiptRequest { .. } | Inner::SessionAck {} => {}
            _ => {
                return Err(Error::InvalidEnvelope(
                    "inner payload is outside the group scope",
                ));
            }
        }
        Ok(inner)
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        self.decode().map(|_| ())
    }

    fn decode(&self) -> Result<(Vec<u8>, [u8; 64]), Error> {
        if self.version == 0 {
            return Err(Error::InvalidEnvelope("unsupported scoped group version"));
        }
        if self.body.len() > MAX_PLAINTEXT_BYTES || self.signature.len() != 86 {
            return Err(Error::InvalidEnvelope("invalid scoped group field length"));
        }
        let body = URL_SAFE_NO_PAD
            .decode(&self.body)
            .map_err(|_| Error::InvalidEnvelope("invalid scoped group body"))?;
        check_body(self.packet_kind, &body)?;
        let mut signature = [0; 64];
        let count = URL_SAFE_NO_PAD
            .decode_slice(&self.signature, &mut signature)
            .map_err(|_| Error::InvalidEnvelope("invalid scoped group signature"))?;
        if count != signature.len() {
            return Err(Error::InvalidEnvelope("invalid scoped group signature"));
        }
        Ok((body, signature))
    }
}

fn check_body(kind: ScopedGroupKind, body: &[u8]) -> Result<(), Error> {
    if body.len() > MAX_BODY_BYTES || (kind == ScopedGroupKind::Capability) != body.is_empty() {
        return Err(Error::InvalidEnvelope("invalid scoped group body length"));
    }
    Ok(())
}

fn signed_bytes(
    version: u8,
    group: NodeId,
    sender: NodeId,
    recipient: NodeId,
    kind: ScopedGroupKind,
    body: &[u8],
    link: Option<&LinkBinding>,
) -> (&'static [u8], Vec<u8>) {
    let mut message = Vec::with_capacity(102 + link.map_or(0, |_| 32) + body.len());
    message.push(version);
    message.extend_from_slice(group.as_bytes());
    message.extend_from_slice(sender.as_bytes());
    message.extend_from_slice(recipient.as_bytes());
    message.push(kind as u8);
    message.extend_from_slice(&(body.len() as u32).to_be_bytes());
    message.extend_from_slice(body);
    let domain = if let Some(link) = link {
        message.extend_from_slice(link.as_bytes());
        LINK_DOMAIN
    } else {
        DOMAIN
    };
    (domain, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Payload;

    #[test]
    fn scoped_signature_checks_group_kind_exact_body_and_recipient() {
        let sender = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        let group = NodeId([1; 32]);
        let body = br#"{ "body": true }"#;
        let signed = ScopedGroup::sign(
            &sender,
            recipient.public_key(),
            group,
            ScopedGroupKind::Events,
            body,
        )
        .unwrap();
        assert_eq!(
            signed.verify(sender.public_key(), recipient.id()).unwrap(),
            body
        );
        assert!(signed.verify(sender.public_key(), sender.id()).is_err());
        for altered in [
            ScopedGroup {
                group_id: NodeId([2; 32]),
                ..signed.clone()
            },
            ScopedGroup {
                packet_kind: ScopedGroupKind::Have,
                ..signed.clone()
            },
            ScopedGroup {
                body: URL_SAFE_NO_PAD.encode(br#"{"body":true}"#),
                ..signed.clone()
            },
            ScopedGroup {
                version: FORMAT + 1,
                ..signed.clone()
            },
        ] {
            assert!(altered.verify(sender.public_key(), recipient.id()).is_err());
        }
        let envelope = sender
            .seal(recipient.public_key(), Payload::ScopedGroup(signed.clone()))
            .unwrap();
        assert_eq!(
            recipient.open(sender.public_key(), &envelope).unwrap(),
            Payload::ScopedGroup(signed)
        );
    }

    fn message_inners(group: NodeId) -> Vec<Inner> {
        use crate::group::GroupMessage;
        use crate::{GroupMessageCopy, GroupMessageReceipt};
        let author = Identity::generate().unwrap();
        let item = GroupMessage::sign(
            &author,
            *group.as_bytes(),
            1,
            &[],
            &[[1; 8]],
            [1; 16],
            "hello",
        )
        .unwrap();
        let id = uuid::Uuid::new_v4();
        let receipt = GroupMessageReceipt {
            group_id: group,
            message_id: id,
        };
        vec![
            Inner::GroupMsg(GroupMessageCopy::new(id, group, item.wire()).unwrap()),
            Inner::GroupMsgReceipt(receipt),
            Inner::GroupMsgReceiptRequest(receipt),
        ]
    }

    fn secure_wrapper(group: NodeId) -> ScopedGroup {
        let sender = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        ScopedGroup::sign(
            &sender,
            recipient.public_key(),
            group,
            ScopedGroupKind::Secure,
            b"{}",
        )
        .unwrap()
    }

    #[test]
    fn the_three_message_inner_types_pass_only_for_the_wrappers_own_group() {
        let group = NodeId([5; 32]);
        let wrapper = secure_wrapper(group);
        for inner in message_inners(group) {
            let bytes = inner.to_bytes().unwrap();
            assert_eq!(wrapper.verify_inner(&bytes).unwrap(), inner);
        }
        // The same three, for a different group: refused whatever the wrapper's group is.
        let other = NodeId([6; 32]);
        for inner in message_inners(other) {
            let bytes = inner.to_bytes().unwrap();
            assert!(wrapper.verify_inner(&bytes).is_err(), "{inner:?}");
        }
        // A wrapper of the other group refuses the first set.
        let wrapper_other = secure_wrapper(other);
        for inner in message_inners(group) {
            let bytes = inner.to_bytes().unwrap();
            assert!(wrapper_other.verify_inner(&bytes).is_err(), "{inner:?}");
        }
    }

    /// A group-only session carries an offer only for its own group, never a
    /// personal one; a want names a transfer only.
    #[test]
    fn item_offers_pass_only_for_the_wrappers_own_group() {
        let group = NodeId([5; 32]);
        let other = NodeId([6; 32]);
        let wrapper = secure_wrapper(group);
        let offer = |group_id| Inner::ItemOffer {
            item_id: uuid::Uuid::new_v4(),
            item_kind: crate::ItemKind::Photo,
            group_id,
            total_len: 2_000,
            piece_size: crate::ITEM_PIECE_BYTES as u32,
            piece_count: 1,
            hash: [1; 32],
            expiry_ms: 1_800_000_000_000,
            sent_at_ms: 0,
            key: [2; 32],
            photo: Some(crate::PhotoMeta {
                thumbnail_len: 100,
                width: 2,
                height: 2,
                caption: None,
            }),
            voice: None,
            duration_ms: None,
            codec: None,
            page: None,
            store: None,
        };
        let verify = |inner: &Inner| wrapper.verify_inner(&inner.to_bytes().unwrap());
        assert!(verify(&offer(Some(group))).is_ok());
        assert!(verify(&offer(Some(other))).is_err());
        assert!(verify(&offer(None)).is_err());
        let want = Inner::ItemWant {
            item_id: uuid::Uuid::new_v4(),
            status: crate::ItemWantStatus::Done,
            ranges: Vec::new(),
            reason: None,
        };
        assert!(verify(&want).is_ok());
    }

    #[test]
    fn every_scoped_kind_but_secure_refuses_the_message_family() {
        let sender = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        let group = NodeId([5; 32]);
        for kind in [
            ScopedGroupKind::Capability,
            ScopedGroupKind::Hello,
            ScopedGroupKind::Reset,
            ScopedGroupKind::Events,
            ScopedGroupKind::Have,
            ScopedGroupKind::Receipt,
            ScopedGroupKind::ReceiptRequest,
            ScopedGroupKind::MessageCapability,
        ] {
            // The inner check names the Secure kind only.
            let wrapper = ScopedGroup::sign(
                &sender,
                recipient.public_key(),
                group,
                kind,
                if kind == ScopedGroupKind::Capability {
                    b""
                } else {
                    b"{}"
                },
            )
            .unwrap();
            for inner in message_inners(group) {
                assert!(
                    wrapper.verify_inner(&inner.to_bytes().unwrap()).is_err(),
                    "{kind:?} admitted {inner:?}"
                );
            }
            // As a plain body, a message payload matches no kind but a group copy would need a
            // Secure wrapper around ciphertext, never the bare payload.
            for inner in message_inners(group) {
                let (_, payload) = match inner {
                    Inner::GroupMsg(copy) => (copy.id, Payload::GroupMsg(copy)),
                    Inner::GroupMsgReceipt(receipt) => {
                        (receipt.message_id, Payload::GroupMsgReceipt(receipt))
                    }
                    Inner::GroupMsgReceiptRequest(receipt) => {
                        (receipt.message_id, Payload::GroupMsgReceiptRequest(receipt))
                    }
                    _ => unreachable!(),
                };
                if kind == ScopedGroupKind::Capability {
                    continue;
                }
                let body = serde_json::to_vec(&payload).unwrap();
                let signed =
                    ScopedGroup::sign(&sender, recipient.public_key(), group, kind, &body).unwrap();
                assert!(
                    signed
                        .verify_payload(sender.public_key(), recipient.id())
                        .is_err(),
                    "{kind:?} carried {payload:?} in the clear"
                );
            }
        }
        // `Secure` itself refuses a bare message payload in the clear as well.
        let copy = message_inners(group).remove(0);
        let Inner::GroupMsg(copy) = copy else {
            unreachable!()
        };
        let body = serde_json::to_vec(&Payload::GroupMsg(copy)).unwrap();
        let signed = ScopedGroup::sign(
            &sender,
            recipient.public_key(),
            group,
            ScopedGroupKind::Secure,
            &body,
        )
        .unwrap();
        assert!(
            signed
                .verify_payload(sender.public_key(), recipient.id())
                .is_err()
        );
    }

    #[test]
    fn the_message_capability_kind_carries_only_a_capability_payload() {
        let sender = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        let group = NodeId([5; 32]);
        let capability = Payload::GroupMsgCapability(crate::GroupMessageCapability {
            challenge: uuid::Uuid::new_v4(),
            response: false,
        });
        let sign = |kind, payload: &Payload| {
            ScopedGroup::sign(
                &sender,
                recipient.public_key(),
                group,
                kind,
                &serde_json::to_vec(payload).unwrap(),
            )
            .unwrap()
        };
        let signed = sign(ScopedGroupKind::MessageCapability, &capability);
        assert_eq!(
            signed
                .verify_payload(sender.public_key(), recipient.id())
                .unwrap(),
            Some(capability.clone())
        );
        // The same bytes under any other kind are refused, and so is a different payload under
        // this kind.
        for kind in [
            ScopedGroupKind::Hello,
            ScopedGroupKind::Reset,
            ScopedGroupKind::Secure,
            ScopedGroupKind::Events,
            ScopedGroupKind::Have,
            ScopedGroupKind::Receipt,
            ScopedGroupKind::ReceiptRequest,
        ] {
            assert!(
                sign(kind, &capability)
                    .verify_payload(sender.public_key(), recipient.id())
                    .is_err(),
                "{kind:?}"
            );
        }
        let receipt = Payload::Receipt {
            message_id: uuid::Uuid::new_v4(),
        };
        assert!(
            sign(ScopedGroupKind::MessageCapability, &receipt)
                .verify_payload(sender.public_key(), recipient.id())
                .is_err()
        );
        // An empty body is a link proof, never this kind.
        assert!(
            ScopedGroup::sign(
                &sender,
                recipient.public_key(),
                group,
                ScopedGroupKind::MessageCapability,
                b""
            )
            .is_err()
        );
        // The signed discriminator is part of the signature: a Receipt body relabelled as this
        // kind does not verify.
        let relabelled = ScopedGroup {
            packet_kind: ScopedGroupKind::MessageCapability,
            ..sign(ScopedGroupKind::Receipt, &receipt)
        };
        assert!(
            relabelled
                .verify(sender.public_key(), recipient.id())
                .is_err()
        );
    }

    #[test]
    fn the_existing_inner_kinds_are_unchanged() {
        let group = NodeId([5; 32]);
        let other = NodeId([6; 32]);
        let wrapper = secure_wrapper(group);
        let id = uuid::Uuid::new_v4();
        for inner in [
            Inner::Receipt { message_id: id },
            Inner::ReceiptRequest { message_id: id },
            Inner::SessionAck {},
            Inner::GroupHave {
                group_id: group,
                tips: vec![],
                count: 0,
                digest: [0; 32],
                version_hint: 1,
                after: [0; 32],
            },
        ] {
            assert_eq!(
                wrapper.verify_inner(&inner.to_bytes().unwrap()).unwrap(),
                inner
            );
        }
        let have_other = Inner::GroupHave {
            group_id: other,
            tips: vec![],
            count: 0,
            digest: [0; 32],
            version_hint: 1,
            after: [0; 32],
        };
        assert!(
            wrapper
                .verify_inner(&have_other.to_bytes().unwrap())
                .is_err()
        );
        for outside in [
            Inner::Text {
                sent_at_ms: 0,
                id,
                text: "personal".into(),
                reply: None,
            },
            Inner::AppText {
                sent_at_ms: 0,
                id,
                channel: "test.app".parse().unwrap(),
                text: "app".into(),
            },
        ] {
            assert!(wrapper.verify_inner(&outside.to_bytes().unwrap()).is_err());
        }
        // A malformed copy is parsed but not judged here: its sender is charged at intake.
        let malformed = serde_json::to_vec(&serde_json::json!({"version": FORMAT,
            "kind":"group_msg","id":"6f1b7b9e-6e0e-4f3e-9d0a-3a3c1e1c9f11","group_id":"0505050505050505050505050505050505050505050505050505050505050505","wire":"AAAA"})).unwrap();
        assert!(matches!(
            wrapper.verify_inner(&malformed).unwrap(),
            Inner::GroupMsg(_)
        ));
        // Anything that does not parse at all is refused.
        assert!(wrapper.verify_inner(b"not json").is_err());
    }

    #[test]
    fn scoped_signature_requires_both_halves_of_the_exact_identity() {
        let first = Identity::generate().unwrap();
        let second = Identity::generate().unwrap();
        let signed = ScopedGroup::sign(
            &first,
            second.public_key(),
            first.id(),
            ScopedGroupKind::Capability,
            b"",
        )
        .unwrap();
        assert!(signed.verify(first.public_key(), second.id()).is_ok());
        for different_half in [0..32, 32..64] {
            let mut pair = first.public_key().to_bytes();
            pair[different_half.clone()]
                .copy_from_slice(&second.public_key().to_bytes()[different_half]);
            let mismatched = PublicKey::from_bytes(&pair).unwrap();
            assert!(signed.verify(mismatched, second.id()).is_err());
        }
    }

    #[test]
    fn a_capability_proof_is_good_on_its_own_connection_only() {
        let sender = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        let group = NodeId([9; 32]);
        let here = LinkBinding::for_test(1);
        let elsewhere = LinkBinding::for_test(2);
        let proof = ScopedGroup::sign_on_link(
            &sender,
            recipient.public_key(),
            group,
            ScopedGroupKind::Capability,
            b"",
            &here,
        )
        .unwrap();
        assert_eq!(
            proof
                .verify_payload_on_link(sender.public_key(), recipient.id(), &here)
                .unwrap(),
            None
        );
        // Replayed on another connection, or checked with no connection: both fail.
        assert!(
            proof
                .verify_payload_on_link(sender.public_key(), recipient.id(), &elsewhere)
                .is_err()
        );
        assert!(proof.verify(sender.public_key(), recipient.id()).is_err());
        // Meant for another recipient: fails even on the right connection.
        assert!(
            proof
                .verify_payload_on_link(sender.public_key(), sender.id(), &here)
                .is_err()
        );
        // A signature made without a connection never passes a connection check.
        let loose = ScopedGroup::sign(
            &sender,
            recipient.public_key(),
            group,
            ScopedGroupKind::Capability,
            b"",
        )
        .unwrap();
        assert!(
            loose
                .verify_payload_on_link(sender.public_key(), recipient.id(), &here)
                .is_err()
        );
        // The group is signed too.
        let other_group = ScopedGroup {
            group_id: NodeId([8; 32]),
            ..proof
        };
        assert!(
            other_group
                .verify_payload_on_link(sender.public_key(), recipient.id(), &here)
                .is_err()
        );
    }
}
