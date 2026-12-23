//! Signed invitation traffic. This scope has no membership or contact privileges.

use crate::link::LinkBinding;
use crate::{Error, Identity, MAX_GROUP_EVENTS, NodeId, PublicKey};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use uuid::Uuid;

const VERSION: u8 = 2;
const DOMAIN: &[u8] = b"pathweft/group-invite";
const CONTACT_DOMAIN: &[u8] = b"pathweft/group-invite-contact";
const LINK_DOMAIN: &[u8] = b"pathweft/group-invite-link";
const REFERENCE_PREFIX: &str = "PGI1";
const MAX_PAGE: usize = 35 + MAX_GROUP_EVENTS * (2 + crate::group::MAX_EVENT_WIRE);
const INVALID: Error = Error::InvalidEnvelope("invalid group invitation");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
#[serde(rename_all = "snake_case")]
pub enum InvitationKind {
    LinkProof = 0,
    Offer = 1,
    Page = 2,
    Fetch = 3,
    Accept = 4,
    Decline = 5,
    Published = 6,
    NeedsAdmin = 7,
    Closed = 8,
    Stale = 9,
}

/// Fresh connection data used for an invitation proof.
#[derive(Clone, Copy)]
pub enum InvitationBinding<'a> {
    Protected(&'a LinkBinding),
    DirectContact(&'a [u8; 64]),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    version: u8,
    #[serde(with = "crate::secure::group_id")]
    pub group: NodeId,
    pub offer: Uuid,
    pub packet_kind: InvitationKind,
    body: String,
    signature: String,
}

impl Invitation {
    pub fn sign(
        sender: &Identity,
        recipient: PublicKey,
        group: NodeId,
        offer: Uuid,
        kind: InvitationKind,
        body: &[u8],
        link: Option<InvitationBinding<'_>>,
    ) -> Result<Self, Error> {
        let mut packet = Self {
            version: VERSION,
            group,
            offer,
            packet_kind: kind,
            body: URL_SAFE_NO_PAD.encode(body),
            signature: String::new(),
        };
        check_body(kind, body)?;
        if offer.is_nil() || (kind == InvitationKind::LinkProof) != link.is_some() {
            return Err(INVALID);
        }
        let (domain, bytes) = packet.signed_bytes(sender.public_key(), recipient, body, link);
        packet.signature = URL_SAFE_NO_PAD.encode(sender.sign(domain, &bytes)?);
        Ok(packet)
    }

    pub fn verify(
        &self,
        sender: PublicKey,
        recipient: PublicKey,
        link: Option<InvitationBinding<'_>>,
    ) -> Result<Vec<u8>, Error> {
        if (self.packet_kind == InvitationKind::LinkProof) != link.is_some() {
            return Err(INVALID);
        }
        let (body, signature) = self.decode()?;
        let (domain, bytes) = self.signed_bytes(sender, recipient, &body, link);
        if !sender.verify(domain, &bytes, &signature) {
            return Err(Error::Crypto);
        }
        Ok(body)
    }

    /// The binding used by pages and decisions. Call after verifying an offer.
    pub fn offer_digest(
        &self,
        inviter: PublicKey,
        recipient: PublicKey,
    ) -> Result<[u8; 32], Error> {
        if self.packet_kind != InvitationKind::Offer {
            return Err(INVALID);
        }
        let (body, signature) = self.decode()?;
        let (domain, bytes) = self.signed_bytes(inviter, recipient, &body, None);
        let mut hash = Sha256::new();
        hash.update(domain);
        hash.update(bytes);
        hash.update(signature);
        Ok(hash.finalize().into())
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        self.decode().map(|_| ())
    }

    fn decode(&self) -> Result<(Vec<u8>, [u8; 64]), Error> {
        if self.version != VERSION
            || self.offer.is_nil()
            || self.body.len() > encoded_len(MAX_PAGE)
            || self.signature.len() != encoded_len(64)
        {
            return Err(INVALID);
        }
        let body = URL_SAFE_NO_PAD.decode(&self.body).map_err(|_| INVALID)?;
        check_body(self.packet_kind, &body)?;
        let signature = URL_SAFE_NO_PAD
            .decode(&self.signature)
            .map_err(|_| INVALID)?
            .try_into()
            .map_err(|_| INVALID)?;
        Ok((body, signature))
    }

    fn signed_bytes(
        &self,
        sender: PublicKey,
        recipient: PublicKey,
        body: &[u8],
        link: Option<InvitationBinding<'_>>,
    ) -> (&'static [u8], Vec<u8>) {
        let mut bytes = vec![self.version, self.packet_kind as u8];
        bytes.extend_from_slice(self.group.as_bytes());
        bytes.extend_from_slice(&sender.to_bytes());
        bytes.extend_from_slice(&recipient.to_bytes());
        bytes.extend_from_slice(self.offer.as_bytes());
        bytes.extend_from_slice(body);
        match link {
            Some(InvitationBinding::Protected(link)) => {
                bytes.extend_from_slice(link.as_bytes());
                (LINK_DOMAIN, bytes)
            }
            Some(InvitationBinding::DirectContact(nonces)) => {
                bytes.extend_from_slice(nonces);
                (CONTACT_DOMAIN, bytes)
            }
            None => (DOMAIN, bytes),
        }
    }
}

const fn encoded_len(bytes: usize) -> usize {
    (bytes * 4).div_ceil(3)
}

fn check_body(kind: InvitationKind, body: &[u8]) -> Result<(), Error> {
    let expected = match kind {
        InvitationKind::LinkProof => 0,
        InvitationKind::Offer
            if (41..=40 + crate::group::MAX_EVENT_WIRE - 64).contains(&body.len()) =>
        {
            return Ok(());
        }
        InvitationKind::Offer => return Err(INVALID),
        InvitationKind::Page => return InvitationPage::decode(body).map(|_| ()),
        InvitationKind::Fetch => 2, // Page index requested.
        InvitationKind::Accept
        | InvitationKind::NeedsAdmin
        | InvitationKind::Closed
        | InvitationKind::Stale => 32 + 32,
        InvitationKind::Published
            if (65..=64 + crate::group::MAX_EVENT_WIRE).contains(&body.len()) =>
        {
            return Ok(());
        }
        InvitationKind::Published => return Err(INVALID),
        InvitationKind::Decline
            if (64..=64 + crate::group::MAX_EVENT_WIRE).contains(&body.len()) =>
        {
            return Ok(());
        }
        InvitationKind::Decline => return Err(INVALID),
    };
    if body.len() != expected {
        return Err(INVALID);
    }
    Ok(())
}

pub struct InvitationPage<'a> {
    pub digest: [u8; 32],
    pub index: u16,
    pub final_page: bool,
    pub events: Vec<&'a [u8]>,
}

