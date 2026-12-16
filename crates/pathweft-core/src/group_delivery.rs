//! Typed contact-path group message traffic.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    Error, NodeId,
    group::{Item, MAX_MESSAGE_WIRE},
    secure::{decode_strict, group_id},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupMessageCopy {
    pub id: Uuid,
    #[serde(with = "group_id")]
    pub group_id: NodeId,
    wire: String,
}

impl GroupMessageCopy {
    pub fn new(id: Uuid, group_id: NodeId, wire: &[u8]) -> Result<Self, Error> {
        if wire.len() > MAX_MESSAGE_WIRE {
            return Err(Error::InvalidEnvelope("oversized group message"));
        }
        let copy = Self {
            id,
            group_id,
            wire: URL_SAFE_NO_PAD.encode(wire),
        };
        copy.decode()?;
        Ok(copy)
    }

    pub fn decode(&self) -> Result<Vec<u8>, Error> {
        if self.id.is_nil() {
            return Err(Error::InvalidEnvelope("nil group delivery id"));
        }
        let wire = decode_strict(
            &self.wire,
            1,
            MAX_MESSAGE_WIRE,
            "invalid group message wire",
        )?;
        Item::decode(&wire, *self.group_id.as_bytes())
            .map_err(|_| Error::InvalidEnvelope("invalid signed group item"))?;
        Ok(wire)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupMessageReceipt {
    pub message_id: Uuid,
    #[serde(with = "group_id")]
    pub group_id: NodeId,
}

impl GroupMessageReceipt {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.message_id.is_nil() {
            return Err(Error::InvalidEnvelope("nil group receipt id"));
        }
        Ok(())
    }
}

/// A content-free probe or response authenticated by the pinned contact's outer box.
/// The response echoes a live challenge so replayed probes and responses imply no support.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupMessageCapability {
    pub version: u8,
    pub challenge: Uuid,
    pub response: bool,
}

impl GroupMessageCapability {
    /// Version 2 negotiates catch-up (Have/Want/Sync); version 1 peers keep live delivery.
    pub const VERSION: u8 = 2;

    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.version == 0 || self.challenge.is_nil() {
            return Err(Error::InvalidEnvelope("invalid group message capability"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Identity, Inner, Payload, group::GroupMessage};

    #[test]
    fn group_copy_requires_canonical_wire_group_and_delivery_id() {
        let sender = Identity::generate().unwrap();
        let group = sender.id();
        let item = GroupMessage::sign(
            &sender,
            *group.as_bytes(),
            1,
            &[],
            &[[1; 8]],
            [1; 16],
            "message",
        )
        .unwrap();
        let id = Uuid::new_v4();
        let copy = GroupMessageCopy::new(id, group, item.wire()).unwrap();
        let payload = Payload::GroupMsg(copy.clone());
        assert_eq!(copy.decode().unwrap(), item.wire());
        assert!(Inner::from_payload(Uuid::new_v4(), &payload).is_none());
        assert!(GroupMessageCopy::new(Uuid::nil(), group, item.wire()).is_err());
        assert!(
            GroupMessageCopy::new(id, Identity::generate().unwrap().id(), item.wire()).is_err()
        );

        let mut value = serde_json::to_value(payload).unwrap();
        value["wire"] = format!("{}=", copy.wire).into();
        assert!(
            serde_json::from_value::<Payload>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
        value["unexpected"] = true.into();
        assert!(serde_json::from_value::<Payload>(value).is_err());
    }

    #[test]
    fn group_receipt_query_and_capability_have_distinct_strict_kinds() {
        let group_id = Identity::generate().unwrap().id();
        let id = Uuid::new_v4();
        let receipt = GroupMessageReceipt {
            message_id: id,
            group_id,
        };
        let capability = GroupMessageCapability {
            challenge: id,
            response: true,
            version: GroupMessageCapability::VERSION,
        };
        for (payload, kind) in [
            (Payload::GroupMsgReceipt(receipt), "group_msg_receipt"),
            (
                Payload::GroupMsgReceiptRequest(receipt),
                "group_msg_receipt_request",
            ),
            (
                Payload::GroupMsgCapability(capability),
                "group_msg_capability",
            ),
        ] {
            let mut value = serde_json::to_value(&payload).unwrap();
            assert_eq!(value["kind"], kind);
            assert_eq!(
                serde_json::from_value::<Payload>(value.clone()).unwrap(),
                payload
            );
            value["unexpected"] = true.into();
            assert!(serde_json::from_value::<Payload>(value).is_err());
        }
        assert!(
            Payload::GroupMsgCapability(GroupMessageCapability {
                version: 0,
                ..capability
            })
            .validate()
            .is_err()
        );
        assert!(
            Payload::GroupMsgReceipt(GroupMessageReceipt {
                message_id: Uuid::nil(),
                ..receipt
            })
            .validate()
            .is_err()
        );
    }
}
