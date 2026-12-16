//! Typed catch-up frames for group messages (E-7 group messages step 4, docs/group-messages-spec.md
//! §4.1-§4.2: Have, Want and Sync). Every frame is a strict JSON object with `kind`, `group_id`
//! and `id`; replies echo the request's exchange ID. These types are pure wire data: no clock, no
//! randomness, no I/O. Signatures and membership are checked by the node, except that sync items
//! are decoded here so their raw byte budgets and fingerprints are exact.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    Error, NodeId,
    group::{GroupMessage, MAX_MESSAGE_WIRE, MAX_SIGNED_BYTES, MessageFingerprint, Retract, Stub},
    secure::{decode_strict, group_id},
};

/// Largest compact encoded catch-up payload, including inside the ratchet (§4.1).
pub const MAX_CATCHUP_PAYLOAD_BYTES: usize = 3072;
/// Largest encoded Have page or number reply payload (§4.1).
pub const MAX_HAVE_PAGE_BYTES: usize = 768;
/// Largest encoded number reply payload (§4.1).
pub const MAX_NUMBER_REPLY_BYTES: usize = 768;
/// Largest encoded Want payload (§4.1).
pub const MAX_WANT_BYTES: usize = 512;
/// Largest encoded Sync payload (§4.1: 2,084 + 8 × 25 + 350).
pub const MAX_SYNC_BYTES: usize = 2634;
/// Fingerprints in one Have page (§4.1).
pub const MAX_HAVE_PAGE_ITEMS: usize = 8;
/// Distinct fingerprints in one Want (§4.1).
pub const MAX_WANT_IDS: usize = 8;
/// Items in one Sync reply (§4.1).
pub const MAX_SYNC_ITEMS: usize = 3;
/// Raw signed bytes in one Sync reply, counting both parts of a paired proof (§4.1).
pub const MAX_SYNC_ITEM_BYTES: usize = 1560;
/// ASCII domain of the catalog projection digest (§4.2).
const CATALOG_DOMAIN: &[u8] = b"pathweft-group-msg-catalog-v1";

/// A 16-byte message fingerprint, written as exactly 22 canonical unpadded base64url characters
/// (§4.1). Ordering and equality are on the decoded bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CatchupFingerprint([u8; 16]);

impl CatchupFingerprint {
    pub fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub fn from_fingerprint(fingerprint: MessageFingerprint) -> Self {
        Self(fingerprint)
    }

    pub fn fingerprint(self) -> MessageFingerprint {
        self.0
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl Serialize for CatchupFingerprint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(self.0))
    }
}

impl<'de> Deserialize<'de> for CatchupFingerprint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 22 || !text.bytes().all(canonical_base64url_char) {
            return Err(de::Error::custom(
                "a fingerprint is 22 canonical unpadded base64url characters",
            ));
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(&text)
            .map_err(|_| de::Error::custom("invalid fingerprint encoding"))?;
        let array: [u8; 16] = bytes
            .try_into()
            .map_err(|_| de::Error::custom("a fingerprint is 16 bytes"))?;
        if URL_SAFE_NO_PAD.encode(array) != text {
            return Err(de::Error::custom(
                "a fingerprint is canonical unpadded base64url",
            ));
        }
        Ok(Self(array))
    }
}

fn canonical_base64url_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

/// A 32-byte catalog projection digest, written as 64 lowercase hex characters (§4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CatalogDigest([u8; 32]);

impl CatalogDigest {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Serialize for CatalogDigest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(self.0))
    }
}

impl<'de> Deserialize<'de> for CatalogDigest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 64
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(de::Error::custom(
                "a catalog digest is 64 lowercase hex characters",
            ));
        }
        let mut bytes = [0_u8; 32];
        hex::decode_to_slice(&text, &mut bytes).map_err(de::Error::custom)?;
        Ok(Self(bytes))
    }
}

