//! Typed contact-path group message traffic.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    Error, NodeId,
    group::{Item, MAX_MESSAGE_WIRE},
    secure::{decode_strict, group_id},
};

/// An optional 32-byte id as exactly 64 lowercase hex characters (as `hex32`), omitted when absent.
mod hex32_opt {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(
        value: &Option<[u8; 32]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(bytes) => serializer.serialize_str(&hex::encode(bytes)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<[u8; 32]>, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 64
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(de::Error::custom("expected 64 lowercase hex characters"));
        }
        let mut out = [0_u8; 32];
        hex::decode_to_slice(&text, &mut out).map_err(de::Error::custom)?;
        Ok(Some(out))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupMessageCopy {
    pub id: Uuid,
    #[serde(with = "group_id")]
    pub group_id: NodeId,
    wire: String,
    /// The signed message this copy answers, beside (never inside) the signed item, so a
    /// catch-up item carries no link a relaying member could forge. Left out of the JSON when
    /// absent, so a plain copy is byte-for-byte the 0.3.22 form; only v3 members get one.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "hex32_opt")]
    pub reply: Option<[u8; 32]>,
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
            reply: None,
        };
        copy.decode()?;
        Ok(copy)
    }

    /// This copy with a reply link to the signed message `reply`. A zero link is refused.
    pub fn with_reply(mut self, reply: [u8; 32]) -> Result<Self, Error> {
        self.reply = Some(reply);
        self.decode()?;
        Ok(self)
    }

    pub fn decode(&self) -> Result<Vec<u8>, Error> {
        if self.id.is_nil() {
            return Err(Error::InvalidEnvelope("nil group delivery id"));
        }
        if self.reply == Some([0; 32]) {
            return Err(Error::InvalidEnvelope("nil reply id"));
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
    /// Version 3 means replies and reactions (0.3.23 step R2): a peer that answers 3 can read
    /// the new forms, and `min(own, asked)` keeps a 0.3.22 peer at 2, which must never be sent
    /// them. Version 4 means photos (large items): item offers go only to a peer that answers 4.
    /// (Longer messages are 2, replies 3, photos 4.)
    pub const VERSION: u8 = 4;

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
    fn group_copy_reply_is_omitted_when_absent_and_refused_by_the_0_3_22_copy() {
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
        let plain = GroupMessageCopy::new(Uuid::new_v4(), group, item.wire()).unwrap();
        let mut value = serde_json::to_value(&plain).unwrap();
        assert!(
            value.get("reply").is_none(),
            "a plain copy has no reply key"
        );

        let answered = plain.clone().with_reply([9; 32]).unwrap();
        value = serde_json::to_value(&answered).unwrap();
        assert_eq!(value["reply"], hex::encode([9u8; 32]));
        assert_eq!(
            serde_json::from_value::<GroupMessageCopy>(value.clone()).unwrap(),
            answered
        );
        assert_eq!(answered.decode().unwrap(), item.wire());
        assert!(plain.clone().with_reply([0; 32]).is_err());

        // A zero or malformed reply refuses at decode, like every other bad copy field.
        let mut bad = value.clone();
        bad["reply"] = hex::encode([0u8; 32]).into();
        let copy: GroupMessageCopy = serde_json::from_value(bad).unwrap();
        assert!(copy.decode().is_err(), "a zero reply id");
        for reply in ["zz".repeat(32), "ab".repeat(31)] {
            let mut bad = value.clone();
            bad["reply"] = reply.into();
            assert!(serde_json::from_value::<GroupMessageCopy>(bad).is_err());
        }

        // A copy of the 0.3.22 `GroupMessageCopy` (no reply field, deny unknown fields)
        // refuses a copy that carries one, and reads a plain copy.
        #[derive(Deserialize)]
        #[allow(dead_code)]
        #[serde(deny_unknown_fields)]
        struct OldCopy {
            id: Uuid,
            #[serde(with = "crate::secure::group_id")]
            group_id: NodeId,
            wire: String,
        }
        assert!(serde_json::from_value::<OldCopy>(value).is_err());
        assert!(serde_json::from_value::<OldCopy>(serde_json::to_value(&plain).unwrap()).is_ok());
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
