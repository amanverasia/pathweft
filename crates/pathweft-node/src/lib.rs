//! Shared desktop/Android TCP node service and private local control protocol.
#![recursion_limit = "256"]
mod apps;
mod blocks;
mod chat_extras;
mod feednet;
pub mod feeds;
#[cfg(fuzzing)]
pub mod fuzz_api;
mod groups;
mod history;
mod inbox;
// The item store's API is built ahead of step P4, which connects it.
pub mod internet;
#[allow(dead_code)]
pub(crate) mod items;
mod mailbox;
mod node;
mod outbox;
#[allow(dead_code)] // used from step 3
mod pages;
mod protected;
mod sessions;
#[cfg(test)]
mod size_bounds;
pub mod storage;
#[cfg(test)]
mod test_ports;
mod text_split;
pub mod wire;
pub use apps::{
    APP_FEATURES, APP_PROTOCOL_STATUS, APP_PROTOCOL_VERSION, AppOperation, AppPass, AppRequest,
    MAX_CONTACTS_PER_APP,
};
pub use blocks::BlockList;
pub use feednet::{FeedsConfig, MAX_NEIGHBOURS, PublishKind};
pub use mailbox::{
    ContactLabel, DEFAULT_IDLE_REMOVAL_MS, DEFAULT_INVITE_LABELS, DEFAULT_INVITE_TTL_MS,
    DEFAULT_WAIT_MS, DropTarget, IDLE_REMOVAL_START_GRACE_MS, MAX_IDLE_REMOVAL_MS,
    MAX_INVITE_LABELS, MAX_INVITE_TTL_MS, MAX_WAIT_MS, MIN_IDLE_REMOVAL_MS, MIN_INVITE_TTL_MS,
    MailboxConfig, MailboxRelay, MailboxRoute, PickupConfig, stopped_contact_labels,
    stopped_prepare_ordering, stopped_queue_label_removal,
};
pub use node::{
    APP_NO_GROUPS_PERMISSION, Config, DiscoveryLink, DiscoveryLinkKind, Node, Route, run,
    run_with_app_access,
};
// iroh trial (D-97/D-98): step 2 implements DirectRunner in its own crate.
pub use node::direct_check::{
    DirectMeasured, DirectNetKind, DirectNetworkFacts, DirectOperator, DirectPath, DirectProgress,
    DirectReadySignal, DirectRunRequest, DirectRunner, DirectRunnerOutcome, DirectStage,
    DirectVerdict,
};
pub use outbox::stopped_cancel_waiting_for_contact;
// delivery check (D-94) and testing telemetry (D-118)
pub use node::check::{
    CHECK_SERVER, DeviceValues, TelemetryCrashInput, TelemetryDeviceInput, TelemetryExitInput,
    TelemetryHandle, TelemetryHealthInput, TelemetryInput, TelemetryMarkInput,
    TelemetryMilestonesInput, TelemetryPermsInput, TelemetryRadiosInput, TelemetrySwitchesInput,
    check_keygen, check_open_report, tester_display,
};
use pathweft_core::{AppChannel, NodeId, PublicKey};
pub use protected::{AdapterAttach, AdapterRole, AdapterTransport};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{net::SocketAddr, path::PathBuf, sync::Arc};
use uuid::Uuid;

pub type EventSink = Arc<dyn Fn(Value) + Send + Sync>;

/// The original a reply answers, as the owner's screens name it (contract in
/// `docs/replies-node-contract.md`): the inner message id and whether this phone's owner
/// wrote the original. Owner requests only; no app can send or see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplyTarget {
    pub to: Uuid,
    pub mine: bool,
}