/// SHA-256 over the ASCII domain `pathweft-group-msg-catalog-v1`, the raw group ID, the requester
/// ID and the raw fingerprints in ascending byte order (§4.2).
pub fn catalog_digest(
    group: NodeId,
    requester: NodeId,
    fingerprints: &[MessageFingerprint],
) -> CatalogDigest {
    let mut sorted: Vec<[u8; 16]> = fingerprints.to_vec();
    sorted.sort_unstable();
    let mut hash = Sha256::new();
    hash.update(CATALOG_DOMAIN);
    hash.update(group.as_bytes());
    hash.update(requester.as_bytes());
    for fingerprint in sorted {
        hash.update(fingerprint);
    }
    CatalogDigest(hash.finalize().into())
}

/// A field that must be present on the wire and may be `null`. Serde treats a missing `Option`
/// field as `None`; this wrapper makes absence a decoding error (§4.1: all listed fields required).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Required<T>(pub Option<T>);

impl<T> Required<T> {
    pub fn some(value: T) -> Self {
        Self(Some(value))
    }

    pub fn none() -> Self {
        Self(None)
    }

    pub fn into_option(self) -> Option<T> {
        self.0
    }

    pub fn as_ref(&self) -> Option<&T> {
        self.0.as_ref()
    }
}

impl<T: Serialize> Serialize for Required<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Some(value) => value.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for Required<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Deserialize through a concrete JSON value so a missing field reaches serde's
        // missing-field error instead of the Option special case (which would turn absence into
        // None). A present null still decodes to None.
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::Null => Ok(Self(None)),
            value => serde_json::from_value(value)
                .map(|value| Self(Some(value)))
                .map_err(serde::de::Error::custom),
        }
    }
}

mod canonical_uuid {
    use serde::{Deserialize, Deserializer, Serializer, de};
    use uuid::Uuid;

    pub fn serialize<S: Serializer>(id: &Uuid, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&id.hyphenated().to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Uuid, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 36 {
            return Err(de::Error::custom(
                "an exchange id is a canonical 36-character UUID",
            ));
        }
        let id = Uuid::parse_str(&text).map_err(de::Error::custom)?;
        if id.is_nil() || id.hyphenated().to_string() != text {
            return Err(de::Error::custom(
                "an exchange id is a fresh canonical non-nil UUID",
            ));
        }
        Ok(id)
    }
}

/// Whether a Have page carries new fingerprints or reports the projection unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageState {
    Page,
    Same,
}

/// A signed item offered by the responder for a number check (§4.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NumberProof {
    Stub { wire: String },
    Retract { wire: String },
}

/// The decoded form of a number-check proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodedNumberProof {
    Stub(Stub),
    Retract(Retract),
}

impl DecodedNumberProof {
    pub fn signed(&self) -> &crate::group::Signed {
        match self {
            Self::Stub(stub) => stub.signed(),
            Self::Retract(retract) => retract.signed(),
        }
    }
}

impl NumberProof {
    pub fn decode(&self, group: NodeId) -> Result<DecodedNumberProof, Error> {
        let group_bytes = *group.as_bytes();
        match self {
            Self::Stub { wire } => {
                let bytes = decode_strict(wire, 1, MAX_SIGNED_BYTES, "invalid number proof")?;
                let stub = Stub::decode(&bytes, group_bytes)
                    .map_err(|_| Error::InvalidEnvelope("invalid number proof"))?;
                Ok(DecodedNumberProof::Stub(stub))
            }
            Self::Retract { wire } => {
                let bytes = decode_strict(wire, 1, MAX_SIGNED_BYTES, "invalid number proof")?;
                let retract = Retract::decode(&bytes, group_bytes)
                    .map_err(|_| Error::InvalidEnvelope("invalid number proof"))?;
                Ok(DecodedNumberProof::Retract(retract))
            }
        }
    }

    fn encoded_bytes(&self) -> usize {
        match self {
            Self::Stub { wire } | Self::Retract { wire } => {
                decode_strict(wire, 1, MAX_SIGNED_BYTES, "invalid number proof")
                    .map(|bytes| bytes.len())
                    .unwrap_or(0)
            }
        }
    }
}