impl<'a> InvitationPage<'a> {
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut body = self.digest.to_vec();
        body.extend_from_slice(&self.index.to_be_bytes());
        body.push(u8::from(self.final_page));
        for wire in &self.events {
            if wire.len() > crate::group::MAX_EVENT_WIRE {
                return Err(INVALID);
            }
            body.extend_from_slice(&(wire.len() as u16).to_be_bytes());
            body.extend_from_slice(wire);
        }
        InvitationPage::decode(&body)?;
        Ok(body)
    }

    pub fn decode(body: &'a [u8]) -> Result<Self, Error> {
        if !(35..=MAX_PAGE).contains(&body.len()) || body[34] > 1 {
            return Err(INVALID);
        }
        let mut tail = &body[35..];
        let mut events = Vec::new();
        while !tail.is_empty() {
            let (len, rest) = tail.split_first_chunk::<2>().ok_or(INVALID)?;
            let len = usize::from(u16::from_be_bytes(*len));
            if !(1..=crate::group::MAX_EVENT_WIRE).contains(&len)
                || events.len() == MAX_GROUP_EVENTS
            {
                return Err(INVALID);
            }
            let (wire, rest) = rest.split_at_checked(len).ok_or(INVALID)?;
            events.push(wire);
            tail = rest;
        }
        if events.is_empty() {
            return Err(INVALID);
        }
        Ok(Self {
            digest: body[..32].try_into().unwrap(),
            index: u16::from_be_bytes(body[32..34].try_into().unwrap()),
            final_page: body[34] == 1,
            events,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvitationReference {
    pub inviter: PublicKey,
    pub group: NodeId,
    pub offer: Uuid,
    pub expires_ms: u64,
    pub route: Option<SocketAddr>,
}

impl InvitationReference {
    pub fn encode(&self) -> String {
        let mut bytes = self.inviter.to_bytes().to_vec();
        bytes.extend_from_slice(self.group.as_bytes());
        bytes.extend_from_slice(self.offer.as_bytes());
        bytes.extend_from_slice(&self.expires_ms.to_be_bytes());
        match self.route {
            None => bytes.push(0),
            Some(SocketAddr::V4(addr)) => {
                bytes.push(4);
                bytes.extend_from_slice(&addr.ip().octets());
                bytes.extend_from_slice(&addr.port().to_be_bytes());
            }
            Some(SocketAddr::V6(addr)) => {
                bytes.push(6);
                bytes.extend_from_slice(&addr.ip().octets());
                bytes.extend_from_slice(&addr.port().to_be_bytes());
                bytes.extend_from_slice(&addr.flowinfo().to_be_bytes());
                bytes.extend_from_slice(&addr.scope_id().to_be_bytes());
            }
        }
        format!("{REFERENCE_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn decode(text: &str) -> Result<Self, Error> {
        let encoded = text.strip_prefix(REFERENCE_PREFIX).ok_or(INVALID)?;
        if encoded.len() > encoded_len(147) {
            return Err(INVALID);
        }
        let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| INVALID)?;
        let (head, route) = bytes.split_at_checked(120).ok_or(INVALID)?;
        let route = match route {
            [0] => None,
            [4, a, b, c, d, hi, lo] => Some(SocketAddr::new(
                Ipv4Addr::new(*a, *b, *c, *d).into(),
                u16::from_be_bytes([*hi, *lo]),
            )),
            bytes if bytes.len() == 27 && bytes[0] == 6 => {
                let ip: [u8; 16] = bytes[1..17].try_into().unwrap();
                Some(SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::from(ip),
                    u16::from_be_bytes(bytes[17..19].try_into().unwrap()),
                    u32::from_be_bytes(bytes[19..23].try_into().unwrap()),
                    u32::from_be_bytes(bytes[23..27].try_into().unwrap()),
                )))
            }
            _ => return Err(INVALID),
        };
        let offer = Uuid::from_bytes(head[96..112].try_into().unwrap());
        if offer.is_nil()
            || route.is_some_and(|addr| addr.port() == 0 || addr.ip().is_unspecified())
        {
            return Err(INVALID);
        }
        Ok(Self {
            inviter: PublicKey::from_bytes(head[..64].try_into().unwrap())?,
            group: NodeId(head[64..96].try_into().unwrap()),
            offer,
            expires_ms: u64::from_be_bytes(head[112..120].try_into().unwrap()),
            route,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Payload;

    /// 5C (A9): the internet lane sends no link proof. A proof signed for a link never verifies
    /// without it, and every other kind is signed without a binding, so it verifies the same
    /// way whichever lane carried it, and never as a link proof.
    #[test]
    fn only_the_link_proof_is_bound_to_a_link() {
        let sender = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        let link = LinkBinding::for_test(1);
        let challenges = [7; 64];
        let (to, group, offer) = (recipient.public_key(), sender.id(), Uuid::new_v4());
        let proof = Invitation::sign(
            &sender,
            to,
            group,
            offer,
            InvitationKind::LinkProof,
            &[],
            Some(InvitationBinding::Protected(&link)),
        )
        .unwrap();
        assert!(proof.verify(sender.public_key(), to, None).is_err());
        assert!(
            proof
                .verify(
                    sender.public_key(),
                    to,
                    Some(InvitationBinding::DirectContact(&challenges))
                )
                .is_err()
        );
        // A body of a valid size for each kind. A page is signed the same way (no binding);
        // it needs real events, which the node tests cover.
        for (kind, body) in [
            (InvitationKind::Offer, vec![2; 41]),
            (InvitationKind::Fetch, vec![0; 2]),
            (InvitationKind::Accept, vec![3; 64]),
            (InvitationKind::Decline, vec![4; 64]),
            (InvitationKind::Published, vec![5; 65]),
            (InvitationKind::NeedsAdmin, vec![6; 64]),
            (InvitationKind::Closed, vec![7; 64]),
            (InvitationKind::Stale, vec![8; 64]),
        ] {
            let packet = Invitation::sign(&sender, to, group, offer, kind, &body, None).unwrap();
            assert_eq!(packet.verify(sender.public_key(), to, None).unwrap(), body);
            for binding in [
                InvitationBinding::Protected(&link),
                InvitationBinding::DirectContact(&challenges),
            ] {
                assert!(
                    packet
                        .verify(sender.public_key(), to, Some(binding))
                        .is_err()
                );
            }
            // Signed for someone else, it does not verify for this recipient.
            let other = Identity::generate().unwrap().public_key();
            assert!(packet.verify(sender.public_key(), other, None).is_err());
        }
    }

    #[test]
    fn invitation_proof_is_bound_to_exact_endpoints_offer_and_link() {
        let sender = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        let link = LinkBinding::for_test(1);
        let mut proof = Invitation::sign(
            &sender,
            recipient.public_key(),
            sender.id(),
            Uuid::new_v4(),
            InvitationKind::LinkProof,
            &[],
            Some(InvitationBinding::Protected(&link)),
        )
        .unwrap();
        assert!(
            proof
                .verify(
                    sender.public_key(),
                    recipient.public_key(),
                    Some(InvitationBinding::Protected(&link))
                )
                .is_ok()
        );
        assert!(
            proof
                .verify(sender.public_key(), recipient.public_key(), None)
                .is_err()
        );
        assert!(
            proof
                .verify(
                    sender.public_key(),
                    sender.public_key(),
                    Some(InvitationBinding::Protected(&link))
                )
                .is_err()
        );
        assert!(
            proof
                .verify(
                    sender.public_key(),
                    recipient.public_key(),
                    Some(InvitationBinding::Protected(&LinkBinding::for_test(2)))
                )
                .is_err()
        );
        proof.offer = Uuid::new_v4();
        assert!(
            proof
                .verify(
                    sender.public_key(),
                    recipient.public_key(),
                    Some(InvitationBinding::Protected(&link))
                )
                .is_err()
        );
    }

    #[test]
    fn invitation_page_bounds_signature_and_frame_size() {
        let sender = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        let wire = [255; crate::group::MAX_EVENT_WIRE];
        let group = sender.id();
        let offer = Uuid::new_v4();
        let mut page = InvitationPage {
            digest: [255; 32],
            index: u16::MAX,
            final_page: true,
            events: vec![&wire; MAX_GROUP_EVENTS],
        };
        let body = page.encode().unwrap();
        assert_eq!(body.len(), MAX_PAGE);
        assert_eq!(InvitationPage::decode(&body).unwrap().events, page.events);
        let signature = Invitation::sign(
            &sender,
            recipient.public_key(),
            group,
            offer,
            InvitationKind::Page,
            &body,
            None,
        )
        .unwrap();
        page.events.push(&wire);
        assert!(page.encode().is_err());
        let mut changed = signature.clone();
        let mut tampered = body.clone();
        tampered[34] = 0;
        changed.body = URL_SAFE_NO_PAD.encode(tampered);
        assert!(
            changed
                .verify(sender.public_key(), recipient.public_key(), None)
                .is_err()
        );
        let mut packet = sender
            .seal(recipient.public_key(), Payload::GroupInvitation(signature))
            .unwrap();
        let size = serde_json::to_vec(&packet).unwrap().len();
        // Numeric JSON arrays use three digits per byte in their longest representation.
        packet.nonce.fill(255);
        packet.ciphertext.fill(255);
        let upper = serde_json::to_vec(&packet).unwrap().len();
        println!(
            "invitation page body: {}, sampled envelope: {size}, envelope upper bound: {upper}",
            body.len()
        );
        assert!(upper < crate::MAX_PLAINTEXT_BYTES * 4);
    }

    #[test]
    fn invitation_reference_round_trips_exact_identity_and_route() {
        let owner = Identity::generate().unwrap();
        let mut reference = InvitationReference {
            inviter: owner.public_key(),
            group: owner.id(),
            offer: Uuid::new_v4(),
            expires_ms: u64::MAX,
            route: None,
        };
        for route in [
            None,
            Some(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 1)),
            Some(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::LOCALHOST,
                1,
                2,
                3,
            ))),
        ] {
            reference.route = route;
            let encoded = reference.encode();
            assert_eq!(InvitationReference::decode(&encoded).unwrap(), reference);
            assert!(InvitationReference::decode(&(encoded + "=")).is_err());
        }
    }
}
