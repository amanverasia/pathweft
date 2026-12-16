use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{AppChannel, Identity, NodeId, PublicKey};

use super::{MAX_EVENT_WIRE, MAX_PARENTS};

const VERSION: u8 = 1;
const HEADER_BYTES: usize = 2 + 32 + 32 + 1;
const SIGNATURE_BYTES: usize = 64;
const SIGN_DOMAIN: &[u8] = b"pathweft/group-event/v1";
const ID_DOMAIN: &[u8] = b"pathweft/group-event-id/v1\0";

pub type EventId = [u8; 32];
pub type GroupId = EventId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventBody {
    Create {
        name: String,
        channel: AppChannel,
        creator_identity: PublicKey,
        nonce: [u8; 16],
    },
    Add {
        identity: PublicKey,
        replaces: Option<NodeId>,
        label: String,
    },
    Remove(NodeId),
    Promote(NodeId),
    Demote(NodeId),
    Leave,
}

impl EventBody {
    fn code(&self) -> u8 {
        match self {
            Self::Create { .. } => 1,
            Self::Add { .. } => 2,
            Self::Remove(_) => 3,
            Self::Promote(_) => 4,
            Self::Demote(_) => 5,
            Self::Leave => 6,
        }
    }

    pub(super) fn class(&self) -> u8 {
        match self {
            Self::Create { .. } => 0,
            Self::Add { .. } | Self::Promote(_) => 1,
            Self::Leave => 2,
            Self::Remove(_) | Self::Demote(_) => 3,
        }
    }

    pub(super) fn restricted_target(&self) -> Option<NodeId> {
        match self {
            Self::Remove(target) | Self::Demote(target) => Some(*target),
            _ => None,
        }
    }

    pub(super) fn admin_only(&self) -> bool {
        matches!(
            self,
            Self::Add { .. } | Self::Remove(_) | Self::Promote(_) | Self::Demote(_)
        )
    }
}

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum EventError {
    #[error("event is shorter than its header and signature")]
    TooShort,
    #[error("event exceeds the wire limit")]
    Oversized,
    #[error("unsupported event version")]
    Version,
    #[error("unknown event type")]
    Type,
    #[error("invalid event length")]
    Length,
    #[error("trailing event bytes")]
    TrailingBytes,
    #[error("too many parents")]
    TooManyParents,
    #[error("create event has parents")]
    CreateWithParents,
    #[error("non-create event has no parents")]
    NoParents,
    #[error("parents must be strictly ascending")]
    ParentOrder,
    #[error("create event must have a zero group ID")]
    CreateGroupId,
    #[error("create author does not match its identity")]
    CreateAuthor,
    #[error("invalid group name")]
    Name,
    #[error("invalid name length")]
    NameLength,
    #[error("invalid app channel")]
    Channel,
    #[error("invalid channel length")]
    ChannelLength,
    #[error("invalid member label")]
    Label,
    #[error("invalid label length")]
    LabelLength,
    #[error("invalid public identity")]
    Identity,
    #[error("could not sign event")]
    Signing,
}

/// Structurally valid event. Resolve it against its group before trusting its signature or effects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    group: GroupId,
    author: NodeId,
    parents: Vec<EventId>,
    body: EventBody,
    added_member: Option<NodeId>,
    id: EventId,
    wire: Vec<u8>,
}

