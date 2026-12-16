//! Version 1 signed membership events and deterministic, per-group resolution.
mod bitset;
mod event;
mod message;
mod resolve;
mod view;

pub use event::{Event, EventBody, EventError, EventId, GroupId};
pub use message::{
    GroupMessage, Header, HeaderBody, Item, LogTip, MAX_GROUP_TEXT_BYTES, MAX_HEADER_BYTES,
    MAX_LOG_TIPS, MAX_MESSAGE_WIRE, MAX_SEEN, MAX_SIGNED_BYTES, MESSAGE_VERSION, MessageError,
    MessageFingerprint, MessageId, Retract, SALT_BYTES, SIGNATURE_BYTES, Signed, Stub, check_text,
    peek_author, text_commitment,
};
pub use resolve::{
    Conflict, Member, Rejection, RemovalReason, Report, Resolution, Resolver, Role,
    preview_invitation_add, resolve,
};
pub use view::{
    History, MAX_TIP_TRIALS, MembershipView, RetractAuthority, TipSelection, TipsError, ViewError,
    retract_authority, view_of,
};

pub const MAX_MEMBERS: usize = 25;
pub const MAX_PARENTS: usize = 8;
pub const MAX_EVENT_WIRE: usize = 520;
pub const MAX_EVENTS: usize = 1024;
pub const MAX_AUTHOR_EVENTS: usize = 255;
pub const RESTRICTION_RESERVE_START: usize = 992;

#[cfg(test)]
mod message_tests;
#[cfg(test)]
mod tests;