/// `group_msg_have`, all four modes (§4.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum GroupMsgHave {
    Ask {
        #[serde(with = "canonical_uuid")]
        id: Uuid,
        #[serde(with = "group_id")]
        group_id: NodeId,
        after: Required<CatchupFingerprint>,
        known: Required<CatalogDigest>,
    },
    Page {
        #[serde(with = "canonical_uuid")]
        id: Uuid,
        #[serde(with = "group_id")]
        group_id: NodeId,
        after: Required<CatchupFingerprint>,
        next: Required<CatchupFingerprint>,
        state: PageState,
        items: Vec<CatchupFingerprint>,
        digest: Required<CatalogDigest>,
    },
    Number {
        #[serde(with = "canonical_uuid")]
        id: Uuid,
        #[serde(with = "group_id")]
        group_id: NodeId,
    },
    NumberReply {
        #[serde(with = "canonical_uuid")]
        id: Uuid,
        #[serde(with = "group_id")]
        group_id: NodeId,
        proof: Required<NumberProof>,
    },
}

/// `group_msg_want` (§4.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupMsgWant {
    #[serde(with = "canonical_uuid")]
    pub id: Uuid,
    #[serde(with = "group_id")]
    pub group_id: NodeId,
    pub ids: Vec<CatchupFingerprint>,
}

/// One item in a Sync reply (§4.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SyncItem {
    Message { wire: String },
    Retract { wire: String },
    RetractedStub { stub: String, retract_wire: String },
}

/// A decoded Sync item and the raw signed bytes it carries.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodedSyncItem {
    Message {
        message: GroupMessage,
        wire: Vec<u8>,
    },
    Retract {
        retract: Retract,
        wire: Vec<u8>,
    },
    RetractedStub {
        stub: Stub,
        retract: Retract,
        stub_wire: Vec<u8>,
        retract_wire: Vec<u8>,
    },
}

impl DecodedSyncItem {
    /// The fingerprint this item accounts for in its requested slot.
    pub fn fingerprint(&self) -> CatchupFingerprint {
        match self {
            Self::Message { message, .. } => CatchupFingerprint(message.signed().fingerprint()),
            Self::Retract { retract, .. } => CatchupFingerprint(retract.signed().fingerprint()),
            Self::RetractedStub { stub, .. } => CatchupFingerprint(stub.signed().fingerprint()),
        }
    }

    /// Raw signed bytes carried by this item, both parts of a paired proof included.
    pub fn raw_bytes(&self) -> usize {
        match self {
            Self::Message { wire, .. } | Self::Retract { wire, .. } => wire.len(),
            Self::RetractedStub {
                stub_wire,
                retract_wire,
                ..
            } => stub_wire.len() + retract_wire.len(),
        }
    }
}

impl SyncItem {
    pub fn decode(&self, group: NodeId) -> Result<DecodedSyncItem, Error> {
        let group_bytes = *group.as_bytes();
        match self {
            Self::Message { wire } => {
                let wire = decode_strict(wire, 1, MAX_MESSAGE_WIRE, "invalid sync message")?;
                let message = GroupMessage::decode(&wire, group_bytes)
                    .map_err(|_| Error::InvalidEnvelope("invalid sync message"))?;
                Ok(DecodedSyncItem::Message { message, wire })
            }
            Self::Retract { wire } => {
                let wire = decode_strict(wire, 1, MAX_SIGNED_BYTES, "invalid sync retract")?;
                let retract = Retract::decode(&wire, group_bytes)
                    .map_err(|_| Error::InvalidEnvelope("invalid sync retract"))?;
                Ok(DecodedSyncItem::Retract { retract, wire })
            }
            Self::RetractedStub { stub, retract_wire } => {
                let stub_wire = decode_strict(stub, 1, MAX_SIGNED_BYTES, "invalid sync stub")?;
                let stub = Stub::decode(&stub_wire, group_bytes)
                    .map_err(|_| Error::InvalidEnvelope("invalid sync stub"))?;
                let retract_wire =
                    decode_strict(retract_wire, 1, MAX_SIGNED_BYTES, "invalid sync retract")?;
                let retract = Retract::decode(&retract_wire, group_bytes)
                    .map_err(|_| Error::InvalidEnvelope("invalid sync retract"))?;
                Ok(DecodedSyncItem::RetractedStub {
                    stub,
                    retract,
                    stub_wire,
                    retract_wire,
                })
            }
        }
    }
}