/// E-121: where a scanned/pasted code came from. Only a camera scan may start local PWP1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairSource {
    Camera,
    Paste,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Everything about the network for one screen (D-56): who can be reached and how, since when,
    /// and what happened lately. While requests with `watching` come in, the node also looks for
    /// contacts without a path. For the next page pass `next_after` as `after` (older callers
    /// use `start`). With `contact` the reply holds only that person's row (none for a blocked
    /// person or somebody who is no contact), and with
    /// `watching` the node looks only for that person: their chat or their page is open.
    Network {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contact: Option<NodeId>,
        #[serde(default)]
        watching: bool,
        #[serde(default)]
        start: usize,
    },
    /// The other members of a group and whether each of them is in reach now (D-56), for a chat
    /// that shows one dot per member. Nobody is looked for because of it. Owner only.
    GroupReach {
        group: NodeId,
    },
    GroupInvite {
        group: NodeId,
        contact: Option<NodeId>,
        card: Option<String>,
        label: String,
        via: Option<SocketAddr>,
        lifetime_ms: Option<u64>,
    },
    GroupInviteImport {
        reference: String,
        via: Option<SocketAddr>,
    },
    GroupInvitations,
    GroupInviteAccept {
        group: NodeId,
        offer: Uuid,
        /// Optional exact add event ID shown to the owner; refused if it changed before signing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        add_event_id: Option<String>,
    },
    GroupInviteDecline {
        group: NodeId,
        offer: Uuid,
    },
    GroupCreate {
        name: String,
        channel: AppChannel,
    },
    GroupList {
        #[serde(default)]
        start: usize,
    },
    GroupShow {
        group: NodeId,
        #[serde(default)]
        start: usize,
    },
    GroupAdd {
        group: NodeId,
        contact: NodeId,
        label: String,
    },
    GroupReplace {
        group: NodeId,
        old: NodeId,
        new_card: String,
    },
    GroupRemove {
        group: NodeId,
        member: NodeId,
    },
    GroupPromote {
        group: NodeId,
        member: NodeId,
    },
    GroupDemote {
        group: NodeId,
        member: NodeId,
    },
    GroupLeave {
        group: NodeId,
    },
    GroupExport {
        group: NodeId,
        #[serde(default)]
        start: usize,
    },
    GroupIngest {
        group: NodeId,
        contact: NodeId,
        events: Vec<String>,
    },
    /// Owner repair import of one to three exported signed copies into a group this node already
    /// keeps (E-7 part 2c, step 5). It names no contact and opens no network path.
    GroupRepairImport {
        group: NodeId,
        events: Vec<String>,
    },
    /// The replacement identities the owner may decide about: in one group, or in every group.
    GroupKeys {
        #[serde(default)]
        group: Option<NodeId>,
        #[serde(default)]
        start: usize,
    },
    /// Approve one exact introduction: this group, this old ID, this new ID and this add event.
    GroupKeyApprove {
        group: NodeId,
        old: NodeId,
        new: NodeId,
        event: String,
    },
    /// Reject one exact introduction. The rejection is kept and is not asked again.
    GroupKeyReject {
        group: NodeId,
        old: NodeId,
        new: NodeId,
        event: String,
    },
    /// Send a text to the group's other members (E-7 group messages, step 3a). `lifetime_ms` is
    /// 1 s to 7 days (default 24 h), `hops` 1 to 8 (default 8).
    GroupMessageSend {
        group: NodeId,
        text: String,
        #[serde(default)]
        lifetime_ms: Option<u64>,
        #[serde(default)]
        hops: Option<u8>,
    },
    /// Retract a message by its ID (the author's own, or any as an admin).
    GroupMessageRetract {
        group: NodeId,
        target: String,
        #[serde(default)]
        lifetime_ms: Option<u64>,
        #[serde(default)]
        hops: Option<u8>,
    },
    /// The group's messages, a page at a time. Retracted and hidden text is never shown.
    GroupMessages {
        group: NodeId,
        #[serde(default)]
        start: usize,
    },
    /// The group outbox with per-member delivery state and reasons.
    GroupMessageOutbox {
        #[serde(default)]
        group: Option<NodeId>,
        #[serde(default)]
        start: usize,
    },
    /// Cancel the copies of one record that were never written.
    GroupMessageCancel {
        group: NodeId,
        message: String,
    },
    /// Forget one outbox record: stop chasing its copies and free its place.
    GroupMessageForget {
        group: NodeId,
        message: String,
    },
    /// Remove one local text and stop retries, keeping its signed header.
    GroupMessageForgetText {
        group: NodeId,
        message: String,
    },
    /// Delete this group's file and its saved decisions and reservation marks, and free its
    /// place. Refused while an operation on that group is running. Owner socket only.
    GroupForget {
        group: NodeId,
    },
    /// Where to reach a group-only member for one group (E-7 part 2c, step 3). The peer must be a
    /// current member and not a pinned contact. Kept in memory only.
    GroupRoute {
        group: NodeId,
        peer: NodeId,
        via: std::net::SocketAddr,
    },
    /// Inspect one scoped route and its session.
    GroupRouteStatus {
        group: NodeId,
        peer: NodeId,
    },
    /// Remove that route.
    GroupRouteClear {
        group: NodeId,
        peer: NodeId,
    },
    Send {
        to: NodeId,
        message: String,
        timeout_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<AppChannel>,
        /// Step R4: the original this text answers (owner only; with a channel an app text
        /// never carries it). The link goes out only to a version-3 contact; this phone
        /// always keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<ReplyTarget>,
    },
    Queue {
        to: NodeId,
        message: String,
        ttl_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<AppChannel>,
        /// Step R4: see `Send`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<ReplyTarget>,
    },
    QueueMailbox {
        to: NodeId,
        message: String,
        relay: MailboxRelay,
        label: Uuid,
        #[serde(default = "mailbox::default_wait")]
        ttl_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<AppChannel>,
        /// Step R4: see `Send`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<ReplyTarget>,
    },
    RegisterMailbox {
        label: Uuid,
        public_key: PublicKey,
    },
    Outbox,
    /// Hello-key state per contact (counts and ids only; never a secret). Empty with
    /// `forward_secrecy` off.
    Sessions,
    /// Enable or disable per-contact strict restart approval (slice 4b-2, fail-closed durable
    /// store). Turning it off clears any outstanding restart request for that contact.
    SetStrictRestart {
        contact: NodeId,
        strict: bool,
    },
    /// Approve a contact's pending strict restart request so the next delivery of that chain is
    /// accepted as a pending session (promotion still requires cryptographic proof).
    /// `received_ms` names the request the owner was shown (the `received_ms` of the contact's
    /// `restart_request` in `sessions`); if a newer request has replaced it, nothing changes and
    /// an error is returned.
    ApproveRestart {
        contact: NodeId,
        received_ms: u64,
    },
    /// Reject a contact's pending strict restart request silently (records its ephemeral key in
    /// `refused_eks` and clears the request; never sends a reset). `received_ms` as for
    /// `ApproveRestart`.
    RejectRestart {
        contact: NodeId,
        received_ms: u64,
    },
    /// Decide one strict restart identified by its group, peer and request time.
    GroupRestartDecision {
        group: NodeId,
        peer: NodeId,
        received_ms: u64,
        approve: bool,
    },
    Inbox {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<AppChannel>,
    },
    InboxRead {
        message_id: Uuid,
        /// The sender, needed only when two senders used this message id (S-21).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<AppChannel>,
    },
    InboxForget {
        message_id: Uuid,
        /// The sender, needed only when two senders used this message id (S-21).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<AppChannel>,
    },
    /// Deletes every message of one app channel (the app was uninstalled; E-15).
    InboxForgetApp {
        channel: AppChannel,
    },
    /// Erases the stored message text of every group of one app channel and stops its waiting
    /// copies (the app was uninstalled; D-17). Membership, signed headers and retractions stay.
    GroupForgetApp {
        channel: AppChannel,
    },
    /// Cancels the waiting outbox entries of one app channel (the app was revoked or uninstalled;
    /// D-16). Android calls it for a revoke made in its own screen and for an uninstall.
    OutboxCancelApp {
        channel: AppChannel,
    },
    AppList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<Uuid>,
    },
    AppApprove {
        request_id: Uuid,
        contacts: Vec<NodeId>,
    },
    /// Set or clear the groups permission of an approved app (D-39). It leaves the contacts alone.
    AppGroups {
        request_id: Uuid,
        enabled: bool,
    },
    AppRevoke {
        request_id: Uuid,
    },
    Cancel {
        message_id: Uuid,
    },
    Forget {
        message_id: Uuid,
    },
    Status,
    Relay {
        enabled: bool,
    },
    Route {
        to: NodeId,
        via: SocketAddr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_peer: Option<PublicKey>,
    },
    /// Pin another endpoint's public key on a running node (in memory, like `route`).
    AddContact {
        public_key: PublicKey,
    },
    /// Block a contact: drop their incoming messages with no receipt (persisted across restarts).
    ContactBlock {
        contact: NodeId,
    },
    /// Remove a contact from the block list.
    ContactUnblock {
        contact: NodeId,
    },
    /// List blocked contact node IDs.
    ContactBlocks,
    /// The owner deleted this contact (D-62): everything that still waits for them in the outbox is
    /// cancelled, also an app's messages, hellos and resets (the group's own membership copies
    /// stay with the group), and open invitations to or from them close. Once they are no contact
    /// any more, the deposit label they had on this node's own mailbox is revoked as for a block.
    /// Nothing is sent to them. Their chat is deleted separately (Android's `personal_forget`).
    ContactForget {
        contact: NodeId,
    },
    /// Report a neighbour address as reachable (needs discovery enabled).
    LinkUp {
        address: SocketAddr,
        kind: DiscoveryLinkKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_peer: Option<PublicKey>,
    },
    /// Report a neighbour address as gone.
    LinkDown {
        address: SocketAddr,
    },
    /// E-18: find neighbours on one local network (needs discovery and Protected Links). The host
    /// names the network's IPv4 address with its prefix, such as `192.168.1.20/24`, and only a
    /// Wi-Fi or Ethernet network, never mobile data or a VPN. Without `interface` it stops, and the
    /// links it found go. `port` is the announcement port, the same on every device (default 47180).
    Lan {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interface: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
    },
    /// Create a feed key and counter in this node's feed directory.
    FeedNew {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Return this node's feed ID and feed card.
    FeedCard,
    /// Follow a feed from its card text (needs `feeds` configured).
    FeedFollow {
        card: String,
    },
    /// Stop following a feed by its 64-hex key and forget its held items.
    FeedUnfollow {
        key: String,
    },
    /// Publish a post, correction or retraction from this node's feed key.
    FeedPublish {
        #[serde(default)]
        kind: PublishKind,
        #[serde(default)]
        target: u64,
        #[serde(default)]
        text: String,
        /// Handoffs the post may make, 1 to 3. Default 3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hops: Option<u8>,
        /// Signed lifetime in milliseconds. Default by kind.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lifetime_ms: Option<u64>,
    },
    /// Verify and store one post given as hex, without forwarding it.
    FeedIngest {
        hex: String,
    },
    /// List followed feeds.
    FeedList,
    /// Show the visible posts of one followed feed.
    FeedRead {
        key: String,
    },
    /// Create a single-use mailbox invite on a relay node.
    MailboxInviteNew {
        #[serde(default)]
        max_labels: Option<u8>,
        #[serde(default)]
        ttl_ms: Option<u64>,
        #[serde(default)]
        no_expiry: bool,
        #[serde(default)]
        max_wait_ms: Option<u64>,
        #[serde(default)]
        address: Option<SocketAddr>,
        #[serde(default)]
        note: Option<String>,
    },
    /// List active (unredeemed, unexpired) mailbox invites on a relay node.
    MailboxInviteList,
    /// Revoke one or all unused mailbox invites on a relay node.
    MailboxInviteRevoke {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        all: bool,
    },
    /// List active mailbox accounts registered on a relay node.
    MailboxAccountsList,
    /// Revoke one mailbox account and purge all of its labels and stored copies.
    MailboxAccountsRevoke {
        #[serde(default)]
        public_key: Option<PublicKey>,
        #[serde(default)]
        invite_id: Option<String>,
    },
    /// Redeem a mailbox invite card from a pickup/client node.
    MailboxRedeem {
        card: String,
        #[serde(default)]
        labels: Vec<Uuid>,
        /// Which of `labels` were issued to which contact (mapping M1). Each label must be one of
        /// `labels`. Recorded in the node once the redeem succeeded.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        contact_labels: Vec<ContactLabel>,
        #[serde(default)]
        identity: Option<PathBuf>,
    },
    /// Register an additional pickup label on the active pinned mailbox account. With `contact`,
    /// the label is the one issued to that contact and the node remembers it: blocking the contact
    /// then removes it (a blocked or already-labelled contact is refused).
    MailboxAddLabel {
        #[serde(default)]
        label: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contact: Option<NodeId>,
    },
    /// List the deposit label issued to each contact on this node's own mailbox, and the labels
    /// waiting to be removed at the relay.
    MailboxContactLabels,
    /// Hand the node a contact-to-label map that Android kept itself before this version (a one-off
    /// move). Only entries that match the account's current labels are taken; the rest are skipped.
    MailboxImportContactLabels {
        labels: Vec<ContactLabel>,
    },
    /// Set where this node leaves mail for `contact` when it cannot be delivered directly (mapping
    /// M2): the relay mailbox the contact gave us and the deposit label they gave us for it. The
    /// node then drops waiting messages there by itself; apps never see either value.
    MailboxDropSet {
        contact: NodeId,
        relay: MailboxRelay,
        label: Uuid,
    },
    /// Forget where mail for `contact` is left.
    MailboxDropClear {
        contact: NodeId,
    },
    /// Lift the owner's override and use verified contact updates.
    MailboxDropAutomatic {
        contact: NodeId,
    },
    /// Use manual drop-off after known ordering-state loss.
    MailboxDropManualOnly {
        contact: NodeId,
    },
    /// Inspect one contact's effective target and latest outbound update.
    MailboxDropStatus {
        contact: NodeId,
    },
    /// Retry the latest unconfirmed outbound update with its original ID and sequence.
    MailboxDropRetry {
        contact: NodeId,
    },
    /// List the drop-off mailbox set for each contact, one page at a time (ordered by contact; a
    /// full list does not fit one reply). `start` is the first contact to include, `None` for the
    /// first page; the reply's `next` is the `start` of the following page, or null at the end.
    MailboxDrops {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<NodeId>,
    },
    /// Remove a pickup label and its relay copies from the active pinned mailbox account.
    MailboxRemoveLabel {
        label: Uuid,
    },
    /// Reconcile and list active pickup labels from the pinned mailbox relay.
    MailboxListLabels,
    /// Leave the redeemed (or half-redeemed) mailbox account: forget it locally at once (pickup
    /// stops, the client state and the default mailbox key are deleted), then remove its labels at
    /// the relay where that succeeds within a short time. A mailbox set in the settings file
    /// (`pickup`) is refused: remove it there.
    MailboxLeave,
    /// What item kinds this node sends and whether a chat can take one now
    /// (docs/items-node-contract.md). Owner only; never through an app.
    ItemCanSend {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contact: Option<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<NodeId>,
        kind: String,
    },
    /// One chat's items, newest first (docs/items-node-contract.md). Owner only.
    ItemList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contact: Option<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<NodeId>,
        #[serde(default)]
        start: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// The per-member state of one own group item. Owner only.
    ItemRecipients {
        id: Uuid,
    },
    /// Part of one item's bytes (thumbnail or data), base64. Owner only.
    ItemRead {
        id: Uuid,
        part: String,
        #[serde(default)]
        offset: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<usize>,
    },
    /// Send one own failed item again, with fresh transfer ids and keys. Owner only.
    ItemRetry {
        id: Uuid,
    },
    /// Delete one item from this phone. Owner only.
    ItemDelete {
        id: Uuid,
    },
    /// Delete every item, or every item of one kind. Owner only.
    ItemDeleteAll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
    },
    /// Item space used and left. Owner only; answering changes nothing.
    ItemSpace,
    /// The current item revision. Owner only; answering changes nothing.
    ItemRevision,
    /// Publish a live page as its author (docs/pages-design.md C). Owner only.
    PagePublish {
        #[serde(default)]
        label: String,
        title: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        end_ms: u64,
        html: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contact: Option<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<NodeId>,
        /// Publish for all contacts: absent = keep, a new page starts unshared.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        share: Option<bool>,
    },
    /// Mark or unmark an own live page for contacts. Owner only.
    PageShare {
        #[serde(default)]
        label: String,
        on: bool,
    },
    /// One contact's page list (received shelf), with local copies. Owner only.
    PageShelf {
        contact: NodeId,
    },
    /// Ask a contact's phone for its list, and optionally one page newer than held. Owner only.
    PageVisit {
        contact: NodeId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Report whether this phone is on Wi-Fi that is not metered, for loading contacts' pages
    /// ahead (D-152). Owner only; absent or unknown counts as not unmetered.
    PageNetwork {
        unmetered: bool,
    },
    /// Take down an own page with a higher-version gone header. Owner only.
    PageTakeDown {
        #[serde(default)]
        label: String,
    },
    /// Pass a stored page on unchanged to one chat. Owner only.
    PageSend {
        page_key: String,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contact: Option<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<NodeId>,
    },
    /// One stored page and its plain HTML. Owner only.
    PageRead {
        page_key: String,
        label: String,
    },
    /// Stored pages, newest first. Owner only.
    PageList {
        #[serde(default)]
        start: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// Delete one stored page here only (never a take-down). Owner only.
    PageDelete {
        page_key: String,
        label: String,
    },
    /// Block an author by page key (all their labels, later offers dropped). Owner only.
    PageBlock {
        page_key: String,
    },
    /// Lift a page-key block (deleted pages are not restored). Owner only.
    PageUnblock {
        page_key: String,
    },
    /// Blocked page keys only. Owner only.
    PageBlocks {},
    /// Page space used and left. Owner only.
    PageSpace {},
    /// The current page revision. Owner only.
    PageRevision {},
    /// Facts for a report about one page. Owner only.
    PageReportText {
        page_key: String,
        label: String,
    },
    /// Nearby public channel (docs/nearby-node-contract.md). Owner commands only: the app
    /// operations (`AppOperation`) have no Nearby variant, so another app can never use them.
    NearbyStatus,
    NearbyRead {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u64>,
    },
    NearbyMarkRead {
        seq: u64,
    },
    NearbySetName {
        name: String,
    },
    /// Take effect while running (9): the start-of-process value must not win
    /// over a later host change (travel, DST) for ever.
    NearbySetUtcOffset {
        utc_offset_secs: i32,
    },
    NearbySeenNewDay,
    NearbySend {
        text: String,
    },
    NearbyBlock {
        author: String,
    },
    NearbyUnblock {
        author: String,
    },
    NearbyBlocked,
    NearbyReportText {
        id: String,
    },
    /// Ask to chat (docs/ask-to-chat-contract.md). Owner commands only; never in `AppOperation`.
    NearbyAsk {
        author: String,
    },
    NearbyAsks,
    NearbyAskAnswer {
        id: String,
        answer: NearbyAskAnswerKind,
    },
    NearbyAskSaved {
        id: String,
    },
    NearbyAskDismiss {
        id: String,
    },
    NearbyAskReportText {
        id: String,
    },
    NearbySetAsksAllowed {
        on: bool,
    },
    /// E-121: set the person's own card name used for pairing codes, links, requests and
    /// challenges. Kept in memory only; the app sets it after every node start and on change.
    PairSetOwnName {
        name: String,
    },
    /// E-121: create a fresh on-screen pairing QR. With `internet_invite`, register that signed
    /// `InternetInvite` link as the on-screen invite; otherwise mint a nearby-only invite.
    PairQrCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        internet_invite: Option<String>,
    },
    /// E-121: scan/paste a person's code and start local PWP1 pairing (or classify a legacy one).
    PairScan {
        text: String,
        source: PairSource,
        /// `Some(true|false)` when the switch was shown and set; `None` (omitted/null) when a
        /// repair/re-scan of a saved contact did not show it (leave internet settings unchanged).
        #[serde(default)]
        also_internet: Option<bool>,
    },
    /// E-121: current local pairing state (QR, challenge awaiting typed digits, outgoing pending,
    /// Finishing records). `qr_visible` extends the QR foreground window only when true.
    PairStatus {
        #[serde(default)]
        qr_visible: bool,
    },
    /// E-121: confirm Phone B's locked session with the typed 6 digits and internet switch state.
    PairDecide {
        session_id: String,
        digits: String,
        #[serde(default)]
        also_internet: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// E-121: cancel one target: a session, a scanned invite, or `qr: true` to close the screen's QR.
    PairCancel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invite_id: Option<String>,
        #[serde(default)]
        qr: bool,
    },
    /// E-121: owner saved/acknowledged all local records of exactly this key.
    PairSaved {
        public_key: PublicKey,
    },
    /// E-121 far-apart: mint a fresh remote-only 24 h share link (never accepted over PWP1).
    PairShareLinkCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// E-121 far-apart: list PendingInternetOut, ReadyToFinishInternet and FinishingInternet rows.
    InternetPendingOutgoing,
    /// E-121 far-apart: confirm the 30-digit comparison and finish ReadyToFinishInternet.
    InternetPendingFinish {
        public_key: PublicKey,
    },
    /// E-121 far-apart: cancel PendingInternetOut or ReadyToFinishInternet (tombstone).
    InternetPendingCancel {
        public_key: PublicKey,
    },
}

/// The person's answer to an incoming Ask-to-chat request (`docs/ask-to-chat-contract.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NearbyAskAnswerKind {
    Yes,
    NotNow,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
impl Response {
    pub fn success(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }
    pub fn failure(error: impl std::fmt::Display) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(error.to_string()),
        }
    }
}