impl Event {
    pub fn sign(
        signer: &Identity,
        group: GroupId,
        parents: &[EventId],
        body: EventBody,
    ) -> Result<Self, EventError> {
        validate_parent_count(body.code(), parents.len())?;
        validate_parents(parents)?;
        validate_create_group(body.code(), group)?;
        let mut message = vec![VERSION, body.code()];
        message.extend_from_slice(&group);
        message.extend_from_slice(&signer.id().0);
        message.push(parents.len() as u8);
        for parent in parents {
            message.extend_from_slice(parent);
        }
        match body {
            EventBody::Create {
                name,
                channel,
                creator_identity,
                nonce,
            } => {
                if !(1..=48).contains(&name.len()) {
                    return Err(EventError::NameLength);
                }
                if !valid_name(&name) {
                    return Err(EventError::Name);
                }
                put_text(&mut message, &name);
                put_text(&mut message, channel.as_str());
                message.extend_from_slice(&creator_identity.to_bytes());
                message.extend_from_slice(&nonce);
            }
            EventBody::Add {
                identity,
                replaces,
                label,
            } => {
                if label.len() > 32 {
                    return Err(EventError::LabelLength);
                }
                if !valid_label(&label) {
                    return Err(EventError::Label);
                }
                message.extend_from_slice(&identity.to_bytes());
                message.extend_from_slice(&replaces.unwrap_or(NodeId([0; 32])).0);
                put_text(&mut message, &label);
            }
            EventBody::Remove(target) | EventBody::Promote(target) | EventBody::Demote(target) => {
                message.extend_from_slice(&target.0);
            }
            EventBody::Leave => {}
        }
        let signature = signer
            .sign(SIGN_DOMAIN, &message)
            .map_err(|_| EventError::Signing)?;
        message.extend_from_slice(&signature);
        Self::decode(&message)
    }

    pub(super) fn decode_proposed_add(message: &[u8]) -> Result<Self, EventError> {
        if message.len() > MAX_EVENT_WIRE - SIGNATURE_BYTES {
            return Err(EventError::Oversized);
        }
        let mut wire = message.to_vec();
        wire.extend_from_slice(&[0; SIGNATURE_BYTES]);
        let event = Self::decode(&wire)?;
        if !matches!(event.body(), EventBody::Add { .. }) {
            return Err(EventError::Type);
        }
        Ok(event)
    }

    pub fn decode(wire: &[u8]) -> Result<Self, EventError> {
        if wire.len() < HEADER_BYTES + SIGNATURE_BYTES {
            return Err(EventError::TooShort);
        }
        if wire.len() > MAX_EVENT_WIRE {
            return Err(EventError::Oversized);
        }
        let message = &wire[..wire.len() - SIGNATURE_BYTES];
        let mut input = message;
        if take::<1>(&mut input)?[0] != VERSION {
            return Err(EventError::Version);
        }
        let code = take::<1>(&mut input)?[0];
        if !(1..=6).contains(&code) {
            return Err(EventError::Type);
        }
        let group = take(&mut input)?;
        let author = NodeId(take(&mut input)?);
        let count = usize::from(take::<1>(&mut input)?[0]);
        validate_parent_count(code, count)?;
        let parents = (0..count)
            .map(|_| take(&mut input))
            .collect::<Result<Vec<_>, _>>()?;
        validate_parents(&parents)?;
        validate_create_group(code, group)?;
        // Check the entire body framing before interpreting any field contents.
        let body = match code {
            1 => {
                let name = take_text(&mut input, 1..=48, EventError::NameLength)?;
                let channel = take_text(
                    &mut input,
                    1..=crate::MAX_CHANNEL_BYTES,
                    EventError::ChannelLength,
                )?;
                let identity = take(&mut input)?;
                let nonce = take(&mut input)?;
                end(input)?;
                let name = std::str::from_utf8(name)
                    .ok()
                    .filter(|name| valid_name(name))
                    .ok_or(EventError::Name)?
                    .to_owned();
                let channel = std::str::from_utf8(channel)
                    .map_err(|_| EventError::Channel)?
                    .parse()
                    .map_err(|_| EventError::Channel)?;
                let creator_identity =
                    PublicKey::from_bytes(&identity).map_err(|_| EventError::Identity)?;
                if author != creator_identity.node_id() {
                    return Err(EventError::CreateAuthor);
                }
                EventBody::Create {
                    name,
                    channel,
                    creator_identity,
                    nonce,
                }
            }
            2 => {
                let identity = take(&mut input)?;
                let replaces = take(&mut input)?;
                let label = take_text(&mut input, 0..=32, EventError::LabelLength)?;
                end(input)?;
                let identity =
                    PublicKey::from_bytes(&identity).map_err(|_| EventError::Identity)?;
                let label = std::str::from_utf8(label)
                    .ok()
                    .filter(|label| valid_label(label))
                    .ok_or(EventError::Label)?
                    .to_owned();
                EventBody::Add {
                    identity,
                    replaces: (replaces != [0; 32]).then_some(NodeId(replaces)),
                    label,
                }
            }
            3..=5 => {
                let target = NodeId(take(&mut input)?);
                end(input)?;
                match code {
                    3 => EventBody::Remove(target),
                    4 => EventBody::Promote(target),
                    _ => EventBody::Demote(target),
                }
            }
            6 => {
                end(input)?;
                EventBody::Leave
            }
            _ => unreachable!(),
        };
        let added_member = match &body {
            EventBody::Add { identity, .. } => Some(identity.node_id()),
            _ => None,
        };
        let mut hash = Sha256::new();
        hash.update(ID_DOMAIN);
        hash.update(message);
        Ok(Self {
            group,
            author,
            parents,
            body,
            added_member,
            id: hash.finalize().into(),
            wire: wire.to_vec(),
        })
    }