/// `group_msg_sync` (§4.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupMsgSync {
    #[serde(with = "canonical_uuid")]
    pub id: Uuid,
    #[serde(with = "group_id")]
    pub group_id: NodeId,
    pub items: Vec<SyncItem>,
    pub unavailable: Vec<CatchupFingerprint>,
    pub deferred: Vec<CatchupFingerprint>,
}

fn invalid(what: &'static str) -> Error {
    Error::InvalidEnvelope(what)
}

fn check_group(group: NodeId) -> Result<(), Error> {
    if group.as_bytes() == &[0; 32] {
        return Err(invalid("zero group id"));
    }
    Ok(())
}

fn check_list(list: &[CatchupFingerprint], max: usize, what: &'static str) -> Result<(), Error> {
    if list.len() > max || list.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(invalid(what));
    }
    Ok(())
}

fn compact_len<T: Serialize>(value: &T) -> usize {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX)
}

impl GroupMsgHave {
    pub fn id(&self) -> Uuid {
        match self {
            Self::Ask { id, .. }
            | Self::Page { id, .. }
            | Self::Number { id, .. }
            | Self::NumberReply { id, .. } => *id,
        }
    }

    pub fn group_id(&self) -> NodeId {
        match self {
            Self::Ask { group_id, .. }
            | Self::Page { group_id, .. }
            | Self::Number { group_id, .. }
            | Self::NumberReply { group_id, .. } => *group_id,
        }
    }

    pub fn validate(&self) -> Result<(), Error> {
        check_group(self.group_id())?;
        match self {
            Self::Ask { after, known, .. } => {
                if after.0.is_some() && known.0.is_some() {
                    return Err(invalid("a continuation Have ask carries no known digest"));
                }
            }
            Self::Page {
                after,
                next,
                state,
                items,
                digest,
                ..
            } => {
                if items.len() > MAX_HAVE_PAGE_ITEMS
                    || items.windows(2).any(|pair| pair[0] >= pair[1])
                {
                    return Err(invalid("invalid Have page items"));
                }
                match state {
                    PageState::Same => {
                        if after.0.is_some()
                            || next.0.is_some()
                            || !items.is_empty()
                            || digest.0.is_none()
                        {
                            return Err(invalid(
                                "a same page has null cursors, no items and a digest",
                            ));
                        }
                    }
                    PageState::Page => {
                        if let Some(next) = next.0 {
                            if items.last() != Some(&next) || digest.0.is_some() {
                                return Err(invalid(
                                    "an intermediate page does not match its cursor",
                                ));
                            }
                        } else if digest.0.is_none() {
                            return Err(invalid("a terminal page carries the projection digest"));
                        }
                        if items.is_empty() && next.0.is_some() {
                            return Err(invalid("empty Have page with a next cursor"));
                        }
                    }
                }
                if compact_len(self) > MAX_HAVE_PAGE_BYTES {
                    return Err(invalid("Have page exceeds its size bound"));
                }
            }
            Self::Number { .. } => {}
            Self::NumberReply { proof, .. } => {
                if let Some(proof) = &proof.0 {
                    proof.decode(self.group_id())?;
                    if proof.encoded_bytes() > MAX_SIGNED_BYTES {
                        return Err(invalid("number proof exceeds its size bound"));
                    }
                }
                if compact_len(self) > MAX_NUMBER_REPLY_BYTES {
                    return Err(invalid("number reply exceeds its size bound"));
                }
            }
        }
        if compact_len(self) > MAX_CATCHUP_PAYLOAD_BYTES {
            return Err(invalid("catch-up payload exceeds its size bound"));
        }
        Ok(())
    }
}

