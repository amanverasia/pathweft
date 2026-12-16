//! Signed, recipient-bound contact mailbox advertisements.

use crate::{Error, Identity, NodeId, PublicKey, validate_canonical_socket_addr};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use uuid::Uuid;

const PURPOSE: &[u8] = b"pathweft/contact-mailbox/v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactMailboxRelay {
    pub public_key: PublicKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

impl ContactMailboxRelay {
    pub fn socket_address(&self) -> Result<Option<SocketAddr>, Error> {
        self.address
            .as_ref()
            .map(|text| {
                let address: SocketAddr = text.parse().map_err(|_| invalid())?;
                validate_canonical_socket_addr(address)?;
                if address.to_string() != *text {
                    return Err(invalid());
                }
                Ok(address)
            })
            .transpose()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContactMailbox {
    Set {
        id: String,
        seq: u64,
        relay: ContactMailboxRelay,
        label: String,
        signature: String,
    },
    Clear {
        id: String,
        seq: u64,
        signature: String,
    },
}

pub struct VerifiedContactMailbox {
    pub id: Uuid,
    pub seq: u64,
    pub digest: [u8; 32],
    pub target: Option<(PublicKey, Option<SocketAddr>, Uuid)>,
}

fn invalid() -> Error {
    Error::InvalidEnvelope("invalid contact mailbox update")
}

fn canonical_uuid(text: &str) -> Result<Uuid, Error> {
    let id = Uuid::parse_str(text).map_err(|_| invalid())?;
    if id.is_nil() || id.to_string() != text {
        return Err(invalid());
    }
    Ok(id)
}

impl ContactMailbox {
    pub fn signed(
        issuer: &Identity,
        recipient: NodeId,
        id: Uuid,
        seq: u64,
        target: Option<(PublicKey, Option<SocketAddr>, Uuid)>,
    ) -> Result<Self, Error> {
        let mut update = match target {
            Some((public_key, address, label)) => Self::Set {
                id: id.to_string(),
                seq,
                relay: ContactMailboxRelay {
                    public_key,
                    address: address.map(|value| value.to_string()),
                },
                label: label.to_string(),
                signature: String::new(),
            },
            None => Self::Clear {
                id: id.to_string(),
                seq,
                signature: String::new(),
            },
        };
        let (_, bytes) = update.contents(issuer.id(), recipient)?;
        let signature = hex::encode(issuer.sign(PURPOSE, &bytes)?);
        match &mut update {
            Self::Set {
                signature: field, ..
            }
            | Self::Clear {
                signature: field, ..
            } => *field = signature,
        }
        Ok(update)
    }

    pub fn id(&self) -> Result<Uuid, Error> {
        match self {
            Self::Set { id, .. } | Self::Clear { id, .. } => canonical_uuid(id),
        }
    }

    fn contents(
        &self,
        issuer: NodeId,
        recipient: NodeId,
    ) -> Result<(VerifiedContactMailbox, Vec<u8>), Error> {
        let id = self.id()?;
        let (seq, target) = match self {
            Self::Set {
                seq, relay, label, ..
            } => {
                let relay_id = relay.public_key.node_id();
                if relay_id == issuer || relay_id == recipient {
                    return Err(invalid());
                }
                (
                    *seq,
                    Some((
                        relay.public_key,
                        relay.socket_address()?,
                        canonical_uuid(label)?,
                    )),
                )
            }
            Self::Clear { seq, .. } => (*seq, None),
        };
        let mut bytes = Vec::new();
        bytes.extend_from_slice(issuer.as_bytes());
        bytes.extend_from_slice(recipient.as_bytes());
        bytes.extend_from_slice(id.as_bytes());
        bytes.extend_from_slice(&seq.to_be_bytes());
        bytes.push(u8::from(target.is_some()));
        if let Some((key, address, label)) = target {
            bytes.extend_from_slice(&key.to_bytes());
            bytes.extend_from_slice(label.as_bytes());
            if let Some(address) = address {
                bytes.extend_from_slice(address.to_string().as_bytes());
            }
        }
        let digest = Sha256::digest(&bytes).into();
        Ok((
            VerifiedContactMailbox {
                id,
                seq,
                digest,
                target,
            },
            bytes,
        ))
    }

    pub fn verify(
        &self,
        issuer: PublicKey,
        recipient: NodeId,
    ) -> Result<VerifiedContactMailbox, Error> {
        let (verified, bytes) = self.contents(issuer.node_id(), recipient)?;
        let (Self::Set { signature, .. } | Self::Clear { signature, .. }) = self;
        let mut raw = [0; 64];
        if signature.len() != 128
            || !signature
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || hex::decode_to_slice(signature, &mut raw).is_err()
            || !issuer.verify(PURPOSE, &bytes, &raw)
        {
            return Err(invalid());
        }
        Ok(verified)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Inner, Payload};
    use std::net::{Ipv6Addr, SocketAddrV6};

    #[test]
    fn contact_mailbox_signed_bytes_wire_and_tampering() {
        let issuer = Identity::generate().unwrap();
        let receiver = Identity::generate().unwrap();
        let relay = Identity::generate().unwrap().public_key();
        let address = SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::from([0xab; 16]),
            u16::MAX,
            0,
            0,
        ));
        let id = Uuid::new_v4();
        let label = Uuid::new_v4();
        for target in [None, Some((relay, Some(address), label))] {
            let update =
                ContactMailbox::signed(&issuer, receiver.id(), id, u64::MAX, target).unwrap();
            let mut bytes = Vec::new();
            bytes.extend_from_slice(issuer.id().as_bytes());
            bytes.extend_from_slice(receiver.id().as_bytes());
            bytes.extend_from_slice(id.as_bytes());
            bytes.extend_from_slice(&u64::MAX.to_be_bytes());
            bytes.push(u8::from(target.is_some()));
            if target.is_some() {
                bytes.extend_from_slice(&relay.to_bytes());
                bytes.extend_from_slice(label.as_bytes());
                bytes.extend_from_slice(address.to_string().as_bytes());
            }
            let payload = Payload::ContactMailbox(update.clone());
            let mut wire = serde_json::to_value(&payload).unwrap();
            assert_eq!(wire["kind"], "contact_mailbox");
            assert_eq!(wire["id"], id.to_string());
            assert_eq!(
                wire["signature"],
                hex::encode(issuer.sign(PURPOSE, &bytes).unwrap())
            );
            assert_eq!(
                serde_json::from_value::<Payload>(wire.clone()).unwrap(),
                payload
            );
            let inner = Inner::from_payload(id, &payload).unwrap();
            assert_eq!(
                Inner::from_bytes(&inner.to_bytes().unwrap()).unwrap(),
                inner
            );
            assert_eq!(
                update
                    .verify(issuer.public_key(), receiver.id())
                    .unwrap()
                    .target,
                target
            );
            assert!(update.verify(issuer.public_key(), relay.node_id()).is_err());
            assert!(update.verify(relay, receiver.id()).is_err());

            wire["seq"] = serde_json::json!(1);
            let Payload::ContactMailbox(tampered) = serde_json::from_value(wire.clone()).unwrap()
            else {
                panic!()
            };
            assert!(tampered.verify(issuer.public_key(), receiver.id()).is_err());
            wire["extra"] = serde_json::json!(true);
            assert!(serde_json::from_value::<Payload>(wire).is_err());
        }
    }
}