    pub fn id(&self) -> EventId {
        self.id
    }

    /// The encoded group field is zero for a create. This returns its effective group instead.
    pub fn group_id(&self) -> GroupId {
        if matches!(self.body, EventBody::Create { .. }) {
            self.id
        } else {
            self.group
        }
    }

    pub fn author(&self) -> NodeId {
        self.author
    }

    pub fn parents(&self) -> &[EventId] {
        &self.parents
    }

    pub fn body(&self) -> &EventBody {
        &self.body
    }

    pub(super) fn added_member(&self) -> Option<NodeId> {
        self.added_member
    }

    pub fn message(&self) -> &[u8] {
        &self.wire[..self.wire.len() - SIGNATURE_BYTES]
    }

    pub fn signature(&self) -> &[u8; 64] {
        self.wire
            .last_chunk()
            .expect("event always includes a signature")
    }

    pub fn wire(&self) -> &[u8] {
        &self.wire
    }

    pub fn verify(&self, key: &PublicKey) -> bool {
        key.node_id() == self.author && key.verify(SIGN_DOMAIN, self.message(), self.signature())
    }
}

fn validate_parent_count(code: u8, count: usize) -> Result<(), EventError> {
    match (code, count) {
        (_, n) if n > MAX_PARENTS => Err(EventError::TooManyParents),
        (1, 1..) => Err(EventError::CreateWithParents),
        (2..=6, 0) => Err(EventError::NoParents),
        _ => Ok(()),
    }
}

fn validate_create_group(code: u8, group: GroupId) -> Result<(), EventError> {
    if code == 1 && group != [0; 32] {
        return Err(EventError::CreateGroupId);
    }
    Ok(())
}

fn validate_parents(parents: &[EventId]) -> Result<(), EventError> {
    if !parents.is_sorted_by(|left, right| left < right) {
        return Err(EventError::ParentOrder);
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    name.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && !name.starts_with(' ')
        && !name.ends_with(' ')
        && !name.contains("  ")
}

fn valid_label(label: &str) -> bool {
    label
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn put_text(output: &mut Vec<u8>, text: &str) {
    output.push(text.len() as u8);
    output.extend_from_slice(text.as_bytes());
}

fn take<const N: usize>(input: &mut &[u8]) -> Result<[u8; N], EventError> {
    let (bytes, remaining) = input.split_first_chunk().ok_or(EventError::Length)?;
    *input = remaining;
    Ok(*bytes)
}

fn take_text<'a>(
    input: &mut &'a [u8],
    range: std::ops::RangeInclusive<usize>,
    invalid_length: EventError,
) -> Result<&'a [u8], EventError> {
    let length = usize::from(take::<1>(input)?[0]);
    if !range.contains(&length) {
        return Err(invalid_length);
    }
    let (bytes, remaining) = input.split_at_checked(length).ok_or(EventError::Length)?;
    *input = remaining;
    Ok(bytes)
}

fn end(input: &[u8]) -> Result<(), EventError> {
    if input.is_empty() {
        Ok(())
    } else {
        Err(EventError::TrailingBytes)
    }
}