impl GroupMsgWant {
    pub fn validate(&self) -> Result<(), Error> {
        check_group(self.group_id)?;
        if !(1..=MAX_WANT_IDS).contains(&self.ids.len())
            || self.ids.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid("invalid Want ids"));
        }
        if compact_len(self) > MAX_WANT_BYTES {
            return Err(invalid("Want exceeds its size bound"));
        }
        if compact_len(self) > MAX_CATCHUP_PAYLOAD_BYTES {
            return Err(invalid("catch-up payload exceeds its size bound"));
        }
        Ok(())
    }
}

impl GroupMsgSync {
    pub fn validate(&self) -> Result<(), Error> {
        check_group(self.group_id)?;
        if self.items.len() > MAX_SYNC_ITEMS {
            return Err(invalid("too many Sync items"));
        }
        check_list(&self.unavailable, MAX_WANT_IDS, "invalid unavailable list")?;
        check_list(&self.deferred, MAX_WANT_IDS, "invalid deferred list")?;
        if self.unavailable.len() + self.deferred.len() + self.items.len() > MAX_WANT_IDS {
            return Err(invalid("Sync accounts for too many ids"));
        }
        if self.items.is_empty() && !self.deferred.is_empty() {
            return Err(invalid("a Sync reply defers ids without progress"));
        }
        let mut raw = 0usize;
        let mut previous: Option<CatchupFingerprint> = None;
        for item in &self.items {
            let decoded = item.decode(self.group_id)?;
            raw = raw
                .checked_add(decoded.raw_bytes())
                .ok_or_else(|| invalid("Sync raw byte count overflow"))?;
            if raw > MAX_SYNC_ITEM_BYTES {
                return Err(invalid("Sync raw items exceed the byte bound"));
            }
            let fingerprint = decoded.fingerprint();
            if previous.is_some_and(|last| fingerprint <= last) {
                return Err(invalid("Sync items are not in ascending fingerprint order"));
            }
            if self.unavailable.binary_search(&fingerprint).is_ok()
                || self.deferred.binary_search(&fingerprint).is_ok()
            {
                return Err(invalid("a Sync id is accounted for twice"));
            }
            previous = Some(fingerprint);
        }
        if self
            .unavailable
            .iter()
            .any(|fingerprint| self.deferred.binary_search(fingerprint).is_ok())
        {
            return Err(invalid("a Sync id is unavailable and deferred"));
        }
        if compact_len(self) > MAX_SYNC_BYTES {
            return Err(invalid("Sync exceeds its size bound"));
        }
        if compact_len(self) > MAX_CATCHUP_PAYLOAD_BYTES {
            return Err(invalid("catch-up payload exceeds its size bound"));
        }
        Ok(())
    }

    /// Decode the items of a validated Sync for the group.
    pub fn decode_items(&self) -> Result<Vec<DecodedSyncItem>, Error> {
        self.items
            .iter()
            .map(|item| item.decode(self.group_id))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Identity;
    use crate::group::{MAX_GROUP_TEXT_BYTES, MAX_LOG_TIPS, MAX_SEEN};

    fn message(group: NodeId, author: &Identity, seq: u64) -> GroupMessage {
        let seen = [[0_u8; 16]; MAX_SEEN];
        let seen: &[[u8; 16]] = if seq == 1 { &[] } else { &seen[..1] };
        let tips: [[u8; 8]; MAX_LOG_TIPS] = std::array::from_fn(|i| [i as u8 + 1; 8]);
        GroupMessage::sign(
            author,
            *group.as_bytes(),
            seq,
            seen,
            &tips[..1],
            [seq as u8; 16],
            "hello",
        )
        .unwrap()
    }

    #[test]
    fn catchup_frames_require_every_field_and_strict_encodings() {
        let group = Identity::generate().unwrap().id();
        let id = Uuid::new_v4();
        let group_hex = hex::encode(group.as_bytes());
        let ask = serde_json::json!({
            "kind": "group_msg_have", "mode": "ask", "group_id": group_hex,
            "id": id.to_string(), "after": null, "known": null
        });
        let payload: crate::Payload = serde_json::from_value(ask.clone()).unwrap();
        assert!(payload.validate().is_ok());
        // Every listed field is required even when nullable.
        for field in ["after", "known"] {
            let mut missing = ask.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<crate::Payload>(missing).is_err());
        }
        // Canonical lowercase UUID only.
        let mut upper = ask.clone();
        upper["id"] = id.to_string().to_uppercase().into();
        assert!(serde_json::from_value::<crate::Payload>(upper).is_err());
        // Fingerprints are exactly 22 canonical unpadded base64url characters.
        let fp = CatchupFingerprint::new([1; 16]);
        let fp_json = serde_json::to_value(fp).unwrap();
        assert_eq!(fp_json.as_str().unwrap().len(), 22);
        let mut page = serde_json::json!({
            "kind": "group_msg_have", "mode": "page", "group_id": group_hex,
            "id": id.to_string(), "after": null, "next": fp_json,
            "state": "page", "items": [fp_json], "digest": null
        });
        assert!(
            serde_json::from_value::<crate::Payload>(page.clone())
                .unwrap()
                .validate()
                .is_ok()
        );
        page["items"] = serde_json::json!([format!("{}=", fp_json.as_str().unwrap())]);
        assert!(serde_json::from_value::<crate::Payload>(page).is_err());
    }

    #[test]
    fn catchup_payload_round_trips_and_enforces_sync_accounting() {
        let group = Identity::generate().unwrap().id();
        let author = Identity::generate().unwrap();
        let id = Uuid::new_v4();
        let msg = message(group, &author, 1);
        let fp = CatchupFingerprint(msg.signed().fingerprint());
        let item = SyncItem::Message {
            wire: URL_SAFE_NO_PAD.encode(msg.wire()),
        };
        let sync = GroupMsgSync {
            id,
            group_id: group,
            items: vec![item],
            unavailable: vec![],
            deferred: vec![],
        };
        let payload = crate::Payload::GroupMsgSync(sync.clone());
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["kind"], "group_msg_sync");
        assert_eq!(
            serde_json::from_value::<crate::Payload>(value.clone()).unwrap(),
            payload
        );
        assert!(sync.validate().is_ok());
        let mut duplicate = sync.clone();
        duplicate.unavailable = vec![fp];
        assert!(duplicate.validate().is_err());
        let mut extra = sync.clone();
        extra.deferred = vec![CatchupFingerprint::new([9; 16])];
        // Still valid as a shape (one item and one status); the node checks ids against its Want.
        assert!(extra.validate().is_ok());
        // A deferred-only Sync made no progress and is invalid.
        let mut deferred_only = sync;
        deferred_only.items.clear();
        deferred_only.deferred = vec![CatchupFingerprint::new([9; 16])];
        assert!(deferred_only.validate().is_err());
        // Oversized message wire is refused by strict decoding.
        let big = SyncItem::Message {
            wire: URL_SAFE_NO_PAD.encode(vec![0; MAX_MESSAGE_WIRE + 1]),
        };
        assert!(big.decode(group).is_err());
        // Message text size constant stays as designed.
        assert_eq!(MAX_GROUP_TEXT_BYTES, 512);
    }

    #[test]
    fn catalog_digest_is_order_independent_and_domain_bound() {
        let group = Identity::generate().unwrap().id();
        let requester = Identity::generate().unwrap().id();
        let a = [1_u8; 16];
        let b = [2_u8; 16];
        let one = catalog_digest(group, requester, &[b, a]);
        let two = catalog_digest(group, requester, &[a, b]);
        assert_eq!(one, two);
        let other = catalog_digest(requester, group, &[a, b]);
        assert_ne!(one, other);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&one.as_bytes()[..32]);
        let text = serde_json::to_value(CatalogDigest::new(bytes)).unwrap();
        assert_eq!(text.as_str().unwrap().len(), 64);
    }
}
