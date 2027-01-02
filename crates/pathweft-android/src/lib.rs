//! Small JNI boundary; desktop and Android host the same node implementation.
use anyhow::{Context, Result, bail, ensure};
use jni::{
    JNIEnv,
    objects::{JClass, JString},
    sys::jstring,
};
use pathweft_core::{
    AppChannel, ContactCard, Identity, InviteCard, NodeId, PublicKey, verification_code,
};
#[cfg(test)]
use pathweft_node::DirectRunner;
use pathweft_node::{
    AppOperation, BlockList, Config, DeviceValues, DiscoveryLink, FeedsConfig, MailboxRelay,
    MailboxRoute, Node, PickupConfig, Request, Response, Route, TelemetryInput, storage,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};
use tokio::runtime::{Builder, Runtime};
use uuid::Uuid;

// iroh trial (D-97)
mod direct;
mod internet;
mod internet_settings;
#[cfg(test)]
mod internet_tests;
mod pair;
#[cfg(test)]
mod pair_tests;

const EVENT_CAPACITY: usize = 64;
/// The channel of the built-in chat, `AppAccessProtocol.CHAT_CHANNEL` in Kotlin.
const CHAT_CHANNEL: &str = "com.pathweft.app";
const MAILBOX_KEY_FILE: &str = "mailbox.key";
const ADAPTER_SOCKET_FILE: &str = "adapter.sock";
const FEEDS_DIRECTORY: &str = "feeds";
const FEED_SYNC_INTERVAL_SECS: u64 = 300;

/// Separate bounded rings keep chat arrivals and actionable invitations from being evicted by bursts of
/// session/discovery/relay events before Kotlin polls them, while preserving chronological order.
#[derive(Default)]
struct EventBuffer {
    next_seq: u64,
    texts: VecDeque<(u64, Value)>,
    others: VecDeque<(u64, Value)>,
}

impl EventBuffer {
    fn push(&mut self, value: Value) {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let chat = matches!(
            value.get("event").and_then(Value::as_str),
            Some(
                "text_received"
                    | "group_message_received"
                    | "group_invitation_ready"
                    | "nearby_ask_agreed"
                    | "item_received",
            )
        );
        let target = if chat {
            &mut self.texts
        } else {
            &mut self.others
        };
        if target.len() == EVENT_CAPACITY {
            target.pop_front();
        }
        target.push_back((seq, value));
    }

    fn clear(&mut self) {
        self.next_seq = 0;
        self.texts.clear();
        self.others.clear();
    }

    fn drain(&mut self) -> Vec<Value> {
        let mut out = Vec::with_capacity(self.texts.len() + self.others.len());
        while !self.texts.is_empty() || !self.others.is_empty() {
            let take_text = match (self.texts.front(), self.others.front()) {
                (Some((ts, _)), Some((os, _))) => ts <= os,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => unreachable!(),
            };
            let item = if take_text {
                self.texts.pop_front()
            } else {
                self.others.pop_front()
            };
            if let Some((_, value)) = item {
                out.push(value);
            }
        }
        out
    }
}

fn default_name() -> String {
    "Android".into()
}
fn default_listen() -> std::net::SocketAddr {
    "0.0.0.0:0".parse().unwrap()
}
/// A phone runs on its battery. So a path through a device with a power supply is better, and the
/// length of a path through phones can be told from its cost (D-56).
fn default_powered() -> bool {
    false
}
/// E-41/E-42/D-49: these settings are on unless the saved settings say `false`. A saved `false`
/// (the app writes the owner's explicit choice) is kept.
fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    #[serde(default = "default_name")]
    name: String,
    #[serde(default = "default_listen")]
    listen: std::net::SocketAddr,
    /// Read so that saved settings still load, and ignored: an Android phone always passes
    /// messages on (D-108), also one whose owner had switched that off.
    #[serde(default, rename = "relay")]
    _relay: serde::de::IgnoredAny,
    /// delivery check (D-94): the phone as it is now. The app adds this to every start; it is
    /// never part of the saved settings.
    #[serde(default)]
    check_device: Option<DeviceValues>,
    #[serde(default)]
    contacts: Vec<PublicKey>,
    #[serde(default)]
    routes: Vec<Route>,
    #[serde(default)]
    links: Vec<DiscoveryLink>,
    /// "Find routes automatically": runs discovery even with no static links. On unless the
    /// saved settings say `false` (D-49).
    #[serde(default = "default_true")]
    discovery: bool,
    #[serde(default = "default_powered")]
    powered: bool,
    /// Read so that saved settings still load, and ignored: Protected Links is the only mode (E-132).
    #[serde(default, rename = "protected_links")]
    _protected_links: serde::de::IgnoredAny,
    /// Experimental forward secrecy (E-42): on unless the saved settings say `false`.
    #[serde(default = "default_true")]
    forward_secrecy: bool,
    /// Nearby public channel: off unless the saved settings say `true`. The one switch
    /// for the feature; the app only starts passing `"nearby": true` when it is released.
    #[serde(default)]
    nearby: bool,
    /// Host UTC offset in seconds for Nearby day keys (B9): recorded on the node even
    /// when the delivery check (and with it `check_device`) is off.
    #[serde(default)]
    utc_offset_secs: Option<i32>,
    #[serde(default)]
    mailbox_client: Option<MailboxClient>,
    #[serde(default)]
    feeds: FeedsSettings,
    /// delivery check (D-94): an injected owner public key (128 hex), for tests only; the app
    /// never sends it, so production uses the public key built into the node.
    #[serde(default)]
    check_owner_key: Option<String>,
}

/// The only feed options an app can set. The directory, the trusted clock and
/// the serving switch are fixed by `Settings::config`: a phone keeps a private
/// feed store, never serves catch-up, and catches up only from relays its owner
/// chose. Counts and duplicates are checked by the node's own validation.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FeedsSettings {
    #[serde(default)]
    sync_from: Vec<std::net::SocketAddr>,
    #[serde(default)]
    neighbours: Vec<std::net::SocketAddr>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MailboxClient {
    relay: MailboxRelay,
    #[serde(default)]
    pickup_labels: Vec<Uuid>,
}

impl Settings {
    fn config(self, directory: &Path) -> Config {
        let mut pickup = None;
        let mut mailbox_route = None;
        if let Some(client) = self.mailbox_client {
            let key = directory.join(MAILBOX_KEY_FILE);
            if client.relay.address.is_none() {
                mailbox_route = Some(MailboxRoute {
                    relay_key: client.relay.public_key,
                    identity: key.clone(),
                });
            }
            if !client.pickup_labels.is_empty() {
                pickup = Some(PickupConfig {
                    relay: client.relay,
                    identity: key,
                    labels: client.pickup_labels,
                });
            }
        }
        Config {
            name: self.name,
            identity: directory.join("identity.key"),
            control_socket: directory.join("control.sock"),
            listen: self.listen,
            relay: true,
            contacts: self.contacts,
            routes: self.routes,
            links: self.links,
            discovery: self.discovery,
            powered: self.powered,
            mailbox: None,
            pickup,
            mailbox_route,
            mailbox_route_contacts: Vec::new(),
            feeds: Some(FeedsConfig {
                dir: directory.join(FEEDS_DIRECTORY),
                neighbours: self.feeds.neighbours,
                // Phones are personal devices with a trusted wall clock; items survive restarts.
                trusted_wall_clock: true,
                // Personal devices never answer catch-up and give uniform push replies.
                serve_neighbours: false,
                sync_from: self.feeds.sync_from,
                sync_interval_secs: FEED_SYNC_INTERVAL_SECS,
            }),
            // Experimental until the outside review (S-5). Kotlin hides `kind: hello` and
            // `kind: reset` outbox entries (`SavedMessages.parseOutgoing`).
            forward_secrecy: self.forward_secrecy,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: Some(directory.join(ADAPTER_SOCKET_FILE)),
            nearby: self.nearby,
        }
    }
}

struct Host {
    internet: Option<internet::InternetHost>,
    runtime: Runtime,
    node: Node,
    /// The start settings point the node at the mailbox key (a configured pickup or discovery
    /// route), so leaving a redeemed mailbox must keep the key file.
    settings_use_mailbox_key: bool,
    /// Bridge-side pairing state: the on-screen internet code and its close clock.
    pair: pair::PairTracker,
}

#[derive(Default)]
struct Bridge {
    network: Option<internet::NetworkFacts>,
    internet_limits: Arc<Mutex<internet::Limits>>,
    host: Option<Host>,
    events: Arc<Mutex<EventBuffer>>,
    /// Test only: opt in to the internet-groups features (D-87 keeps them off in production).
    #[cfg(test)]
    internet_groups: bool,
    /// iroh trial (D-97), test only: the runner handed to the node at start
    /// instead of the process-wide one (`direct::runner_for`).
    #[cfg(test)]
    direct_runner: Option<Arc<dyn DirectRunner>>,
    /// Test only (T3): hand the node no runner at start at all.
    #[cfg(test)]
    direct_runner_absent: bool,
    /// Test only: fixed wall clock in Unix milliseconds for pairing backoff/close tests.
    #[cfg(test)]
    pair_clock_ms: Option<u64>,
}

fn identity(directory: &Path) -> Result<Identity> {
    saved_identity(directory, "identity.key")
}

fn saved_identity(directory: &Path, filename: &str) -> Result<Identity> {
    ensure!(
        directory.is_absolute(),
        "app state directory must be absolute"
    );
    storage::private_directory(directory)?;
    let path = directory.join(filename);
    if !path.exists() {
        storage::save_identity(&path, &Identity::generate()?)?;
    }
    storage::load_identity(&path)
}

impl Bridge {
    /// Test only: turn the internet-groups features on before the node starts.
    #[cfg(test)]
    fn internet_groups(&mut self, on: bool) {
        self.internet_groups = on;
    }

    /// What `InternetHost::start` needs for the internet-groups opt-in.
    #[cfg(test)]
    fn groups_opt_in(&self) -> internet::Groups {
        self.internet_groups
    }
    #[cfg(not(test))]
    fn groups_opt_in(&self) -> internet::Groups {
        internet::Groups
    }

    /// Test only: hold internet membership summary starts (design A7).
    #[cfg(test)]
    fn hold_internet_starts(&self, hold: bool) {
        self.host
            .as_ref()
            .expect("node is stopped")
            .node
            .hold_internet_starts(hold);
    }

    /// Test only: cancel the group control rows queued by local membership writes.
    #[cfg(test)]
    fn cancel_group_logs(&self) -> usize {
        self.host
            .as_ref()
            .expect("node is stopped")
            .node
            .cancel_group_logs_for_test()
            .unwrap()
    }

    fn pair_now_ms(&self) -> u64 {
        #[cfg(test)]
        if let Some(ms) = self.pair_clock_ms {
            return ms;
        }
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    fn dispatch(&mut self, directory: &Path, operation: &str, payload: &str) -> Result<Response> {
        if operation.starts_with("pair_") {
            return Ok(pair::dispatch(self, directory, operation, payload));
        }
        if operation.starts_with("internet_") {
            let mut answer = internet::dispatch(self, directory, operation, payload);
            // iroh trial (D-97): only these three change the network, the
            // internet-chat switch or the mobile-data switch, so only they
            // push fresh direct facts. `internet_status` is polled and
            // must never push.
            if matches!(
                operation,
                "internet_network"
                    | "internet_configure"
                    | "internet_reset"
                    | "internet_default_on"
            ) {
                self.direct_push_facts(directory);
            }
            // iroh trial (D-97): the network report's answer says whether the
            // trial is on; only then does the app read the operator name.
            if operation == "internet_network"
                && let Some(host) = &self.host
                && let Some(result) = answer.result.as_mut().and_then(|v| v.as_object_mut())
            {
                result.insert(
                    "direct_on".to_owned(),
                    host.node.direct_status()["on"].clone(),
                );
            }
            return Ok(answer);
        }
        // iroh trial (D-97): every build has the switch's operations; the
        // others exist only in direct-test builds, and shipped builds answer
        // them as unknown.
        #[cfg(feature = "direct-test")]
        if operation.starts_with("direct_") {
            return direct::dispatch(self, directory, operation, payload);
        }
        #[cfg(not(feature = "direct-test"))]
        if operation.starts_with("direct_") {
            return direct::switch_dispatch(self, operation, payload);
        }
        // `item_send` carries a whole photo, so it has its own 320 KiB branch
        // before the general 128 KiB check (docs/items-node-contract.md).
        // The reply means "saved and shown", never "sent".
        if operation == "item_send" {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ItemSendPayload {
                #[serde(default)]
                contact: Option<NodeId>,
                #[serde(default)]
                group: Option<NodeId>,
                kind: String,
                thumbnail: String,
                data: String,
                #[serde(default)]
                width: Option<u32>,
                #[serde(default)]
                height: Option<u32>,
                #[serde(default)]
                duration_ms: Option<u32>,
                #[serde(default)]
                caption: Option<String>,
            }
            ensure!(
                payload.len() <= 320 * 1024,
                "item_request_too_large: the request is over 320 KiB"
            );
            // The parser's own words could repeat parts of the request: leave them out.
            let request: ItemSendPayload = serde_json::from_str(payload)
                .map_err(|_| anyhow::anyhow!("item_bad_request: missing, extra or wrong fields"))?;
            let host = self.host.as_ref().context("node is stopped")?;
            return Ok(host.runtime.block_on(host.node.item_send(
                request.contact,
                request.group,
                &request.kind,
                &request.thumbnail,
                &request.data,
                request.width,
                request.height,
                request.duration_ms,
                request.caption,
            )));
        }
        ensure!(
            payload.len() <= 128 * 1024,
            "native request exceeds size limit"
        );
        match operation {
            "identity" => {
                let identity = identity(directory)?;
                Ok(Response::success(
                    json!({"id":identity.id(),"public_key":identity.public_key()}),
                ))
            }
            // Deliberate action after the owner confirms: move the old single-key identity and
            // everything bound to it into `old-identity-<date>`. Never deletes; never runs while
            // the node is running.
            "archive_old_identity" => {
                ensure!(self.host.is_none(), "stop the node before archiving");
                ensure!(
                    directory.is_absolute(),
                    "app state directory must be absolute"
                );
                let archive = storage::archive_old_identity(directory)?;
                Ok(Response::success(json!({"archived_to":archive})))
            }
            "mailbox_identity" => {
                let key = saved_identity(directory, MAILBOX_KEY_FILE)?.public_key();
                Ok(Response::success(json!({"public_key":key})))
            }
            "mailbox_invite_parse" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct InviteParseRequest {
                    card: String,
                }
                let request: InviteParseRequest =
                    serde_json::from_str(payload).context("invalid invite card request")?;
                let parsed = InviteCard::parse(&request.card)?;
                let own = identity(directory)?;
                ensure!(
                    parsed.relay_key.node_id() != own.id(),
                    "mailbox relay must be another node"
                );
                Ok(Response::success(json!({
                    "relay_key": parsed.relay_key,
                    "relay_id": parsed.relay_key.node_id(),
                    "address": parsed.address,
                })))
            }
            "mailbox_redeem" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct InviteRedeemRequest {
                    card: String,
                    #[serde(default)]
                    labels: Vec<Uuid>,
                    #[serde(default)]
                    contact_labels: Vec<pathweft_node::ContactLabel>,
                }
                let request: InviteRedeemRequest =
                    serde_json::from_str(payload).context("invalid mailbox redeem request")?;
                let host = self.host.as_ref().context("node is stopped")?;
                let _ = saved_identity(directory, MAILBOX_KEY_FILE)?;
                let mut reply = host
                    .runtime
                    .block_on(host.node.request(Request::MailboxRedeem {
                        card: request.card,
                        labels: request.labels,
                        contact_labels: request.contact_labels,
                        identity: Some(directory.join(MAILBOX_KEY_FILE)),
                    }));
                if let Some(Value::Object(map)) = reply.result.as_mut() {
                    map.remove("identity_path");
                }
                Ok(reply)
            }
            "mailbox_leave" => {
                // Leave the redeemed mailbox (PENDING S-25), then delete this phone's mailbox key so
                // a later invite starts with a fresh one, unless the start settings still use it.
                let host = self.host.as_ref().context("node is stopped")?;
                let mut reply = host
                    .runtime
                    .block_on(host.node.request(Request::MailboxLeave));
                if reply.ok && !host.settings_use_mailbox_key {
                    let deleted = match std::fs::remove_file(directory.join(MAILBOX_KEY_FILE)) {
                        Ok(()) => true,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                        Err(error) => return Err(error.into()),
                    };
                    if let Some(Value::Object(map)) = reply.result.as_mut() {
                        map.insert("key_deleted".into(), Value::Bool(deleted));
                    }
                }
                Ok(reply)
            }
            "validate" | "start" => {
                let settings: Settings =
                    serde_json::from_str(payload).context("invalid node settings")?;
                let identity = identity(directory)?;
                // delivery check (D-94)
                let check_key = settings
                    .check_owner_key
                    .as_deref()
                    .map(|text| {
                        text.parse::<PublicKey>()
                            .context("delivery check key must be 128 hex characters")
                    })
                    .transpose()?;
                let relay = settings.mailbox_client.as_ref().map(|client| client.relay);
                if let Some(relay) = relay {
                    relay.validate(identity.id())?;
                }
                let check_device = settings.check_device.clone().map(bounded_device);
                let utc_offset_secs = settings.utc_offset_secs;
                let config = settings.config(directory);
                config.validate(identity.id())?;
                if let Some(relay) = relay
                    && (config.pickup.is_some() || config.mailbox_route.is_some())
                {
                    let key = storage::load_identity(&directory.join(MAILBOX_KEY_FILE)).context(
                        "open Mailbox key in Connection settings before configuring the mailbox",
                    )?;
                    ensure!(
                        key.id() != identity.id() && key.public_key() != relay.public_key,
                        "mailbox requires a separate key"
                    );
                }
                if operation == "validate" {
                    return Ok(Response::success(json!({"valid":true})));
                }
                ensure!(self.host.is_none(), "node already running");
                // Shared Node startup holds a private file lock before reclaiming
                // a stale control socket or recovering queued encrypted messages.
                let runtime = Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()?;
                lock_events(&self.events).clear();
                let queue = self.events.clone();
                let settings_use_mailbox_key =
                    config.pickup.is_some() || config.mailbox_route.is_some();
                let pair_tracker = pair::PairTracker::load(directory, self.pair_now_ms());
                // delivery check (D-94): the start variant that takes the injected key.
                let node = runtime.block_on(Node::start_with_history_and_check_device(
                    config,
                    Arc::new(move |value| {
                        lock_events(&queue).push(pair::sanitize_event(value));
                    }),
                    check_key,
                    check_device,
                    utc_offset_secs,
                ))?;
                let status = node.status();
                let internet = Some(internet::InternetHost::start(
                    &runtime,
                    &node,
                    directory,
                    identity,
                    self.network.clone(),
                    self.internet_limits.clone(),
                    self.groups_opt_in(),
                ));
                self.host = Some(Host {
                    internet,
                    runtime,
                    node,
                    settings_use_mailbox_key,
                    pair: pair_tracker,
                });
                // iroh trial (D-97): hand the runner over and push the
                // current facts. Neither can fail the start.
                if let Some(host) = &self.host {
                    host.node.direct_set_runner(direct::runner_for(self));
                }
                self.direct_push_facts(directory);
                Ok(Response::success(status))
            }
            "request" => {
                let host = self.host.as_ref().context("node is stopped")?;
                let request: Request =
                    serde_json::from_str(payload).context("invalid control request")?;
                if matches!(request, Request::MailboxRedeem { .. }) {
                    bail!("use the mailbox_redeem operation");
                }
                if matches!(request, Request::MailboxLeave) {
                    bail!("use the mailbox_leave operation");
                }
                let stopped_pin = match &request {
                    Request::ContactForget { contact } | Request::ContactBlock { contact } => {
                        host.node.contact_key(*contact).or_else(|| {
                            host.internet.as_ref().and_then(|internet| {
                                host.runtime
                                    .block_on(internet.store.known_pin(*contact))
                                    .ok()
                                    .flatten()
                            })
                        })
                    }
                    _ => None,
                };
                if let Request::ContactForget { contact } | Request::ContactBlock { contact } =
                    &request
                    && let Some(internet) = &host.internet
                {
                    internet.withdraw(*contact);
                }
                let result = host.runtime.block_on(host.node.request(request));
                // A block or forget also stops automatic internet setup
                // durably (setup-stopped.json plus the live offer policy),
                // so it survives "Forget internet setup".
                if result.ok
                    && let Some(pin) = stopped_pin
                    && let Some(internet) = &host.internet
                {
                    internet::record_setup_stopped(
                        &directory.join("internet"),
                        &internet.store,
                        &internet.shared,
                        pin,
                    );
                }
                Ok(result)
            }
            "personal_messages" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Personal {
                    contact: Option<NodeId>,
                    #[serde(default)]
                    start: usize,
                }
                let host = self.host.as_ref().context("node is stopped")?;
                let page: Personal = serde_json::from_str(payload)?;
                Ok(Response::success(
                    host.node.personal_messages(page.contact, page.start)?,
                ))
            }
            "personal_message_page" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct MessagePage {
                    contact: NodeId,
                    message_id: Uuid,
                    #[serde(default)]
                    mine: bool,
                }
                let host = self.host.as_ref().context("node is stopped")?;
                let page: MessagePage = serde_json::from_str(payload)?;
                Ok(Response::success(host.node.personal_message_page(
                    page.contact,
                    page.message_id,
                    page.mine,
                )?))
            }
            "reaction_set" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct ReactionSet {
                    contact: NodeId,
                    message_id: Uuid,
                    #[serde(default)]
                    mine: bool,
                    emoji: u8,
                }
                let host = self.host.as_ref().context("node is stopped")?;
                let set: ReactionSet = serde_json::from_str(payload)?;
                Ok(Response::success(
                    host.runtime.block_on(host.node.reaction_set(
                        set.contact,
                        set.message_id,
                        set.mine,
                        set.emoji,
                    ))?,
                ))
            }
            // The owner's own search reads a whole chat in one or two calls (0.3.23). Host only, like
            // personal_messages above: no app operation reaches this, and another app asking for it
            // through app_request is refused as an unknown command.
            "chat_texts" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct ChatTexts {
                    contact: Option<NodeId>,
                    group: Option<NodeId>,
                    #[serde(default)]
                    start: usize,
                }
                let host = self.host.as_ref().context("node is stopped")?;
                let page: ChatTexts = serde_json::from_str(payload)?;
                let result = match (page.contact, page.group) {
                    (Some(contact), None) => {
                        host.node.personal_messages_page(contact, page.start, 512)?
                    }
                    (None, Some(group)) => host
                        .runtime
                        .block_on(host.node.own_group_page(group, page.start, 512))?,
                    _ => anyhow::bail!("chat_texts takes exactly one of contact or group"),
                };
                Ok(Response::success(result))
            }
            "personal_forget" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Conversation {
                    contact: NodeId,
                }
                let host = self.host.as_ref().context("node is stopped")?;
                let Conversation { contact } = serde_json::from_str(payload)?;
                Ok(Response::success(
                    host.node.forget_personal_messages(contact)?,
                ))
            }
            "app_request" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct ScopedRequest {
                    channel: AppChannel,
                    contacts: Vec<NodeId>,
                    request: AppOperation,
                    /// The owner switched the groups permission on for this app (D-39). Android
                    /// keeps that switch in its own app registry, so Kotlin passes it here. Off
                    /// when absent, so a caller that never heard of it is unchanged.
                    #[serde(default)]
                    groups: bool,
                }
                let host = self.host.as_ref().context("node is stopped")?;
                let request: ScopedRequest =
                    serde_json::from_str(payload).context("invalid scoped app request")?;
                ensure!(
                    request.contacts.len() <= pathweft_node::MAX_CONTACTS_PER_APP,
                    "too many app contacts"
                );
                // The built-in chat has this channel, and no other app can have it: Kotlin gives
                // an app the name of its own package, never this app's (`isAppChannel`). Only the
                // person's own chat learns how their messages travelled (D-56).
                let own_chat = request.channel.as_str() == CHAT_CHANNEL;
                let ScopedRequest {
                    channel,
                    contacts,
                    request,
                    groups,
                } = request;
                let node = &host.node;
                Ok(if own_chat {
                    let answer = node.request_for_own_chat(channel, &contacts, groups, request);
                    host.runtime.block_on(answer)
                } else {
                    let answer = node.request_for_app_grant(channel, &contacts, groups, request);
                    host.runtime.block_on(answer)
                })
            }
            // Contact exchange: these use only the saved identity and work while stopped.
            "contact_card" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct CardRequest {
                    name: Option<String>,
                }
                let request: CardRequest =
                    serde_json::from_str(payload).context("invalid card request")?;
                let identity = identity(directory)?;
                let card = ContactCard::new(identity.public_key(), request.name)?.to_string();
                Ok(Response::success(
                    json!({"card":card, "qr":qr_rows(&card)?}),
                ))
            }
            "contact_block" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct BlockRequest {
                    contact: NodeId,
                }
                let request: BlockRequest =
                    serde_json::from_str(payload).context("invalid block request")?;
                if let Some(host) = self.host.as_ref() {
                    let pin = host.node.contact_key(request.contact).or_else(|| {
                        host.internet.as_ref().and_then(|internet| {
                            host.runtime
                                .block_on(internet.store.known_pin(request.contact))
                                .ok()
                                .flatten()
                        })
                    });
                    if let Some(internet) = &host.internet {
                        internet.withdraw(request.contact);
                    }
                    let result = host
                        .runtime
                        .block_on(host.node.request(Request::ContactBlock {
                            contact: request.contact,
                        }));
                    if result.ok
                        && let Some(pin) = pin
                        && let Some(internet) = &host.internet
                    {
                        internet::record_setup_stopped(
                            &directory.join("internet"),
                            &internet.store,
                            &internet.shared,
                            pin,
                        );
                    }
                    Ok(result)
                } else {
                    let own = identity(directory)?;
                    let control = directory.join("control.sock");
                    // The clean break: the marker exists before the first node store is written
                    // or opened while the node is stopped.
                    storage::start_fresh_node_stores(&control, own.id())?;
                    pair::remove_pair_records_stopped(directory, request.contact)
                        .map_err(|_| anyhow::anyhow!("could not remove pairing records"))?;
                    // Before the node's first start, the block list would otherwise be the only
                    // saved state, which the node takes for lost mailbox ordering state (E-68).
                    pathweft_node::stopped_prepare_ordering(&control, own.id())?;
                    let mut list = BlockList::open(&control, own.id())?;
                    let added = list.block(request.contact)?;
                    let revoke = internet::stopped_change(directory, request.contact, true);
                    let mut result =
                        json!({"contact": request.contact, "blocked": true, "added": added});
                    // The contact's waiting messages are cancelled in the outbox file now, so an
                    // unblock before the next start does not bring them back (D-18 review).
                    result["cancelled_messages"] =
                        json!(pathweft_node::stopped_cancel_waiting_for_contact(
                            &control,
                            own.id(),
                            request.contact,
                        )?);
                    // The label is revoked now and removed at the relay after the next start.
                    if let Some(label) = pathweft_node::stopped_queue_label_removal(
                        &control,
                        own.id(),
                        request.contact,
                    )? {
                        result["mailbox_label"] = json!(label);
                        result["mailbox_label_removed"] = json!(false);
                        result["mailbox_label_pending"] = json!(true);
                    }
                    if revoke? {
                        list.clear_local_only(request.contact)?;
                    } else {
                        list.mark_local_only(request.contact)?;
                    }
                    Ok(Response::success(result))
                }
            }
            "contact_unblock" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct UnblockRequest {
                    contact: NodeId,
                }
                let request: UnblockRequest =
                    serde_json::from_str(payload).context("invalid unblock request")?;
                if let Some(host) = self.host.as_ref() {
                    Ok(host
                        .runtime
                        .block_on(host.node.request(Request::ContactUnblock {
                            contact: request.contact,
                        })))
                } else {
                    let own = identity(directory)?;
                    let control = directory.join("control.sock");
                    storage::start_fresh_node_stores(&control, own.id())?;
                    let mut list = BlockList::open(&control, own.id())?;
                    if list.contains(&request.contact) && !list.is_local_only(request.contact) {
                        internet::stopped_change(directory, request.contact, false)?;
                    }
                    let removed = list.unblock(request.contact)?;
                    Ok(Response::success(
                        json!({"contact": request.contact, "blocked": false, "removed": removed}),
                    ))
                }
            }
            // The issued-label map (M1) and the labels waiting for removal; also while stopped.
            "mailbox_contact_labels" => {
                if let Some(host) = self.host.as_ref() {
                    Ok(host
                        .runtime
                        .block_on(host.node.request(Request::MailboxContactLabels)))
                } else {
                    let own = identity(directory)?;
                    let control = directory.join("control.sock");
                    storage::start_fresh_node_stores(&control, own.id())?;
                    Ok(Response::success(pathweft_node::stopped_contact_labels(
                        &control,
                        own.id(),
                    )?))
                }
            }
            "contact_blocks" => {
                if let Some(host) = self.host.as_ref() {
                    Ok(host
                        .runtime
                        .block_on(host.node.request(Request::ContactBlocks)))
                } else {
                    let own = identity(directory)?;
                    let control = directory.join("control.sock");
                    storage::start_fresh_node_stores(&control, own.id())?;
                    let list = BlockList::open(&control, own.id())?;
                    Ok(Response::success(json!({"blocked": list.list()})))
                }
            }
            "contact_parse" | "verification_code" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct PeerRequest {
                    peer: String,
                }
                let request: PeerRequest =
                    serde_json::from_str(payload).context("invalid contact request")?;
                let (key, name) = if request.peer.starts_with("pathweft:") {
                    let card = ContactCard::parse(&request.peer)?;
                    (card.key, card.name)
                } else {
                    (request.peer.parse::<PublicKey>()?, None)
                };
                let own = identity(directory)?.public_key();
                ensure!(key != own, "this is your own contact card");
                Ok(Response::success(json!({
                    "id": key.node_id(), "public_key": key, "name": name,
                    "code": verification_code(&own, &key)?,
                })))
            }
            "events" => {
                let drained = lock_events(&self.events).drain();
                Ok(Response::success(json!({"events":drained})))
            }
            "stop" => {
                if let Some(host) = self.host.take() {
                    // iroh trial (D-97): end the runner first, so iroh
                    // cannot run on while internet chat winds down.
                    host.node.direct_set_runner(None);
                    if let Some(internet) = host.internet {
                        host.runtime.block_on(internet.stop());
                    }
                    host.runtime.block_on(host.node.shutdown())?;
                }
                Ok(Response::success(json!({"running":false})))
            }
            // delivery check (D-94): the four delivery-check bridge operations. The host does
            // all HTTP and decides about networks; the upload key appears only in the answer
            // of `check_next_upload`.
            "check_status" => {
                let host = self.host.as_ref().context("node is stopped")?;
                self.check_record_internet_now(host);
                Ok(Response::success(host.node.check_status()))
            }
            // The time zone or the clock changed while the node runs.
            "check_device" => {
                let values: DeviceValues =
                    serde_json::from_str(payload).context("invalid delivery check request")?;
                let host = self.host.as_ref().context("node is stopped")?;
                host.runtime
                    .block_on(host.node.check_renew_device(bounded_device(values)));
                Ok(Response::success(json!({})))
            }
            "check_set" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct CheckSetRequest {
                    on: bool,
                    #[serde(default)]
                    utc_offset: Option<Value>,
                    #[serde(default, alias = "phone")]
                    phone_model: Option<String>,
                    #[serde(default, alias = "android")]
                    android_version: Option<String>,
                    #[serde(default, alias = "app")]
                    app_version: Option<String>,
                    #[serde(default)]
                    delete_results: bool,
                }
                let host = self.host.as_ref().context("node is stopped")?;
                let request: CheckSetRequest =
                    serde_json::from_str(payload).context("invalid delivery check request")?;
                self.check_record_internet_now(host);
                let offset = request
                    .utc_offset
                    .as_ref()
                    .map(parse_utc_offset)
                    .transpose()?
                    .unwrap_or(0);
                Ok(Response::success(host.runtime.block_on(
                    host.node.check_set(
                        request.on,
                        offset,
                        request.phone_model,
                        request.android_version,
                        request.app_version,
                        request.delete_results,
                    ),
                )?))
            }
            "check_next_upload" => {
                let host = self.host.as_ref().context("node is stopped")?;
                self.check_record_internet_now(host);
                Ok(Response::success(
                    host.runtime.block_on(host.node.check_next_upload()),
                ))
            }
            "check_send_now" => {
                let host = self.host.as_ref().context("node is stopped")?;
                self.check_record_internet_now(host);
                Ok(Response::success(
                    host.runtime.block_on(host.node.check_send_now()),
                ))
            }
            "check_test_now" => {
                let host = self.host.as_ref().context("node is stopped")?;
                self.check_record_internet_now(host);
                Ok(Response::success(
                    host.runtime.block_on(host.node.check_test_now())?,
                ))
            }
            "check_uploaded" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct CheckUploadedRequest {
                    #[serde(default)]
                    id: Option<String>,
                    #[serde(default)]
                    deletion: bool,
                    ok: bool,
                }
                let host = self.host.as_ref().context("node is stopped")?;
                let request: CheckUploadedRequest =
                    serde_json::from_str(payload).context("invalid delivery check request")?;
                Ok(Response::success(host.node.check_uploaded(
                    request.id,
                    request.deletion,
                    request.ok,
                )?))
            }
            // testing telemetry (D-118): ingest bounded telemetry snapshot/deltas/events.
            "check_telemetry" => {
                let host = self.host.as_ref().context("node is stopped")?;
                let input: TelemetryInput =
                    serde_json::from_str(payload).context("invalid telemetry request")?;
                Ok(Response::success(
                    host.runtime
                        .block_on(host.node.check_ingest_telemetry(input))?,
                ))
            }
            #[cfg(test)]
            "panic_for_test" => panic!("test-only panic inside a native call"),
            _ => bail!("unknown native operation"),
        }
    }
}

// delivery check (D-94): helpers for the delivery-check bridge operations.
/// A clock or zone outside what exists counts as the nearest offset that does.
fn bounded_device(mut values: DeviceValues) -> DeviceValues {
    values.utc_offset_secs = values.utc_offset_secs.clamp(-54_000, 54_000);
    values
}

fn parse_utc_offset(value: &Value) -> Result<i32> {
    if let Some(secs) = value.as_i64() {
        ensure!(
            (-54_000..=54_000).contains(&secs),
            "utc offset out of range"
        );
        return Ok(secs as i32);
    }
    let text = value
        .as_str()
        .context("utc offset must be seconds or +HH:MM")?
        .trim()
        .strip_prefix("UTC")
        .unwrap_or_else(|| value.as_str().unwrap_or_default().trim());
    if let Ok(secs) = text.parse::<i64>() {
        ensure!(
            (-54_000..=54_000).contains(&secs),
            "utc offset out of range"
        );
        return Ok(secs as i32);
    }
    let (sign, rest) = if let Some(rest) = text.strip_prefix('-') {
        (-1_i64, rest)
    } else if let Some(rest) = text.strip_prefix('+') {
        (1, rest)
    } else {
        (1, text)
    };
    let (hours, minutes) = rest.split_once(':').context("utc offset must be +HH:MM")?;
    let hours: i64 = hours.parse().context("utc offset hours")?;
    let minutes: i64 = minutes.parse().context("utc offset minutes")?;
    ensure!(
        (0..=14).contains(&hours) && (0..60).contains(&minutes),
        "utc offset out of range"
    );
    Ok((sign * (hours * 3600 + minutes * 60)) as i32)
}

impl Bridge {
    /// iroh trial (D-97): push the current direct facts (or their
    /// absence) to the running node, while holding the bridge lock and
    /// never the internet inputs lock (step 3, section 3.5).
    fn direct_push_facts(&self, directory: &Path) {
        if let Some(host) = &self.host {
            host.node
                .direct_set_network_facts(internet::direct_facts(self.network.as_ref(), directory));
            // D-152: loading ahead over Wi-Fi also works below API 31, where no direct facts
            // are sent (so the direct test stays off there).
            let unmetered = self
                .network
                .as_ref()
                .is_some_and(internet::NetworkFacts::unmetered_wifi);
            let _ = host
                .runtime
                .block_on(host.node.request(Request::PageNetwork { unmetered }));
        }
    }

    /// delivery check (D-94): record the current internet reason in the check log when it
    /// changed (the node deduplicates).
    fn check_record_internet_now(&self, host: &Host) {
        if let Some(facts) = &self.network {
            host.node.check_record_internet(facts.reason());
        }
    }
}

/// The event buffer stays usable after a panic elsewhere poisoned its lock (see `handle`).
fn lock_events(events: &Mutex<EventBuffer>) -> std::sync::MutexGuard<'_, EventBuffer> {
    events
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// QR module rows ('1' = dark), including the 4-module quiet zone scanners need.
fn qr_rows(text: &str) -> Result<Vec<String>> {
    use qrcode::{Color, EcLevel, QrCode};
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M)?;
    let (width, colors, quiet) = (code.width(), code.to_colors(), 4);
    Ok((0..width + 2 * quiet)
        .map(|y| {
            (0..width + 2 * quiet)
                .map(|x| {
                    let inside =
                        (quiet..quiet + width).contains(&x) && (quiet..quiet + width).contains(&y);
                    if inside && colors[(y - quiet) * width + (x - quiet)] == Color::Dark {
                        '1'
                    } else {
                        '0'
                    }
                })
                .collect()
        })
        .collect())
}

fn handle(directory: &str, operation: &str, payload: &str) -> String {
    static BRIDGE: OnceLock<Mutex<Bridge>> = OnceLock::new();
    let result = std::panic::catch_unwind(|| {
        let bridge = BRIDGE.get_or_init(Mutex::default);
        // A panic in an earlier call (answered "native operation panicked") poisons the lock. `Bridge` holds
        // only the optional running node and the event buffer, so carry on with it instead of failing every
        // later call, Stop included (Android review A-3, PENDING S-9).
        let mut guard = bridge.lock().unwrap_or_else(|poisoned| {
            bridge.clear_poison();
            poisoned.into_inner()
        });
        guard.dispatch(Path::new(directory), operation, payload)
    });
    let response = match result {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => Response::failure(format!("{error:#}")),
        Err(_) => {
            // testing telemetry (D-118): best-effort non-blocking native_panic record (op only).
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(bridge) = BRIDGE.get() {
                    let guard = match bridge.try_lock() {
                        Ok(guard) => Some(guard),
                        Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                            bridge.clear_poison();
                            Some(poisoned.into_inner())
                        }
                        Err(std::sync::TryLockError::WouldBlock) => None,
                    };
                    if let Some(guard) = guard
                        && let Some(host) = &guard.host
                    {
                        host.node.check_record_native_panic(operation);
                    }
                }
            }));
            let mut value = serde_json::to_value(Response::failure("native operation panicked"))
                .unwrap_or_else(|_| json!({"ok":false,"error":"native operation panicked"}));
            if let Some(map) = value.as_object_mut() {
                map.insert("panic_op".into(), json!(operation));
            }
            return serde_json::to_string(&value).unwrap_or_else(|_| {
                "{\"ok\":false,\"error\":\"response encoding failed\"}".into()
            });
        }
    };
    serde_json::to_string(&response)
        .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"response encoding failed\"}".into())
}

/// Java passes validated local String references; the jni crate handles their
/// lifetimes and conversion. No raw native handle is exposed to Kotlin.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_estudely_pathweft_NativeBridge_call(
    mut env: JNIEnv,
    _class: JClass,
    directory: JString,
    operation: JString,
    payload: JString,
) -> jstring {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || -> jni::errors::Result<jstring> {
            let directory: String = env.get_string(&directory)?.into();
            let operation: String = env.get_string(&operation)?.into();
            let payload: String = env.get_string(&payload)?.into();
            Ok(env
                .new_string(handle(&directory, &operation, &payload))?
                .into_raw())
        },
    ));
    match result {
        Ok(Ok(value)) => value,
        _ => {
            if !env.exception_check().unwrap_or(true) {
                let _ = env.throw_new(
                    "java/lang/IllegalStateException",
                    "Pathweft native bridge failed",
                );
            }
            std::ptr::null_mut()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_node::{DirectReadySignal, DirectRunRequest, DirectRunnerOutcome};
    use std::{
        fs,
        future::Future,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        pin::Pin,
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            Self(PathBuf::from(format!(
                "/tmp/pw-android-{}",
                Uuid::new_v4().simple()
            )))
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// S-9 (Android review A-3): a panic inside one native call used to poison the bridge lock, so every later
    /// call failed with "native host lock failed", Stop included, until the process died.
    #[test]
    fn a_panic_in_one_native_call_does_not_lock_out_later_calls_or_stop() {
        let directory = TestDirectory::new();
        let path = directory.0.to_str().unwrap();
        let call = |operation: &str, payload: Value| -> Value {
            serde_json::from_str(&handle(path, operation, &payload.to_string())).unwrap()
        };
        let started = call("start", json!({"listen":"127.0.0.1:0"}));
        assert_eq!(started["ok"], true, "{started}");
        let panicked = call("panic_for_test", json!({}));
        assert_eq!(panicked["error"], "native operation panicked", "{panicked}");
        assert_eq!(panicked["panic_op"], "panic_for_test", "{panicked}");
        let events = call("events", json!({}));
        assert_eq!(events["ok"], true, "{events}");
        let stopped = call("stop", json!({}));
        assert_eq!(stopped["ok"], true, "{stopped}");
        assert_eq!(stopped["result"]["running"], false);
        // The bridge is fully usable again: the node can start and stop once more.
        assert_eq!(call("start", json!({"listen":"127.0.0.1:0"}))["ok"], true);
        assert_eq!(call("stop", json!({}))["ok"], true);
    }

    /// E-42/D-49: settings that do not name `forward_secrecy` or `discovery` get them switched
    /// on. A test that runs without them wraps its settings in `no_switches(...)`, which names
    /// both as `false` unless the test sets them itself. Every other test runs on the defaults.
    fn plain_mode(mut settings: Value) -> Value {
        if let Some(object) = settings.as_object_mut() {
            for key in ["forward_secrecy", "discovery"] {
                object.entry(key).or_insert(json!(false));
            }
        }
        settings
    }

    fn invoke(bridge: &mut Bridge, directory: &Path, operation: &str, payload: Value) -> Value {
        let response = bridge
            .dispatch(directory, operation, &payload.to_string())
            .unwrap();
        assert!(response.ok, "{operation} failed: {:?}", response.error);
        response.result.unwrap()
    }

    fn wait_for(description: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {description}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// 0.3.23 search (E-107) is a screen over the owner's own reads in Kotlin. The node grows no search
    /// operation and the owner's big chat read (`chat_texts`, host only) is no app operation either: an app
    /// asking for either is refused at the bridge, and there is no owner search command.
    #[test]
    fn other_apps_cannot_search_the_owners_messages() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let started = bridge
            .dispatch(
                &directory.0,
                "start",
                &json!({"listen": "127.0.0.1:0"}).to_string(),
            )
            .unwrap();
        assert!(started.ok, "start failed: {:?}", started.error);
        for (operation, payload) in [
            (
                "app_request",
                json!({"channel": "org.other.app", "contacts": [], "request": {"command": "message_search", "query": "torch"}}),
            ),
            (
                "app_request",
                json!({"channel": "org.other.app", "contacts": [], "request": {"command": "personal_messages"}}),
            ),
            (
                "app_request",
                json!({"channel": "org.other.app", "contacts": [], "request": {"command": "chat_texts", "group": "a".repeat(64)}}),
            ),
            ("chat_texts", json!({})),
            (
                "chat_texts",
                json!({"contact": "a".repeat(64), "group": "b".repeat(64)}),
            ),
            ("message_search", json!({"query": "torch"})),
            (
                "request",
                json!({"command": "message_search", "query": "torch"}),
            ),
        ] {
            let refused = bridge.dispatch(&directory.0, operation, &payload.to_string());
            assert!(refused.is_err(), "{operation} {payload} must be refused");
        }
        let stopped = bridge.dispatch(&directory.0, "stop", "{}").unwrap();
        assert!(stopped.ok, "stop failed: {:?}", stopped.error);
    }

    #[test]
    fn mailbox_key_is_app_owned_and_configuration_rejects_invalid_credentials() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let own = invoke(&mut bridge, &directory.0, "identity", json!({}));
        let relay = Identity::generate().unwrap().public_key();
        let label = Uuid::new_v4();
        let config = json!({
            "discovery": true,
            "mailbox_client": {"relay": {"public_key": relay}, "pickup_labels": [label]},
        });
        let listener = invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen":"127.0.0.1:0"}),
        )["listen"]
            .clone();

        assert!(matches!(
            bridge.dispatch(&directory.0, "validate", &config.to_string()),
            Err(error) if error.to_string().contains("Mailbox key")
        ));
        let key = invoke(&mut bridge, &directory.0, "mailbox_identity", json!({}));
        assert_ne!(key["public_key"], own["public_key"]);
        assert_eq!(key.as_object().unwrap().len(), 1);
        assert_eq!(
            fs::metadata(directory.0.join(MAILBOX_KEY_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            key,
            invoke(
                &mut Bridge::default(),
                &directory.0,
                "mailbox_identity",
                json!({})
            )
        );
        assert_eq!(
            invoke(&mut bridge, &directory.0, "validate", config.clone())["valid"],
            true
        );

        let mut injected = config.clone();
        injected["mailbox_client"]["identity"] = json!("/outside.key");
        assert!(
            bridge
                .dispatch(&directory.0, "validate", &injected.to_string())
                .is_err()
        );
        let mut duplicate = config.clone();
        duplicate["mailbox_client"]["pickup_labels"] = json!([label, label]);
        assert!(
            bridge
                .dispatch(&directory.0, "validate", &duplicate.to_string())
                .is_err()
        );
        let mut no_discovery = config;
        no_discovery["discovery"] = json!(false);
        assert!(
            bridge
                .dispatch(&directory.0, "validate", &no_discovery.to_string())
                .is_err()
        );
        assert_eq!(
            invoke(
                &mut bridge,
                &directory.0,
                "request",
                json!({"command":"status"})
            )["listen"],
            listener
        );
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    /// delivery check (D-94): status and switching through the bridge; the upload key
    /// appears only in `check_next_upload`.
    #[test]
    fn delivery_check_bridge_ops_keep_the_upload_key_in_next_upload_only() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let owner_pub = pathweft_core::Identity::generate()
            .unwrap()
            .public_key()
            .to_string();
        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen":"127.0.0.1:0", "check_owner_key": owner_pub}),
        );
        let status = invoke(&mut bridge, &directory.0, "check_status", json!({}));
        assert_eq!(status["available"], true);
        assert_eq!(status["on"], false);
        let on = invoke(
            &mut bridge,
            &directory.0,
            "check_set",
            json!({"on": true, "utc_offset": "+05:30", "phone_model": "Pixel test",
                   "android_version": "17", "app_version": "0.3.15", "delete_results": false}),
        );
        assert_eq!(on["on"], true);
        assert_eq!(on["tester"].as_str().unwrap().len(), 8);
        let mut next = Value::Null;
        wait_for("a report to be ready to upload", || {
            next = invoke(&mut bridge, &directory.0, "check_next_upload", json!({}));
            next["action"] == "put"
        });
        let upload_key = next["upload_key"].as_str().unwrap().to_owned();
        assert_eq!(upload_key.len(), 64);
        let status = invoke(&mut bridge, &directory.0, "check_status", json!({}));
        assert!(
            !serde_json::to_string(&status)
                .unwrap()
                .contains(&upload_key),
            "the upload key leaked into check_status"
        );
        // "Send now" answers with the outcome only: no key, tester number, URL or content.
        let sent_now = invoke(&mut bridge, &directory.0, "check_send_now", json!({}));
        let sent_now_text = serde_json::to_string(&sent_now).unwrap();
        assert!(
            !sent_now_text.contains(&upload_key) && !sent_now_text.contains("upload_key"),
            "the upload key leaked into check_send_now: {sent_now_text}"
        );
        assert_eq!(
            sent_now.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["outcome"],
            "{sent_now}"
        );
        assert!(
            ["made", "waiting", "nothing_new", "limit", "unavailable"]
                .contains(&sent_now["outcome"].as_str().unwrap()),
            "{sent_now}"
        );
        assert_eq!(next["tester"], status["tester"]);
        assert!(
            next["url"]
                .as_str()
                .unwrap()
                .contains(status["tester"].as_str().unwrap())
        );
        // An external app parcelled as the reserved channel is refused by the node.
        let refused = bridge
            .dispatch(
                &directory.0,
                "app_request",
                &json!({"channel": "com.pathweft.app.check", "contacts": [], "groups": false,
                        "request": {"command": "outbox"}})
                .to_string(),
            )
            .unwrap();
        assert!(!refused.ok, "the reserved channel reached an app caller");
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    // --- iroh trial (D-97), step 3: T3 to T8 -----------------------------------
    //
    // A runner that hangs: answers signal ready then hang, dials hang.
    // `stop()` is counted with its time, for T8.
    struct FakeHangRunner {
        dials: AtomicUsize,
        stops: AtomicUsize,
        stop_at: Mutex<Option<Instant>>,
    }

    impl FakeHangRunner {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                dials: AtomicUsize::new(0),
                stops: AtomicUsize::new(0),
                stop_at: Mutex::new(None),
            })
        }
    }

    impl DirectRunner for FakeHangRunner {
        fn public_key(&self, secret: &[u8; 32]) -> [u8; 32] {
            let mut out = *secret;
            for byte in &mut out {
                *byte ^= 0xA5;
            }
            out
        }

        fn answer<'a>(
            &'a self,
            _req: DirectRunRequest,
            ready: DirectReadySignal,
        ) -> Pin<Box<dyn Future<Output = DirectRunnerOutcome> + Send + 'a>> {
            Box::pin(async move {
                ready.signal();
                std::future::pending().await
            })
        }

        fn dial<'a>(
            &'a self,
            _req: DirectRunRequest,
        ) -> Pin<Box<dyn Future<Output = DirectRunnerOutcome> + Send + 'a>> {
            self.dials.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { std::future::pending().await })
        }

        fn stop(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
            *self.stop_at.lock().unwrap() = Some(Instant::now());
        }
    }

    struct DirectPair {
        root: PathBuf,
        alice: Bridge,
        bob: Bridge,
        alice_dir: PathBuf,
        bob_dir: PathBuf,
        alice_runner: Arc<FakeHangRunner>,
    }

    fn direct_network_report(network: u64, vpn: bool, with_direct: bool) -> Value {
        let mut report = json!({
            "available": true, "handle": "432", "validated": true, "captive": false,
            "suspended": false, "blocked": false, "cellular": false, "metered": false,
            "roaming": false,
        });
        if with_direct {
            report["direct"] = json!({
                "wifi": true, "vpn": vpn, "v4": true, "v6": false, "network": network,
            });
        }
        report
    }

    /// Like `wait_for` but with a minute: pairing two real nodes under a
    /// loaded machine (another suite running beside this one) needs room.
    fn direct_wait_for(description: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {description}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn direct_status_of(bridge: &Bridge) -> Value {
        bridge.host.as_ref().unwrap().node.direct_status()
    }

    /// Two bridges linked over loopback, delivery checks paired, direct
    /// trial on both, hanging fake runners installed, facts reported.
    fn direct_pair() -> DirectPair {
        let root = PathBuf::from(format!("/tmp/pw-android-{}", Uuid::new_v4().simple()));
        let alice_dir = root.join("a");
        let bob_dir = root.join("b");
        let mut alice = Bridge::default();
        let mut bob = Bridge::default();
        let alice_runner = FakeHangRunner::new();
        let bob_runner = FakeHangRunner::new();
        alice.direct_runner = Some(alice_runner.clone());
        bob.direct_runner = Some(bob_runner.clone());
        let alice_id = invoke(&mut alice, &alice_dir, "identity", json!({}))["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let bob_id = invoke(&mut bob, &bob_dir, "identity", json!({}));
        let bob_pub = bob_id["public_key"].clone();
        let bob_id = bob_id["id"].as_str().unwrap().to_owned();
        // Fixed loopback ports (bound, read, released) so both nodes can
        // carry a route to each other from their first start, the way the
        // node tests link their pairs. Plain mode: no discovery, no
        // protected links, no forward secrecy -- the pairing path under
        // test is the check channel, not the transports.
        fn free_port() -> u16 {
            use std::sync::atomic::AtomicU64;
            static CALLS: AtomicU64 = AtomicU64::new(0);
            static GIVEN: std::sync::LazyLock<Mutex<std::collections::HashSet<u16>>> =
                std::sync::LazyLock::new(|| Mutex::new(std::collections::HashSet::new()));
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64);
            let call = CALLS.fetch_add(1, Ordering::SeqCst);
            let seed = nanos ^ (u64::from(std::process::id()) << 32) ^ call;
            let mut given = GIVEN.lock().unwrap();
            for step in 0..18_000u64 {
                let port = 12_000 + ((seed + step) % 18_000) as u16;
                if given.contains(&port) {
                    continue;
                }
                if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
                    given.insert(port);
                    return port;
                }
            }
            panic!("no free loopback port in the fixed test range");
        }
        let (alice_port, bob_port) = (free_port(), free_port());
        invoke(
            &mut bob,
            &bob_dir,
            "start",
            plain_mode(json!({"listen": format!("127.0.0.1:{bob_port}"),
                "contacts": [invoke(&mut alice, &alice_dir, "identity", json!({}))["public_key"]],
                "routes": [{"destination": alice_id, "via": format!("127.0.0.1:{alice_port}")}]})),
        );
        invoke(
            &mut alice,
            &alice_dir,
            "start",
            plain_mode(json!({"listen": format!("127.0.0.1:{alice_port}"),
                "contacts": [bob_pub],
                "routes": [{"destination": bob_id, "via": format!("127.0.0.1:{bob_port}")}]})),
        );
        // Both phones live at about 01:00 local time, outside the daily run
        // windows: otherwise the phone with the lower tester number may start a
        // run by itself, depending on the time of day.
        let utc = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let mut offset = (3_600 - utc).rem_euclid(86_400);
        if offset > 43_200 {
            offset -= 86_400;
        }
        let offset = offset.to_string();
        for (bridge, dir) in [(&mut alice, &alice_dir), (&mut bob, &bob_dir)] {
            let revision = invoke(bridge, dir, "internet_status", json!({}))["revision"].clone();
            invoke(
                bridge,
                dir,
                "internet_configure",
                json!({"revision": revision, "enabled": true}),
            );
            invoke(
                bridge,
                dir,
                "internet_network",
                direct_network_report(7, false, true),
            );
            invoke(
                bridge,
                dir,
                "check_set",
                json!({"on": true, "utc_offset": offset, "phone_model": "test",
                       "android_version": "17", "app_version": "0", "delete_results": false}),
            );
        }
        direct_wait_for("delivery pairing", || {
            alice.host.as_ref().unwrap().node.check_status()["taking_part"]
                .as_array()
                .is_some_and(|t| t.iter().any(|id| id == &json!(bob_id)))
                && bob.host.as_ref().unwrap().node.check_status()["taking_part"]
                    .as_array()
                    .is_some_and(|t| t.iter().any(|id| id == &json!(alice_id)))
        });
        for bridge in [&alice, &bob] {
            let host = bridge.host.as_ref().unwrap();
            host.runtime.block_on(host.node.direct_set(true)).unwrap();
        }
        direct_wait_for("direct pairing", || {
            direct_status_of(&alice)["taking_part"]
                .as_array()
                .is_some_and(|t| t.iter().any(|id| id == &json!(bob_id)))
                && direct_status_of(&bob)["taking_part"]
                    .as_array()
                    .is_some_and(|t| t.iter().any(|id| id == &json!(alice_id)))
        });
        DirectPair {
            root,
            alice,
            bob,
            alice_dir,
            bob_dir,
            alice_runner,
        }
    }

    fn direct_begin_run(pair: &DirectPair) {
        let host = pair.alice.host.as_ref().unwrap();
        host.runtime.block_on(host.node.direct_test_now());
        direct_wait_for("the dial to start", || {
            pair.alice_runner.dials.load(Ordering::SeqCst) >= 1
        });
    }

    fn direct_assert_ended(pair: &DirectPair) {
        direct_wait_for("the run to end as network_changed", || {
            direct_status_of(&pair.alice)["last"]["result"] == json!("network_changed")
        });
        assert!(
            pair.alice_runner.stops.load(Ordering::SeqCst) >= 1,
            "the runner was told to stop"
        );
    }

    fn direct_stop_pair(pair: &mut DirectPair) {
        invoke(&mut pair.alice, &pair.alice_dir, "stop", json!({}));
        invoke(&mut pair.bob, &pair.bob_dir, "stop", json!({}));
        let _ = fs::remove_dir_all(&pair.root);
    }

    /// T3: after start the status shows a runner and the trial off;
    /// a panicking runner creation gives None; a node without a runner
    /// starts, answers and stops.
    #[test]
    fn runner_is_installed_and_its_failure_is_harmless() {
        let made: Option<Arc<dyn DirectRunner>> = direct::create(|| panic!("made in a test"));
        assert!(made.is_none());
        let directory = TestDirectory::new();
        let mut bridge = Bridge {
            direct_runner: Some(FakeHangRunner::new()),
            ..Default::default()
        };
        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0"}),
        );
        let status = direct_status_of(&bridge);
        assert_eq!(status["runner"], json!(true), "{status}");
        assert_eq!(status["on"], json!(false), "{status}");
        let answer = invoke(
            &mut bridge,
            &directory.0,
            "internet_network",
            direct_network_report(1, false, true),
        );
        assert_eq!(answer["direct_on"], json!(false), "{answer}");
        bridge.host.as_ref().unwrap().node.direct_set_runner(None);
        assert_eq!(direct_status_of(&bridge)["runner"], json!(false));
        let answered = invoke(
            &mut bridge,
            &directory.0,
            "request",
            json!({"command": "status"}),
        );
        assert!(answered.is_object(), "{answered}");
        invoke(&mut bridge, &directory.0, "stop", json!({}));
        // A node that never had a runner: starts, sends and stops.
        let other_dir = TestDirectory::new();
        let mut other = Bridge::default();
        let other_id = invoke(&mut other, &other_dir.0, "identity", json!({}));
        let mut bare = Bridge {
            direct_runner_absent: true,
            ..Default::default()
        };
        invoke(
            &mut bare,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0"}),
        );
        assert_eq!(direct_status_of(&bare)["runner"], json!(false));
        invoke(
            &mut bare,
            &directory.0,
            "request",
            json!({"command": "add_contact", "public_key": other_id["public_key"]}),
        );
        let queued = invoke(
            &mut bare,
            &directory.0,
            "request",
            json!({"command": "queue", "to": other_id["id"], "message": "without a runner", "ttl_ms": 3600000}),
        );
        assert!(
            queued["message_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty()),
            "the message was not queued: {queued}"
        );
        invoke(&mut bare, &directory.0, "stop", json!({}));
    }

    /// E-148 fault 7: on Android 12+ the direct facts are pushed before the
    /// `page_network` command, so the command must compare against its own
    /// previous value and still start loading ahead when the phone comes onto
    /// unmetered Wi-Fi.
    #[test]
    fn internet_network_onto_wifi_starts_loading_ahead_with_direct_facts() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0"}),
        );
        let mut metered = direct_network_report(1, false, true);
        metered["metered"] = json!(true);
        invoke(&mut bridge, &directory.0, "internet_network", metered);
        assert_eq!(
            bridge
                .host
                .as_ref()
                .unwrap()
                .node
                .page_ahead_all_spawns_for_test(),
            0,
            "metered Wi-Fi starts no ahead pass"
        );
        invoke(
            &mut bridge,
            &directory.0,
            "internet_network",
            direct_network_report(2, false, true),
        );
        assert_eq!(
            bridge
                .host
                .as_ref()
                .unwrap()
                .node
                .page_ahead_all_spawns_for_test(),
            1,
            "coming onto unmetered Wi-Fi with direct facts starts loading ahead"
        );
        invoke(
            &mut bridge,
            &directory.0,
            "internet_network",
            direct_network_report(2, false, true),
        );
        assert_eq!(
            bridge
                .host
                .as_ref()
                .unwrap()
                .node
                .page_ahead_all_spawns_for_test(),
            1,
            "the same network report is not a change"
        );
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    /// Step 4: turning the switch off ends a running test before the
    /// operation answers, through the same operation the app uses.
    #[test]
    fn switching_off_ends_a_run_at_once() {
        let mut pair = direct_pair();
        direct_begin_run(&pair);
        let answer = invoke(
            &mut pair.alice,
            &pair.alice_dir,
            "direct_set",
            json!({"on": false}),
        );
        assert_eq!(answer["on"], json!(false), "{answer}");
        assert_eq!(answer["run"], Value::Null, "{answer}");
        assert!(pair.alice_runner.stops.load(Ordering::SeqCst) > 0);
        assert_eq!(answer["last"]["result"], json!("stopped"), "{answer}");
        direct_stop_pair(&mut pair);
    }

    /// T4: a bridge report that changes the facts ends a hanging run;
    /// the same report again ends nothing.
    #[test]
    fn bridge_changes_end_a_run() {
        // A higher network number ends the run.
        let mut pair = direct_pair();
        // The network report's answer says that the trial is on, for the app.
        let answer = invoke(
            &mut pair.alice,
            &pair.alice_dir,
            "internet_network",
            direct_network_report(7, false, true),
        );
        assert_eq!(answer["direct_on"], json!(true), "{answer}");
        direct_begin_run(&pair);
        invoke(
            &mut pair.alice,
            &pair.alice_dir,
            "internet_network",
            direct_network_report(7, false, true),
        );
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(
            pair.alice_runner.stops.load(Ordering::SeqCst),
            0,
            "the same report again must end nothing"
        );
        invoke(
            &mut pair.alice,
            &pair.alice_dir,
            "internet_network",
            direct_network_report(8, false, true),
        );
        direct_assert_ended(&pair);
        direct_stop_pair(&mut pair);
        // VPN on ends the run.
        let mut pair = direct_pair();
        direct_begin_run(&pair);
        invoke(
            &mut pair.alice,
            &pair.alice_dir,
            "internet_network",
            direct_network_report(7, true, true),
        );
        direct_assert_ended(&pair);
        direct_stop_pair(&mut pair);
        // Internet chat off ends the run at once (the configure push).
        let mut pair = direct_pair();
        direct_begin_run(&pair);
        let revision = invoke(
            &mut pair.alice,
            &pair.alice_dir,
            "internet_status",
            json!({}),
        )["revision"]
            .clone();
        invoke(
            &mut pair.alice,
            &pair.alice_dir,
            "internet_configure",
            json!({"revision": revision, "enabled": false}),
        );
        direct_assert_ended(&pair);
        direct_stop_pair(&mut pair);
        // A report without `direct` (no network) ends the run.
        let mut pair = direct_pair();
        direct_begin_run(&pair);
        invoke(
            &mut pair.alice,
            &pair.alice_dir,
            "internet_network",
            direct_network_report(7, false, false),
        );
        direct_assert_ended(&pair);
        direct_stop_pair(&mut pair);
    }

    /// T5 (guard): without the direct-test feature the only direct operations
    /// are the switch's three; it is off, also after an update, and nothing
    /// is written for somebody who never turns it on.
    #[cfg(not(feature = "direct-test"))]
    #[test]
    fn shipped_bridge_has_only_the_switch_operations() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0"}),
        );
        for (operation, payload) in [
            (
                "direct_test_relay",
                json!({"url": "https://127.0.0.1:9", "quic_port": 9, "cert": "00"}),
            ),
            (
                "direct_probe",
                json!({"mode": "pair", "expect": [], "host": "localhost", "seconds": 1}),
            ),
            ("direct_probe_result", json!({})),
            ("direct_purge", json!({"all": true})),
            ("direct_stop", json!({})),
        ] {
            let refused = match bridge.dispatch(&directory.0, operation, &payload.to_string()) {
                Ok(_) => panic!("{operation} was accepted"),
                Err(error) => error,
            };
            assert_eq!(
                refused.to_string(),
                "unknown native operation",
                "{operation}"
            );
        }
        // Not a valid request: refused before the node (or answered not-ok).
        if let Ok(answer) = bridge.dispatch(
            &directory.0,
            "request",
            &json!({"command": "direct_set"}).to_string(),
        ) {
            assert!(!answer.ok, "direct_set reached the node");
        }
        let status = invoke(&mut bridge, &directory.0, "direct_status", json!({}));
        assert_eq!(status["on"], json!(false), "{status}");
        assert_eq!(status["run"], Value::Null, "{status}");
        // The real shipped runner is installed at start (T3 injects a fake;
        // this is the place that proves the process-wide one exists).
        assert_eq!(status["runner"], json!(true), "{status}");
        // Not while "Help test delivery" is off.
        if let Ok(answer) =
            bridge.dispatch(&directory.0, "direct_set", &json!({"on": true}).to_string())
        {
            assert!(!answer.ok, "turned on without the delivery check");
        }
        let test = invoke(&mut bridge, &directory.0, "direct_test_now", json!({}));
        assert_eq!(test["outcome"], json!("unavailable"), "{test}");
        let off = invoke(
            &mut bridge,
            &directory.0,
            "direct_set",
            json!({"on": false}),
        );
        assert_eq!(off["on"], json!(false), "{off}");
        assert!(
            !directory.0.join("control.sock.check/direct").exists(),
            "the shipped bridge wrote direct state"
        );
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    /// `item_send` carries a whole photo: it alone may be up to 320 KiB, a
    /// request over that is refused before it is parsed, and a parse error
    /// repeats nothing from the request.
    #[test]
    fn item_send_has_its_own_size_limit_and_echoes_nothing() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let refusal = |bridge: &mut Bridge, operation: &str, payload: &str| -> String {
            match bridge.dispatch(&directory.0, operation, payload) {
                Ok(response) => response.error.expect("refused"),
                Err(error) => error.to_string(),
            }
        };
        let over = "x".repeat(320 * 1024 + 1);
        assert!(refusal(&mut bridge, "item_send", &over).starts_with("item_request_too_large"));
        let wrong = json!({"kind": "photo", "secretfield": "secretvalue"}).to_string();
        let said = refusal(&mut bridge, "item_send", &wrong);
        assert!(said.starts_with("item_bad_request"), "{said}");
        assert!(!said.contains("secret"), "{said}");
        // Between 128 and 320 KiB only `item_send` gets as far as parsing.
        let large =
            json!({"kind": "photo", "thumbnail": "", "data": "A".repeat(200 * 1024)}).to_string();
        assert_eq!(refusal(&mut bridge, "item_send", &large), "node is stopped");
        assert!(refusal(&mut bridge, "status", &large).contains("exceeds size limit"));
    }

    /// A photo that arrived is kept in the chat ring: a burst of other events
    /// cannot push it out before the app reads it.
    #[test]
    fn item_received_survives_a_burst_of_other_events() {
        let mut buffer = EventBuffer::default();
        buffer.push(json!({"event": "item_received"}));
        for _ in 0..EVENT_CAPACITY + 6 {
            buffer.push(json!({"event": "items_changed"}));
        }
        assert!(
            buffer
                .drain()
                .iter()
                .any(|event| event.to_string().contains("item_received"))
        );
    }

    /// With the feature: no runner before `direct_test_relay`, and any
    /// non-local relay host is refused.
    #[cfg(feature = "direct-test")]
    #[test]
    fn direct_test_relay_is_required_and_local_only() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0"}),
        );
        let status = invoke(&mut bridge, &directory.0, "direct_status", json!({}));
        assert_eq!(status["runner"], json!(false), "{status}");
        let refused = match bridge.dispatch(
            &directory.0,
            "direct_test_relay",
            &json!({"url": "https://example.com:443", "quic_port": 7842, "cert": "00"}).to_string(),
        ) {
            Ok(_) => panic!("a non-local relay was accepted"),
            Err(error) => error,
        };
        assert!(!refused.to_string().contains("example"), "{refused}");
        // Finding 5: a userinfo trick must not pass as local either.
        let refused = match bridge.dispatch(
            &directory.0,
            "direct_test_relay",
            &json!({"url": "https://localhost:1@example.com:443", "quic_port": 7842, "cert": "00"})
                .to_string(),
        ) {
            Ok(_) => panic!("a userinfo relay URL was accepted"),
            Err(error) => error,
        };
        assert!(!refused.to_string().contains("example"), "{refused}");
        let status = invoke(&mut bridge, &directory.0, "direct_status", json!({}));
        assert_eq!(status["runner"], json!(false), "{status}");
        // Turning it on without a runner is refused, one way or the other.
        if let Ok(answer) =
            bridge.dispatch(&directory.0, "direct_set", &json!({"on": true}).to_string())
        {
            assert!(!answer.ok, "direct_set succeeded without a runner");
        }
        let made = invoke(
            &mut bridge,
            &directory.0,
            "direct_test_relay",
            json!({"url": "https://127.0.0.1:9", "quic_port": 9, "cert": "00"}),
        );
        assert_eq!(made, json!({"runner": true}));
        let status = invoke(&mut bridge, &directory.0, "direct_status", json!({}));
        assert_eq!(status["runner"], json!(true), "{status}");
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    /// T6: unwinding is on, and no panic setting hides in the workspace
    /// files. (The abort profile refusing to build is checked by hand:
    /// `cargo check -p pathweft-android --config 'profile.dev.panic="abort"'`.)
    #[test]
    fn abort_is_refused() {
        if !cfg!(panic = "unwind") {
            panic!("the trial needs unwinding");
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(!manifest.contains("panic"), "root Cargo.toml sets panic");
        for name in ["config.toml", "config"] {
            let config = root.join(".cargo").join(name);
            if let Ok(text) = fs::read_to_string(&config) {
                assert!(!text.contains("panic"), ".cargo/{name} sets panic");
            }
        }
    }

    /// T7 (guard): no logger installation and no JNI context anywhere in
    /// the three crates. The banned words are built from parts so this
    /// test does not match itself.
    #[test]
    fn no_logger_and_no_jni_context() {
        let banned: Vec<String> = [
            format!("{}_logger", "set"),
            ["tracing_", "subscriber"].concat(),
            ["install_android_jni_", "context"].concat(),
            ["initialize_android_", "context"].concat(),
            format!("{}_boxed_logger", "set"),
            ["set_global_", "default"].concat(),
            ["subscriber::set_", "global_default"].concat(),
        ]
        .to_vec();
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut stack = vec![
            crate_dir.join("src"),
            crate_dir.join("../pathweft-node/src"),
            crate_dir.join("../pathweft-iroh-trial/src"),
        ];
        let mut files = 0;
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files += 1;
                    let text = fs::read_to_string(&path).unwrap();
                    for word in &banned {
                        assert!(
                            !text.contains(word.as_str()),
                            "a banned call appeared in a trial crate source"
                        );
                    }
                }
            }
        }
        assert!(files > 10, "only {files} sources scanned");
        assert!(crate_dir.join("src/direct.rs").exists());
    }

    /// T8: `stop` ends the runner before the internet service ends,
    /// and a following start works.
    #[test]
    fn stop_ends_the_runner_before_internet() {
        let mut pair = direct_pair();
        direct_begin_run(&pair);
        let shared = pair
            .alice
            .host
            .as_ref()
            .unwrap()
            .internet
            .as_ref()
            .unwrap()
            .shared
            .clone();
        let runner = pair.alice_runner.clone();
        let watcher = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !shared.is_closed() {
                assert!(
                    Instant::now() < deadline,
                    "the internet service never ended"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let at_stop = runner.stop_at.lock().unwrap().to_owned();
            (Instant::now(), at_stop)
        });
        invoke(&mut pair.alice, &pair.alice_dir, "stop", json!({}));
        let (internet_closed_at, runner_stopped_at) = watcher.join().unwrap();
        let runner_stopped_at = runner_stopped_at.expect("the runner was never told to stop");
        assert!(
            runner_stopped_at <= internet_closed_at,
            "the internet service ended before the runner was told to stop"
        );
        let restarted = invoke(
            &mut pair.alice,
            &pair.alice_dir,
            "start",
            json!({"listen": "127.0.0.1:0"}),
        );
        assert!(restarted.is_object(), "{restarted}");
        invoke(&mut pair.alice, &pair.alice_dir, "stop", json!({}));
        invoke(&mut pair.bob, &pair.bob_dir, "stop", json!({}));
        let _ = fs::remove_dir_all(&pair.root);
    }

    /// delivery check (E-101): the app's phone values come with the start and with a change of
    /// the time zone; the next report names them.
    #[test]
    fn a_start_and_a_clock_change_bring_the_phone_values() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let owner = pathweft_core::Identity::from_seed([9; 32]).unwrap();
        let start = |app: &str| {
            json!({"listen":"127.0.0.1:0", "check_owner_key": owner.public_key().to_string(),
                   "check_device": {"utc_offset_secs": 19_800, "phone_model": "Pixel test",
                                    "android_version": "17", "app_version": app}})
        };
        invoke(&mut bridge, &directory.0, "start", start("0.3.18"));
        invoke(
            &mut bridge,
            &directory.0,
            "check_set",
            json!({"on": true, "utc_offset": 19_800, "app_version": "0.3.18"}),
        );
        // A restart leaves a new row, so that "Send now" makes a report with the values of then.
        let next_report = |bridge: &mut Bridge| {
            let mut report = Value::Null;
            wait_for("a report with the new start", || {
                invoke(bridge, &directory.0, "check_send_now", json!({}));
                report =
                    invoke(bridge, &directory.0, "check_status", json!({}))["last_report"].clone();
                report["app"] != "0.3.18" && !report.is_null()
            });
            report
        };
        invoke(&mut bridge, &directory.0, "stop", json!({}));
        invoke(&mut bridge, &directory.0, "start", start("0.3.19"));
        let report = next_report(&mut bridge);
        assert_eq!(report["app"], "0.3.19");
        assert_eq!(report["utc_offset"], "+05:30");

        invoke(&mut bridge, &directory.0, "stop", json!({}));
        invoke(&mut bridge, &directory.0, "start", start("0.3.19"));
        // "Send now" adds no third waiting report, so the two made so far are uploaded first.
        loop {
            let next = invoke(&mut bridge, &directory.0, "check_next_upload", json!({}));
            if next["action"] != "put" {
                break;
            }
            let done = json!({"id": next["id"], "ok": true});
            invoke(&mut bridge, &directory.0, "check_uploaded", done);
        }
        invoke(
            &mut bridge,
            &directory.0,
            "check_device",
            json!({"utc_offset_secs": 999_999, "app_version": "0.3.20"}),
        );
        let mut report = Value::Null;
        wait_for("a report after the change", || {
            invoke(&mut bridge, &directory.0, "check_send_now", json!({}));
            report =
                invoke(&mut bridge, &directory.0, "check_status", json!({}))["last_report"].clone();
            report["app"] == "0.3.20"
        });
        assert_eq!(report["utc_offset"], "+15:00");
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    /// The Network screen (D-56) reads everything with this one request.
    #[test]
    fn the_network_screen_gets_its_answer_from_the_node() {
        let directory = TestDirectory::new();
        let (alice_path, bob_path) = (directory.0.join("a"), directory.0.join("b"));
        let (mut alice, mut bob) = (Bridge::default(), Bridge::default());
        invoke(&mut alice, &alice_path, "identity", json!({}));
        let bob_id = invoke(&mut bob, &bob_path, "identity", json!({}));
        let start = json!({"listen":"127.0.0.1:0","contacts":[bob_id["public_key"]]});
        invoke(&mut alice, &alice_path, "start", start);
        let ask = json!({"command":"network","watching":true});
        let seen = invoke(&mut alice, &alice_path, "request", ask);
        assert_eq!(seen["people"], json!([{"id": bob_id["id"]}]));
        assert_eq!(
            (&seen["finds_paths"], &seen["relay"]),
            (&json!(true), &json!(true))
        );
        assert_eq!(seen["lately"], json!([]));
        assert!(seen["since_ms"].as_u64().unwrap() <= seen["now_ms"].as_u64().unwrap());
        invoke(&mut alice, &alice_path, "stop", json!({}));
    }

    /// The restart screens (Kotlin `SecureSessions`, `NodeController`) send these four commands through the
    /// generic `request` operation. With forward secrecy off on Android (the product setting) `sessions` is
    /// empty and the other three are refused by the node, not by the parser: a misspelt command would fail
    /// with "invalid control request" instead.
    #[test]
    fn restart_commands_reach_the_node_and_are_refused_while_forward_secrecy_is_off() {
        let directory = TestDirectory::new();
        let alice_path = directory.0.join("a");
        let bob_path = directory.0.join("b");
        let mut alice = Bridge::default();
        let mut bob = Bridge::default();
        invoke(&mut alice, &alice_path, "identity", json!({}));
        let bob_id = invoke(&mut bob, &bob_path, "identity", json!({}));
        let status = invoke(
            &mut alice,
            &alice_path,
            "start",
            plain_mode(json!({"listen":"127.0.0.1:0","contacts":[bob_id["public_key"]]})),
        );
        assert_eq!(status["sessions"]["enabled"], false);
        let sessions = invoke(
            &mut alice,
            &alice_path,
            "request",
            json!({"command":"sessions"}),
        );
        assert_eq!(sessions, json!({"forward_secrecy":false,"sessions":[]}));
        let contact = bob_id["id"].clone();
        for request in [
            json!({"command":"set_strict_restart","contact":contact,"strict":true}),
            json!({"command":"approve_restart","contact":contact,"received_ms":1}),
            json!({"command":"reject_restart","contact":contact,"received_ms":1}),
        ] {
            let response = alice
                .dispatch(&alice_path, "request", &request.to_string())
                .unwrap();
            assert!(!response.ok, "{request} should be refused");
            assert_eq!(
                response.error.as_deref(),
                Some("forward secrecy is not enabled"),
                "{request}"
            );
        }
        invoke(&mut alice, &alice_path, "stop", json!({}));
    }

    /// The `sessions` row fields the Kotlin model reads, from a real node with forward secrecy on (started
    /// directly: the Android host keeps it off), and a strict flag that reads back after `set_strict_restart`.
    #[test]
    fn sessions_rows_carry_the_fields_the_android_restart_screens_read() {
        let directory = TestDirectory::new();
        let node_path = directory.0.join("n");
        let bob_path = directory.0.join("b");
        let mut bob = Bridge::default();
        let bob_id = invoke(&mut bob, &bob_path, "identity", json!({}));
        identity(&node_path).unwrap();
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let config = Config {
            name: "RestartUi".into(),
            identity: node_path.join("identity.key"),
            control_socket: node_path.join("control.sock"),
            listen: "127.0.0.1:0".parse().unwrap(),
            relay: true,
            contacts: vec![bob_id["public_key"].as_str().unwrap().parse().unwrap()],
            routes: Vec::new(),
            links: Vec::new(),
            discovery: false,
            powered: true,
            mailbox: None,
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: true,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        let node = runtime
            .block_on(Node::start(config, Arc::new(|_| {})))
            .unwrap();
        assert_eq!(node.status()["sessions"]["enabled"], true);
        let rows = |node: &Node| {
            let response = runtime.block_on(node.request(Request::Sessions));
            assert!(response.ok, "{:?}", response.error);
            response.result.unwrap()
        };
        let listed = rows(&node);
        assert_eq!(listed["forward_secrecy"], true);
        let row = &listed["sessions"][0];
        assert_eq!(row["id"], bob_id["id"]);
        assert_eq!(row["strict_restart"], false);
        assert!(row["restart_request"].is_null());
        assert!(row["restart_pending"].is_null());
        assert_eq!(row["peer_silent"], false);
        assert_eq!(row["restarts"], json!([]));
        assert!(row["conversation"].is_string() && row["session"].is_string());
        let contact: NodeId = serde_json::from_value(bob_id["id"].clone()).unwrap();
        let strict = runtime.block_on(
            node.request(
                serde_json::from_value(
                    json!({"command":"set_strict_restart","contact":contact,"strict":true}),
                )
                .unwrap(),
            ),
        );
        assert!(strict.ok, "{:?}", strict.error);
        assert_eq!(rows(&node)["sessions"][0]["strict_restart"], true);
        // No request is waiting, so approving or rejecting is an error the app shows as it is.
        for command in ["approve_restart", "reject_restart"] {
            let response = runtime.block_on(
                node.request(
                    serde_json::from_value(
                        json!({"command":command,"contact":contact,"received_ms":1}),
                    )
                    .unwrap(),
                ),
            );
            assert!(!response.ok, "{command} without a request");
        }
        runtime.block_on(node.shutdown()).unwrap();
    }

    #[test]
    fn android_hosts_queue_and_collect_from_a_discovered_mailbox() {
        let directory = TestDirectory::new();
        let alice_path = directory.0.join("a");
        let bob_path = directory.0.join("b");
        let relay_path = directory.0.join("r");
        let mut alice = Bridge::default();
        let mut bob = Bridge::default();
        let alice_id = invoke(&mut alice, &alice_path, "identity", json!({}));
        let bob_id = invoke(&mut bob, &bob_path, "identity", json!({}));
        let alice_key = invoke(&mut alice, &alice_path, "mailbox_identity", json!({}));
        let bob_key = invoke(&mut bob, &bob_path, "mailbox_identity", json!({}));
        let relay_identity = identity(&relay_path).unwrap();
        let relay_key = relay_identity.public_key();
        let label = Uuid::new_v4();
        let relay_runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let relay_config = Config {
            name: "Relay".into(),
            identity: relay_path.join("identity.key"),
            control_socket: relay_path.join("control.sock"),
            listen: "127.0.0.1:0".parse().unwrap(),
            relay: true,
            contacts: Vec::new(),
            routes: Vec::new(),
            links: Vec::new(),
            discovery: true,
            powered: true,
            mailbox: Some(pathweft_node::MailboxConfig {
                max_wait_ms: pathweft_node::DEFAULT_WAIT_MS,
                trusted_wall_clock: true,
                idle_removal_ms: pathweft_node::DEFAULT_IDLE_REMOVAL_MS,
            }),
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: [&alice_key, &bob_key]
                .into_iter()
                .map(|key| key["public_key"].as_str().unwrap().parse().unwrap())
                .collect(),
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        let relay = relay_runtime
            .block_on(Node::start(relay_config, Arc::new(|_| {})))
            .unwrap();
        let relay_address = relay.status()["listen"].as_str().unwrap().to_owned();
        assert!(
            relay_runtime
                .block_on(relay.request(Request::RegisterMailbox {
                    label,
                    public_key: bob_key["public_key"].as_str().unwrap().parse().unwrap(),
                }))
                .ok
        );

        let client_settings = |peer: &Value, labels: &[Uuid]| {
            plain_mode(json!({
                "listen": "127.0.0.1:0",
                "contacts": [peer["public_key"]],
                "discovery": true,
                "mailbox_client": {"relay": {"public_key": relay_key}, "pickup_labels": labels},
            }))
        };
        let connect = |bridge: &mut Bridge, directory: &Path, settings: Value| {
            let status = invoke(bridge, directory, "start", settings);
            assert!(
                relay_runtime
                    .block_on(relay.request(Request::LinkUp {
                        address: status["listen"].as_str().unwrap().parse().unwrap(),
                        kind: pathweft_node::DiscoveryLinkKind::Lan,
                        expected_peer: None,
                    }))
                    .ok
            );
            invoke(
                bridge,
                directory,
                "request",
                json!({"command":"link_up", "address":relay_address, "kind":"lan"}),
            );
        };
        connect(&mut alice, &alice_path, client_settings(&bob_id, &[]));
        wait_for("relay link binding", || {
            relay.status()["discovery"]["neighbours"] == 1
        });
        let message = "collected by the Android host";
        let queued = invoke(
            &mut alice,
            &alice_path,
            "request",
            json!({
                "command": "queue_mailbox", "to": bob_id["id"], "message": message,
                "label": label, "relay": {"public_key": relay_key},
            }),
        );
        assert_eq!(
            queued["expires_at_ms"].as_u64().unwrap() - queued["created_at_ms"].as_u64().unwrap(),
            pathweft_node::DEFAULT_WAIT_MS
        );
        let outbox = |sender: &mut Bridge| {
            invoke(sender, &alice_path, "request", json!({"command": "outbox"}))
        };
        wait_for("sealed deposit while Bob is offline", || {
            outbox(&mut alice)["entries"][0]["mailbox"]["relay_result"] == "stored"
        });
        assert!(bob.host.is_none());
        assert_eq!(relay.status()["mailbox"]["stored"], 1);
        assert_eq!(outbox(&mut alice)["entries"][0]["state"], "unconfirmed");

        let bob_settings = client_settings(&alice_id, &[label]);
        connect(&mut bob, &bob_path, bob_settings.clone());
        wait_for("save confirmation at the relay", || {
            relay.status()["mailbox"]["retired"] == 1
        });
        wait_for("recipient delivery receipt", || {
            outbox(&mut alice)["entries"][0]["state"] == "delivered"
        });
        invoke(&mut bob, &bob_path, "stop", json!({}));
        invoke(&mut bob, &bob_path, "start", bob_settings);
        let inbox = invoke(&mut bob, &bob_path, "request", json!({"command":"inbox"}));
        assert_eq!(inbox["entries"].as_array().unwrap().len(), 1);
        let read = invoke(
            &mut bob,
            &bob_path,
            "request",
            json!({
                "command":"inbox_read", "message_id":queued["message_id"],
            }),
        );
        assert_eq!(read["text"], message);
        invoke(&mut alice, &alice_path, "stop", json!({}));
        invoke(&mut bob, &bob_path, "stop", json!({}));
        relay_runtime.block_on(relay.shutdown()).unwrap();
    }

    #[test]
    fn contact_card_qr_parse_and_code_through_the_bridge() {
        let one = std::env::temp_dir().join(format!("pw-contact-a-{}", std::process::id()));
        let two = std::env::temp_dir().join(format!("pw-contact-b-{}", std::process::id()));
        let mut bridge = Bridge::default();
        let card = |dir: &Path, bridge: &mut Bridge| {
            bridge
                .dispatch(dir, "contact_card", r#"{"name":"phone"}"#)
                .unwrap()
                .result
                .unwrap()
        };
        let a = card(&one, &mut bridge);
        let b = card(&two, &mut bridge);
        let rows = a["qr"].as_array().unwrap();
        assert!(
            rows.len() >= 21 + 8 && rows.iter().all(|r| r.as_str().unwrap().len() == rows.len())
        );
        let peer = |dir: &Path, card: &Value, bridge: &mut Bridge, op: &str| {
            bridge.dispatch(dir, op, &json!({"peer":card["card"]}).to_string())
        };
        let a_reads_b = peer(&one, &b, &mut bridge, "contact_parse")
            .unwrap()
            .result
            .unwrap();
        let b_reads_a = peer(&two, &a, &mut bridge, "verification_code")
            .unwrap()
            .result
            .unwrap();
        assert_eq!(a_reads_b["name"], "phone");
        assert_eq!(
            a_reads_b["code"], b_reads_a["code"],
            "both devices show the same code"
        );
        assert!(
            peer(&one, &a, &mut bridge, "contact_parse").is_err(),
            "own card rejected"
        );
        assert!(
            bridge
                .dispatch(
                    &one,
                    "contact_parse",
                    r#"{"peer":"pathweft:contact/1/zz/0000"}"#
                )
                .is_err()
        );
        // Old cards and old 64-hex contacts get the migration messages; nothing is accepted.
        let old_key = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";
        for (peer, message) in [
            (
                format!("pathweft:contact/1/{old_key}/89cc/alice"),
                "version 1 cards are no longer accepted; ask the person for a new card",
            ),
            (
                old_key.to_owned(),
                "public keys are now 128 hex characters (two keys); re-add this contact from a new card",
            ),
        ] {
            for op in ["contact_parse", "verification_code"] {
                let error = bridge
                    .dispatch(&one, op, &json!({"peer":peer}).to_string())
                    .err()
                    .unwrap()
                    .to_string();
                assert!(error.contains(message), "{op}: {error}");
            }
        }
        assert!(
            bridge
                .dispatch(&one, "contact_card", r#"{"name":"bad name"}"#)
                .is_err()
        );
        assert!(
            bridge.host.is_none(),
            "contact operations never start a node"
        );
        std::fs::remove_dir_all(one).unwrap();
        std::fs::remove_dir_all(two).unwrap();
    }
    #[test]
    fn a_phone_always_relays_and_private_path_injection_is_rejected() {
        for saved in ["{}", r#"{"relay":true}"#, r#"{"relay":false}"#] {
            let settings: Settings = serde_json::from_str(saved).unwrap();
            assert!(settings.config(Path::new("/tmp/x")).relay, "{saved}");
        }
        assert!(serde_json::from_str::<Settings>(r#"{"identity":"/other/key"}"#).is_err());
    }
    #[test]
    fn settings_require_128_hex_contacts() {
        let own = Identity::generate().unwrap().public_key();
        let ok = json!({"contacts":[own]}).to_string();
        assert_eq!(
            serde_json::from_str::<Settings>(&ok).unwrap().contacts,
            [own]
        );
        let old =
            r#"{"contacts":["0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20"]}"#;
        let error = serde_json::from_str::<Settings>(old)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("public keys are now 128 hex characters"),
            "{error}"
        );
    }
    #[test]
    fn old_single_key_identity_is_refused_then_archived_and_replaced() {
        use std::os::unix::fs::OpenOptionsExt;
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        storage::private_directory(&directory.0).unwrap();
        let old = r#"{"version":1,"secret_key":"0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20"}"#;
        for (name, text) in [
            ("identity.key", old),
            ("mailbox.key", old),
            ("control.sock.inbox.json", "{}"),
            ("control.sock.apps.json", "{}"),
        ] {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(directory.0.join(name))
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }
        let error = bridge
            .dispatch(&directory.0, "identity", "{}")
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("old single-key identity"), "{error}");
        assert_eq!(
            fs::read_to_string(directory.0.join("identity.key")).unwrap(),
            old
        );

        let result = invoke(&mut bridge, &directory.0, "archive_old_identity", json!({}));
        let archive = PathBuf::from(result["archived_to"].as_str().unwrap());
        assert!(archive.starts_with(&directory.0));
        for name in [
            "identity.key",
            "mailbox.key",
            "control.sock.inbox.json",
            "control.sock.apps.json",
        ] {
            assert!(archive.join(name).exists(), "{name}");
            assert!(!directory.0.join(name).exists(), "{name}");
        }
        assert_eq!(
            fs::read_to_string(archive.join("identity.key")).unwrap(),
            old
        );
        assert_eq!(
            fs::metadata(&archive).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // A fresh two-key identity is created on the next call.
        let fresh = invoke(&mut bridge, &directory.0, "identity", json!({}));
        assert_eq!(fresh["public_key"].as_str().unwrap().len(), 128);
        // Nothing old is left, and a running node is never archived under.
        assert!(
            bridge
                .dispatch(&directory.0, "archive_old_identity", "{}")
                .is_err()
        );
    }
    #[test]
    fn saved_settings_without_the_newer_fields_still_load_with_the_new_defaults() {
        let old =
            r#"{"name":"Phone","listen":"0.0.0.0:0","relay":false,"contacts":[],"routes":[]}"#;
        let settings: Settings = serde_json::from_str(old).unwrap();
        assert!(settings.links.is_empty() && !settings.powered, "a phone");
        // E-41/E-42/D-49: fields the saved settings never named are on.
        assert!(settings.discovery && settings.forward_secrecy);
        let config = settings.config(Path::new("/tmp/x"));
        assert!(config.links.is_empty() && !config.powered);
        assert!(config.discovery && config.forward_secrecy);
        assert_eq!(
            config.adapter_socket,
            Some(Path::new("/tmp/x").join(ADAPTER_SOCKET_FILE))
        );
        // An explicit false is kept; Protected Links and its adapter socket are always on.
        let off =
            serde_json::from_str::<Settings>(r#"{"discovery":false,"forward_secrecy":false}"#)
                .unwrap()
                .config(Path::new("/tmp/x"));
        assert!(!off.discovery && !off.forward_secrecy);
        assert_eq!(
            off.adapter_socket,
            Some(Path::new("/tmp/x").join(ADAPTER_SOCKET_FILE))
        );
        let on = serde_json::from_str::<Settings>(r#"{"discovery":true}"#)
            .unwrap()
            .config(Path::new("/tmp/x"));
        assert!(on.discovery && on.links.is_empty());
        let new = r#"{"powered":true,"links":[{"address":"127.0.0.1:47101","kind":"ble"}]}"#;
        let config = serde_json::from_str::<Settings>(new)
            .unwrap()
            .config(Path::new("/tmp/x"));
        assert!(config.powered && config.links.len() == 1);
        assert!(
            serde_json::from_str::<Settings>(r#"{"links":[{"address":"127.0.0.1:1","kind":"x"}]}"#)
                .is_err()
        );
    }

    /// E-2/E-42: with forward secrecy on, the node queues its own `hello` key offers in the same
    /// outbox the phone lists. Kotlin (`SavedMessages.parseOutgoing`) hides every entry whose
    /// `kind` is not `message`, so the listing must tag the hello and the person's own message.
    #[test]
    fn the_outbox_listing_tags_hello_entries_and_messages_so_the_app_can_hide_hellos() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let peer = Identity::generate().unwrap();
        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0", "contacts": [peer.public_key()], "forward_secrecy": true}),
        );
        invoke(
            &mut bridge,
            &directory.0,
            "request",
            json!({"command": "queue", "to": peer.id(), "message": "hi", "ttl_ms": 60_000}),
        );
        let mut kinds = Vec::new();
        wait_for("a hello entry in the outbox listing", || {
            let listing = invoke(
                &mut bridge,
                &directory.0,
                "request",
                json!({"command": "outbox"}),
            );
            kinds = listing["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["kind"].as_str().unwrap_or("").to_owned())
                .collect();
            kinds.iter().any(|kind| kind == "hello")
        });
        assert!(kinds.iter().any(|kind| kind == "message"), "{kinds:?}");
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    /// An upgraded phone's saved settings (routes, links, feeds, no switches) must still validate
    /// and start under the new defaults; otherwise the app would not come up after the update.
    #[test]
    fn old_shape_saved_settings_still_validate_and_start_under_the_new_defaults() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let peer = Identity::generate().unwrap();
        let old = json!({
            "name": "Phone", "listen": "127.0.0.1:0", "relay": false,
            "contacts": [peer.public_key()],
            "routes": [{"destination": peer.id(), "via": "127.0.0.1:47101"}],
            "links": [{"address": "127.0.0.1:47102", "kind": "lan"}],
            "feeds": {"sync_from": ["127.0.0.1:47103"], "neighbours": []},
        });
        invoke(&mut bridge, &directory.0, "validate", old.clone());
        let status = invoke(&mut bridge, &directory.0, "start", old);
        assert_eq!(status["relay"], true, "a switch saved off counts no more");
        assert_eq!(status["forward_secrecy"], true);
        assert_eq!(status["discovery"]["enabled"], true);
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    #[test]
    fn invalid_settings_are_rejected_without_starting_or_stopping_a_host() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        assert!(
            bridge
                .dispatch(&directory.0, "validate", r#"{"name":"bad name"}"#)
                .is_err()
        );
        assert!(bridge.host.is_none());
        bridge.dispatch(&directory.0, "start", "{}").unwrap();
        let address = bridge.host.as_ref().unwrap().node.status()["listen"].clone();
        assert!(
            bridge
                .dispatch(
                    &directory.0,
                    "validate",
                    r#"{"routes":[{"destination":"invalid","via":"127.0.0.1:1"}]}"#
                )
                .is_err()
        );
        assert_eq!(
            bridge.host.as_ref().unwrap().node.status()["listen"],
            address
        );
        bridge.dispatch(&directory.0, "stop", "{}").unwrap();
    }
    #[test]
    fn native_host_start_toggle_stop_and_identity_persistence() {
        let directory = TestDirectory::new();
        assert!(!directory.0.exists());
        let mut bridge = Bridge::default();
        let first = bridge
            .dispatch(&directory.0, "identity", "{}")
            .unwrap()
            .result
            .unwrap();
        let started = bridge
            .dispatch(&directory.0, "start", r#"{"listen":"127.0.0.1:0"}"#)
            .unwrap();
        assert!(started.ok);
        let response = bridge
            .dispatch(
                &directory.0,
                "request",
                r#"{"command":"relay","enabled":false}"#,
            )
            .unwrap();
        assert_eq!(response.result.unwrap()["relay"], false);
        assert!(bridge.dispatch(&directory.0, "stop", "{}").unwrap().ok);
        assert!(!directory.0.join("control.sock").exists());
        let restored = bridge
            .dispatch(&directory.0, "identity", "{}")
            .unwrap()
            .result
            .unwrap();
        assert_eq!(first, restored);
    }

    fn feed_card(name: &str) -> (String, String) {
        let key = pathweft_core::FeedPublicKey::from_bytes(
            pathweft_core::SigningKey::generate()
                .unwrap()
                .public_bytes(),
        );
        let card = pathweft_core::FeedCard::new(key, Some(name.into())).unwrap();
        (card.to_string(), key.to_string())
    }

    #[test]
    fn the_feed_card_used_by_the_android_ui_test_is_valid() {
        // android/app/src/androidTest/.../ControlUiTest.kt pastes this card; keep the two in step.
        let card = "pathweft:feed/1/d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a/4f42/news";
        let parsed = pathweft_core::FeedCard::parse(card).unwrap();
        assert_eq!(parsed.name.as_deref(), Some("news"));
        assert_eq!(parsed.to_string(), card);
    }

    #[test]
    fn a_phone_always_gets_a_private_feed_store_that_never_serves_catch_up() {
        let state = Path::new("/tmp/pw-feeds-default");
        let feeds = serde_json::from_str::<Settings>("{}")
            .unwrap()
            .config(state)
            .feeds
            .expect("feeds are always configured");
        assert_eq!(feeds.dir, state.join("feeds"));
        assert!(feeds.trusted_wall_clock && !feeds.serve_neighbours);
        assert!(feeds.sync_from.is_empty() && feeds.neighbours.is_empty());
        assert_eq!(feeds.sync_interval_secs, 300);

        // An app may choose relays and neighbours, never the store or the serving switches.
        let chosen = serde_json::from_str::<Settings>(
            r#"{"feeds":{"sync_from":["10.0.0.5:47001"],"neighbours":["10.0.0.6:47002"]}}"#,
        )
        .unwrap()
        .config(state)
        .feeds
        .unwrap();
        assert_eq!(chosen.sync_from, ["10.0.0.5:47001".parse().unwrap()]);
        assert_eq!(chosen.neighbours, ["10.0.0.6:47002".parse().unwrap()]);
        assert!(!chosen.serve_neighbours && chosen.trusted_wall_clock);
        for injected in [
            r#"{"feeds":{"dir":"/elsewhere"}}"#,
            r#"{"feeds":{"serve_neighbours":true}}"#,
            r#"{"feeds":{"trusted_wall_clock":false}}"#,
            r#"{"feeds":{"sync":["10.0.0.5:47001"]}}"#,
            r#"{"feeds":{"sync_from":["relay.example:47001"]}}"#,
            r#"{"feeds":{"sync_from":["not an address"]}}"#,
        ] {
            assert!(
                serde_json::from_str::<Settings>(injected).is_err(),
                "{injected}"
            );
        }
    }

    #[test]
    fn invalid_feed_settings_are_rejected_by_validation() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let relays = |count: u16| -> Vec<String> {
            (0..count)
                .map(|n| format!("10.0.0.1:{}", 47_000 + n))
                .collect()
        };
        let valid = json!({"feeds":{"sync_from": relays(8), "neighbours": relays(16)}});
        assert_eq!(
            invoke(&mut bridge, &directory.0, "validate", valid)["valid"],
            true
        );
        let default = json!({});
        assert_eq!(
            invoke(&mut bridge, &directory.0, "validate", default)["valid"],
            true
        );
        for (invalid, reason) in [
            (json!({"feeds":{"sync_from": relays(9)}}), "at most 8"),
            (json!({"feeds":{"neighbours": relays(17)}}), "at most 16"),
            (
                json!({"feeds":{"sync_from": ["10.0.0.1:47001", "10.0.0.1:47001"]}}),
                "duplicate",
            ),
            (json!({"feeds":{"sync_from": ["10.0.0.1:0"]}}), "port"),
            (json!({"feeds":{"neighbours": ["10.0.0.1:0"]}}), "port"),
        ] {
            let Err(error) = bridge.dispatch(&directory.0, "validate", &invalid.to_string()) else {
                panic!("{invalid} was accepted");
            };
            assert!(
                format!("{error:#}").contains(reason),
                "{invalid}: {error:#}"
            );
        }
        assert!(bridge.host.is_none());
    }

    #[test]
    fn a_phone_follows_lists_reads_and_unfollows_a_feed_through_the_bridge() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let request = |bridge: &mut Bridge, payload: Value| {
            bridge
                .dispatch(&directory.0, "request", &payload.to_string())
                .unwrap()
        };
        let feed_ok = |bridge: &mut Bridge, payload: Value| {
            let response = request(bridge, payload.clone());
            assert!(response.ok, "{payload} failed: {:?}", response.error);
            response.result.unwrap()
        };
        // Feed requests need the node.
        assert!(
            bridge
                .dispatch(&directory.0, "request", r#"{"command":"feed_list"}"#)
                .is_err()
        );
        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen":"127.0.0.1:0"}),
        );
        assert!(directory.0.join("feeds").is_dir());
        assert_eq!(
            feed_ok(&mut bridge, json!({"command":"feed_list"})),
            json!([])
        );

        let (card, key) = feed_card("news");
        let followed = feed_ok(&mut bridge, json!({"command":"feed_follow","card":card}));
        assert_eq!(followed["followed"], key);
        assert_eq!(followed["name"], "news");
        let listed = feed_ok(&mut bridge, json!({"command":"feed_list"}));
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["key"], key);
        assert_eq!(listed[0]["name"], "news");
        assert_eq!(listed[0]["posts"], 0);
        assert!(listed[0]["warning"].is_null());
        let read = feed_ok(&mut bridge, json!({"command":"feed_read","key":key}));
        assert_eq!(read["posts"], json!([]));

        // A contact card is never accepted as a feed, and a failed follow changes nothing.
        let contact = invoke(
            &mut bridge,
            &directory.0,
            "contact_card",
            json!({"name":"phone"}),
        );
        let refused = request(
            &mut bridge,
            json!({"command":"feed_follow","card":contact["card"]}),
        );
        assert!(!refused.ok);
        // The Android UI test looks for these words in the message it shows.
        assert!(
            refused.error.as_deref().unwrap().contains("feed card"),
            "{:?}",
            refused.error
        );
        assert_eq!(
            feed_ok(&mut bridge, json!({"command":"feed_list"}))
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // The follow list survives a restart of the node.
        invoke(&mut bridge, &directory.0, "stop", json!({}));
        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen":"127.0.0.1:0"}),
        );
        assert_eq!(
            feed_ok(&mut bridge, json!({"command":"feed_list"}))[0]["key"],
            key
        );

        let removed = feed_ok(&mut bridge, json!({"command":"feed_unfollow","key":key}));
        assert_eq!(removed["unfollowed"], key);
        assert_eq!(
            feed_ok(&mut bridge, json!({"command":"feed_list"})),
            json!([])
        );
        assert!(!request(&mut bridge, json!({"command":"feed_read","key":key})).ok);
        let status = feed_ok(&mut bridge, json!({"command":"status"}));
        assert_eq!(status["feeds"]["serve_neighbours"], false);
        assert_eq!(status["feeds"]["trusted_wall_clock"], true);
        assert_eq!(status["feeds"]["publisher"], false);
        assert_eq!(status["feeds"]["sync_from"], json!([]));
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    #[test]
    fn text_received_events_survive_a_burst_of_other_events_in_arrival_order() {
        let mut buffer = EventBuffer::default();
        buffer.push(json!({"event": "text_received", "details": {"text": "first"}}));
        buffer.push(json!({"event":"group_message_received"}));
        buffer.push(json!({"event":"group_invitation_ready"}));
        for i in 0..100 {
            let name = if i % 2 == 0 {
                "hello_received"
            } else {
                "session_established"
            };
            buffer.push(json!({"event": name, "details": {"seq": i}}));
        }
        buffer.push(json!({"event": "text_received", "details": {"text": "second"}}));
        for i in 100..110 {
            buffer.push(json!({"event": "forwarded", "details": {"seq": i}}));
        }

        let drained = buffer.drain();
        assert_eq!(drained.len(), 4 + EVENT_CAPACITY);
        assert_eq!(drained[0]["event"], "text_received");
        assert_eq!(drained[0]["details"]["text"], "first");
        assert_eq!(drained[1]["event"], "group_message_received");
        assert_eq!(drained[2]["event"], "group_invitation_ready");
        for (offset, seq) in (46..100).enumerate() {
            assert_eq!(drained[3 + offset]["details"]["seq"], seq);
        }
        assert_eq!(drained[57]["event"], "text_received");
        assert_eq!(drained[57]["details"]["text"], "second");
        for (offset, seq) in (100..110).enumerate() {
            assert_eq!(drained[58 + offset]["event"], "forwarded");
            assert_eq!(drained[58 + offset]["details"]["seq"], seq);
        }
        assert!(buffer.drain().is_empty());
    }

    #[test]
    fn text_received_ring_stays_bounded_independently_of_other_events() {
        let mut buffer = EventBuffer::default();
        for i in 0..(EVENT_CAPACITY + 5) {
            buffer.push(json!({"event": "text_received", "details": {"index": i}}));
        }
        let drained = buffer.drain();
        assert_eq!(drained.len(), EVENT_CAPACITY);
        for (offset, expected) in (5..(EVENT_CAPACITY + 5)).enumerate() {
            assert_eq!(drained[offset]["event"], "text_received");
            assert_eq!(drained[offset]["details"]["index"], expected);
        }

        buffer.push(json!({"event": "text_received", "details": {"index": 999}}));
        buffer.push(json!({"event": "hello_received", "details": {"seq": 1}}));
        buffer.clear();
        assert!(buffer.drain().is_empty());
    }

    #[test]
    fn nearby_ask_agreed_events_use_chat_ring_and_survive_other_bursts() {
        let mut buffer = EventBuffer::default();
        buffer.push(json!({
            "event": "nearby_ask_agreed",
            "details": {"id": "01".repeat(16), "contact": "aa".repeat(16)}
        }));
        for i in 0..100 {
            buffer.push(json!({"event": "nearby_asks_changed", "details": {"revision": i}}));
        }
        let drained = buffer.drain();
        assert_eq!(drained.len(), 1 + EVENT_CAPACITY);
        assert_eq!(drained[0]["event"], "nearby_ask_agreed");
        assert_eq!(drained[1]["event"], "nearby_asks_changed");
        assert_eq!(drained[1]["details"]["revision"], 100 - EVENT_CAPACITY);
    }

    #[test]
    fn nearby_ask_commands_are_refused_through_app_request() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"nearby": true, "discovery": true, "protected_links": true}),
        );
        for command in [
            "nearby_ask",
            "nearby_asks",
            "nearby_ask_answer",
            "nearby_ask_saved",
            "nearby_ask_dismiss",
            "nearby_ask_report_text",
            "nearby_set_asks_allowed",
        ] {
            let reply = bridge.dispatch(
                &directory.0,
                "app_request",
                &json!({
                    "channel": "com.example.other",
                    "contacts": [],
                    "request": {"command": command}
                })
                .to_string(),
            );
            assert!(
                reply.is_err() || !reply.unwrap().ok,
                "{command} must be refused through app_request"
            );
        }
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    #[test]
    fn private_sends_through_bridge_lock_are_not_stalled_by_ask_commands() {
        let dir_a = TestDirectory::new();
        let dir_b = TestDirectory::new();
        let id_a = identity(&dir_a.0).unwrap();
        let id_b = identity(&dir_b.0).unwrap();

        let mut bridge_b = Bridge::default();
        let started_b = invoke(
            &mut bridge_b,
            &dir_b.0,
            "start",
            plain_mode(json!({
                "name": "BridgeB",
                "listen": "127.0.0.1:0",
                "contacts": [id_a.public_key()],
                "nearby": false,
            })),
        );
        let addr_b = started_b["listen"].as_str().unwrap().to_owned();

        let bridge_a = Arc::new(Mutex::new(Bridge::default()));
        let addr_a = {
            let mut guard = bridge_a.lock().unwrap();
            let started_a = invoke(
                &mut guard,
                &dir_a.0,
                "start",
                plain_mode(json!({
                    "name": "BridgeA",
                    "listen": "127.0.0.1:0",
                    "contacts": [id_b.public_key()],
                    "routes": [{"destination": id_b.id(), "via": addr_b}],
                    "nearby": true,
                })),
            );
            // Trigger an immediate Nearby name save so `last_save_ms` is freshly set right
            // before Ask commands compete with private sends for the single bridge lock.
            invoke(
                &mut guard,
                &dir_a.0,
                "request",
                json!({"command": "nearby_set_name", "name": "Kite"}),
            );
            started_a["listen"].as_str().unwrap().to_owned()
        };
        invoke(
            &mut bridge_b,
            &dir_b.0,
            "request",
            json!({"command": "route", "to": id_a.id(), "via": addr_a}),
        );
        std::thread::sleep(Duration::from_millis(80));

        // Thread 1 runs Ask commands back-to-back through the shared bridge lock while
        // Thread 2 measures private `Send` calls through the very same bridge lock.
        let bridge_asks = bridge_a.clone();
        let path_asks = dir_a.0.clone();
        let ask_thread = std::thread::spawn(move || {
            for on in [false, true, false, true] {
                let mut guard = bridge_asks.lock().unwrap();
                let reply = guard
                    .dispatch(
                        &path_asks,
                        "request",
                        &json!({"command": "nearby_set_asks_allowed", "on": on}).to_string(),
                    )
                    .unwrap();
                assert!(
                    reply.ok,
                    "nearby_set_asks_allowed failed: {:?}",
                    reply.error
                );
            }
        });

        // Give the Ask thread a head start so it holds the bridge lock during a save.
        std::thread::sleep(Duration::from_millis(15));
        let mut worst_send = Duration::ZERO;
        for i in 0..3 {
            let started = Instant::now();
            let reply = {
                let mut guard = bridge_a.lock().unwrap();
                guard
                    .dispatch(
                        &dir_a.0,
                        "request",
                        &json!({
                            "command": "send",
                            "to": id_b.id(),
                            "message": format!("private through lock {i}"),
                            "timeout_ms": 5000,
                        })
                        .to_string(),
                    )
                    .unwrap()
            };
            let elapsed = started.elapsed();
            assert!(reply.ok, "private send {i} failed: {:?}", reply.error);
            worst_send = worst_send.max(elapsed);
        }
        ask_thread.join().unwrap();

        assert!(
            worst_send < Duration::from_millis(750),
            "private send through Android bridge lock was stalled for {worst_send:?} by Ask commands"
        );

        invoke(&mut bridge_a.lock().unwrap(), &dir_a.0, "stop", json!({}));
        invoke(&mut bridge_b, &dir_b.0, "stop", json!({}));
    }

    #[test]
    fn mailbox_invite_parse_validates_strictly_and_hides_secret() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let own = identity(&directory.0).unwrap();
        let relay = Identity::generate().unwrap();
        let addr: std::net::SocketAddr = "192.168.1.20:39001".parse().unwrap();

        let with_addr = InviteCard::new(
            relay.public_key(),
            pathweft_core::random_invite_secret(),
            Some(addr),
        )
        .unwrap()
        .to_string();
        let secret_hex = with_addr.split('/').nth(3).unwrap().to_owned();
        let parsed = invoke(
            &mut bridge,
            &directory.0,
            "mailbox_invite_parse",
            json!({"card": with_addr}),
        );
        assert_eq!(parsed["relay_key"], json!(relay.public_key()));
        assert_eq!(parsed["relay_id"], json!(relay.id()));
        assert_eq!(parsed["address"], json!(addr));
        assert!(!parsed.to_string().contains(&secret_hex));

        let bare = InviteCard::new(
            relay.public_key(),
            pathweft_core::random_invite_secret(),
            None,
        )
        .unwrap()
        .to_string();
        let bare_secret_hex = bare.split('/').nth(3).unwrap().to_owned();
        let parsed_bare = invoke(
            &mut bridge,
            &directory.0,
            "mailbox_invite_parse",
            json!({"card": bare}),
        );
        assert!(parsed_bare["address"].is_null());
        assert!(!parsed_bare.to_string().contains(&bare_secret_hex));

        let own_card = InviteCard::new(
            own.public_key(),
            pathweft_core::random_invite_secret(),
            Some(addr),
        )
        .unwrap()
        .to_string();
        let contact_card = ContactCard::new(relay.public_key(), Some("relay".into()))
            .unwrap()
            .to_string();
        let (feed_card, _) = feed_card("news");
        let bad_addr_card = format!(
            "{}/0.0.0.0:39001",
            InviteCard::new(
                relay.public_key(),
                pathweft_core::random_invite_secret(),
                None
            )
            .unwrap()
        );
        // Change the last checksum character to a different hex digit (replacing it with a fixed
        // '0' left the card valid whenever the checksum already ended in '0': 1 run in 16).
        let last = if bare.ends_with('0') { '1' } else { '0' };
        let bad_sum_card = format!("{}{last}", &bare[..bare.len() - 1]);

        for invalid in [
            own_card,
            contact_card,
            feed_card,
            bad_addr_card,
            bad_sum_card,
        ] {
            assert!(
                bridge
                    .dispatch(
                        &directory.0,
                        "mailbox_invite_parse",
                        &json!({"card": invalid}).to_string()
                    )
                    .is_err(),
                "{invalid} should be rejected"
            );
        }
        assert!(bridge.host.is_none());
    }

    #[test]
    fn mailbox_redeem_rejects_path_injection_and_requires_running_node() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let relay = Identity::generate().unwrap();
        let card = InviteCard::new(
            relay.public_key(),
            pathweft_core::random_invite_secret(),
            Some("127.0.0.1:39001".parse().unwrap()),
        )
        .unwrap()
        .to_string();

        assert!(
            bridge
                .dispatch(
                    &directory.0,
                    "mailbox_redeem",
                    &json!({"card": card}).to_string()
                )
                .is_err()
        );

        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0"}),
        );
        assert!(
            bridge
                .dispatch(
                    &directory.0,
                    "mailbox_redeem",
                    &json!({"card": card, "identity": "/tmp/evil.key"}).to_string()
                )
                .is_err()
        );
        assert!(
            bridge
                .dispatch(
                    &directory.0,
                    "request",
                    &json!({"command": "mailbox_redeem", "card": card, "identity": "/tmp/evil.key"})
                        .to_string()
                )
                .is_err()
        );
        invoke(&mut bridge, &directory.0, "stop", json!({}));
    }

    #[test]
    fn the_node_keeps_the_label_map_and_a_block_made_while_stopped_removes_the_label_after_start() {
        let directory = TestDirectory::new();
        let relay_path = directory.0.join("r");
        let phone_path = directory.0.join("p");
        let mut phone = Bridge::default();
        let phone_id = invoke(&mut phone, &phone_path, "identity", json!({}));
        let friend = Identity::generate().unwrap();
        let other = Identity::generate().unwrap();
        identity(&relay_path).unwrap();
        let relay_runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let relay = relay_runtime
            .block_on(Node::start(
                Config {
                    name: "Relay".into(),
                    identity: relay_path.join("identity.key"),
                    control_socket: relay_path.join("control.sock"),
                    listen: "127.0.0.1:0".parse().unwrap(),
                    relay: true,
                    contacts: Vec::new(),
                    routes: Vec::new(),
                    links: Vec::new(),
                    discovery: false,
                    powered: true,
                    mailbox: Some(pathweft_node::MailboxConfig {
                        max_wait_ms: pathweft_node::DEFAULT_WAIT_MS,
                        trusted_wall_clock: true,
                        idle_removal_ms: pathweft_node::DEFAULT_IDLE_REMOVAL_MS,
                    }),
                    pickup: None,
                    mailbox_route: None,
                    mailbox_route_contacts: Vec::new(),
                    feeds: None,
                    forward_secrecy: false,
                    strict_contacts: Vec::new(),

                    public_relay: false,
                    adapter_socket: None,
                    nearby: false,
                },
                Arc::new(|_| {}),
            ))
            .unwrap();
        let relay_addr: std::net::SocketAddr =
            relay.status()["listen"].as_str().unwrap().parse().unwrap();
        let created = relay_runtime.block_on(relay.request(Request::MailboxInviteNew {
            max_labels: Some(4),
            ttl_ms: None,
            no_expiry: false,
            max_wait_ms: None,
            address: Some(relay_addr),
            note: None,
        }));
        let card = created.result.unwrap()["card"].as_str().unwrap().to_owned();

        let settings = plain_mode(json!({
            "listen": "127.0.0.1:0",
            "contacts": [friend.public_key(), other.public_key()],
        }));
        invoke(&mut phone, &phone_path, "start", settings.clone());
        let (l1, l2) = (Uuid::new_v4(), Uuid::new_v4());
        // A contact label must be one of the labels asked for.
        let refused = phone
            .dispatch(
                &phone_path,
                "mailbox_redeem",
                &json!({"card": card, "labels": [l1],
                    "contact_labels": [{"contact": friend.id(), "label": l2}]})
                .to_string(),
            )
            .unwrap();
        assert!(!refused.ok, "a contact label outside the labels is refused");
        invoke(
            &mut phone,
            &phone_path,
            "mailbox_redeem",
            json!({"card": card, "labels": [l1, l2],
                "contact_labels": [{"contact": friend.id(), "label": l1}]}),
        );
        let map = invoke(&mut phone, &phone_path, "mailbox_contact_labels", json!({}));
        assert_eq!(
            map["contact_labels"],
            json!([{"contact": friend.id(), "label": l1}])
        );
        // The map is readable while the node is stopped, and a block made then revokes the label.
        invoke(&mut phone, &phone_path, "stop", json!({}));
        let stopped = invoke(&mut phone, &phone_path, "mailbox_contact_labels", json!({}));
        assert_eq!(stopped, map);
        let blocked = invoke(
            &mut phone,
            &phone_path,
            "contact_block",
            json!({"contact": friend.id()}),
        );
        assert_eq!(blocked["mailbox_label"], json!(l1));
        assert_eq!(blocked["mailbox_label_pending"], true);
        let waiting = invoke(&mut phone, &phone_path, "mailbox_contact_labels", json!({}));
        assert_eq!(waiting["contact_labels"], json!([]));
        assert_eq!(waiting["pending_removals"], json!([l1]));
        // After the next start the node removes it at the relay by itself.
        invoke(&mut phone, &phone_path, "start", settings);
        wait_for("the blocked contact's label to be removed", || {
            invoke(&mut phone, &phone_path, "mailbox_contact_labels", json!({}))["pending_removals"]
                == json!([])
        });
        let listed = invoke(
            &mut phone,
            &phone_path,
            "request",
            json!({"command": "mailbox_list_labels"}),
        );
        assert_eq!(listed["labels"], json!([l2]));
        // The one-off hand-over of an older Android map: the other contact's label is taken.
        let imported = invoke(
            &mut phone,
            &phone_path,
            "request",
            json!({"command": "mailbox_import_contact_labels",
                "labels": [{"contact": other.id(), "label": l2}]}),
        );
        assert_eq!(imported["imported"], 1);
        let after = invoke(&mut phone, &phone_path, "mailbox_contact_labels", json!({}));
        assert_eq!(
            after["contact_labels"],
            json!([{"contact": other.id(), "label": l2}])
        );
        let _ = phone_id;
        invoke(&mut phone, &phone_path, "stop", json!({}));
        relay_runtime.block_on(relay.shutdown()).unwrap();
    }

    #[test]
    fn android_host_redeems_invite_syncs_labels_receives_offline_copy_and_handles_revoke() {
        let directory = TestDirectory::new();
        let relay_path = directory.0.join("r");
        let sender_path = directory.0.join("s");
        let recip_path = directory.0.join("p");
        let mut sender = Bridge::default();
        let mut recip = Bridge::default();

        let sender_id = invoke(&mut sender, &sender_path, "identity", json!({}));
        let recip_id = invoke(&mut recip, &recip_path, "identity", json!({}));
        identity(&relay_path).unwrap();

        let relay_runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let relay_config = Config {
            name: "Relay".into(),
            identity: relay_path.join("identity.key"),
            control_socket: relay_path.join("control.sock"),
            listen: "127.0.0.1:0".parse().unwrap(),
            relay: true,
            contacts: Vec::new(),
            routes: Vec::new(),
            links: Vec::new(),
            discovery: false,
            powered: true,
            mailbox: Some(pathweft_node::MailboxConfig {
                max_wait_ms: pathweft_node::DEFAULT_WAIT_MS,
                trusted_wall_clock: true,
                idle_removal_ms: pathweft_node::DEFAULT_IDLE_REMOVAL_MS,
            }),
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        let relay = relay_runtime
            .block_on(Node::start(relay_config, Arc::new(|_| {})))
            .unwrap();
        let relay_status = relay.status();
        let relay_addr: std::net::SocketAddr =
            relay_status["listen"].as_str().unwrap().parse().unwrap();
        let relay_key = relay_status["public_key"].as_str().unwrap().to_owned();

        let created = relay_runtime.block_on(relay.request(Request::MailboxInviteNew {
            max_labels: Some(4),
            ttl_ms: None,
            no_expiry: false,
            max_wait_ms: None,
            address: Some(relay_addr),
            note: Some("pixel".into()),
        }));
        assert!(created.ok, "{:?}", created.error);
        let created = created.result.unwrap();
        let invite_id = created["id"].as_str().unwrap().to_owned();
        let card = created["card"].as_str().unwrap().to_owned();

        let sender_status = invoke(
            &mut sender,
            &sender_path,
            "start",
            plain_mode(json!({"listen": "127.0.0.1:0", "contacts": [recip_id["public_key"]]})),
        );
        let sender_addr: std::net::SocketAddr =
            sender_status["listen"].as_str().unwrap().parse().unwrap();

        // Start recipient with NO static mailbox_client in settings.
        let recip_settings = plain_mode(json!({
            "listen": "127.0.0.1:0",
            "contacts": [sender_id["public_key"]],
            "routes": [{"destination": sender_id["id"], "via": sender_addr}],
        }));
        let initial_recip_status = invoke(&mut recip, &recip_path, "start", recip_settings.clone());
        assert_eq!(initial_recip_status["mailbox_client"]["configured"], false);

        let parsed = invoke(
            &mut recip,
            &recip_path,
            "mailbox_invite_parse",
            json!({"card": card}),
        );
        assert_eq!(parsed["relay_key"], relay_key);

        let l1 = Uuid::new_v4();
        let l2 = Uuid::new_v4();
        let redeemed = invoke(
            &mut recip,
            &recip_path,
            "mailbox_redeem",
            json!({"card": card, "labels": [l1]}),
        );
        assert!(redeemed.get("identity_path").is_none());
        assert_eq!(redeemed["max_labels"], 4);
        assert_eq!(redeemed["labels"], json!([l1]));
        assert_eq!(
            fs::metadata(recip_path.join(MAILBOX_KEY_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(recip_path.join("control.sock.mailbox-client.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let recip_status = invoke(
            &mut recip,
            &recip_path,
            "request",
            json!({"command": "status"}),
        );
        assert_eq!(recip_status["mailbox_client"]["configured"], true);
        assert_eq!(recip_status["mailbox_client"]["redeemed"], true);
        assert_eq!(recip_status["mailbox_client"]["max_labels"], 4);
        assert_eq!(recip_status["mailbox_client"]["labels"], json!([l1]));

        invoke(
            &mut recip,
            &recip_path,
            "request",
            json!({"command": "mailbox_add_label", "label": l2}),
        );
        let listed = invoke(
            &mut recip,
            &recip_path,
            "request",
            json!({"command": "mailbox_list_labels"}),
        );
        let mut expected = vec![l1, l2];
        expected.sort();
        assert_eq!(listed["labels"], json!(expected));

        // Stop recipient, deposit offline message while stopped, restart without mailbox_client in settings.
        invoke(&mut recip, &recip_path, "stop", json!({}));
        let queued = invoke(
            &mut sender,
            &sender_path,
            "request",
            json!({
                "command": "queue_mailbox",
                "to": recip_id["id"],
                "message": "offline android invite message",
                "label": l1,
                "relay": {"address": relay_addr, "public_key": relay_key},
            }),
        );
        wait_for("relay stores copy while recipient stopped", || {
            relay.status()["mailbox"]["stored"] == 1
        });

        let restarted_status = invoke(&mut recip, &recip_path, "start", recip_settings);
        assert_eq!(restarted_status["mailbox_client"]["configured"], true);
        assert_eq!(restarted_status["mailbox_client"]["redeemed"], true);

        wait_for("recipient acknowledges copy at relay", || {
            relay.status()["mailbox"]["retired"] == 1
        });
        wait_for("sender receives delivery receipt", || {
            invoke(
                &mut sender,
                &sender_path,
                "request",
                json!({"command": "outbox"}),
            )["entries"][0]["state"]
                == "delivered"
        });
        let read = invoke(
            &mut recip,
            &recip_path,
            "request",
            json!({"command": "inbox_read", "message_id": queued["message_id"]}),
        );
        assert_eq!(read["text"], "offline android invite message");

        // Remove l2 and confirm account revocation causes mailbox_unknown.
        invoke(
            &mut recip,
            &recip_path,
            "request",
            json!({"command": "mailbox_remove_label", "label": l2}),
        );
        let revoked = relay_runtime.block_on(relay.request(Request::MailboxAccountsRevoke {
            public_key: None,
            invite_id: Some(invite_id),
        }));
        assert!(revoked.ok, "{:?}", revoked.error);
        let after_revoke = recip
            .dispatch(
                &recip_path,
                "request",
                &json!({"command": "mailbox_list_labels"}).to_string(),
            )
            .unwrap();
        assert!(!after_revoke.ok);
        assert!(
            after_revoke
                .error
                .as_deref()
                .unwrap_or("")
                .contains("mailbox_unknown"),
            "{:?}",
            after_revoke.error
        );

        // S-25: leaving goes through its own operation (the generic request refuses it). It works
        // although the relay no longer knows the account, and deletes the phone's mailbox key
        // because these start settings do not use it.
        assert!(
            recip
                .dispatch(
                    &recip_path,
                    "request",
                    &json!({"command": "mailbox_leave"}).to_string()
                )
                .is_err()
        );
        let left = invoke(&mut recip, &recip_path, "mailbox_leave", json!({}));
        assert_eq!(left["left"], true, "{left}");
        assert_eq!(left["key_deleted"], true, "{left}");
        assert!(!recip_path.join(MAILBOX_KEY_FILE).exists());
        assert!(!recip_path.join("control.sock.mailbox-client.json").exists());
        let status = invoke(
            &mut recip,
            &recip_path,
            "request",
            json!({"command": "status"}),
        );
        assert_eq!(status["mailbox_client"]["configured"], false);
        let again = recip.dispatch(&recip_path, "mailbox_leave", "{}").unwrap();
        assert!(!again.ok, "a second leave finds nothing");

        invoke(&mut recip, &recip_path, "stop", json!({}));
        invoke(&mut sender, &sender_path, "stop", json!({}));
        relay_runtime.block_on(relay.shutdown()).unwrap();
    }

    struct RawUnixPipeGuard {
        a: std::os::unix::net::UnixStream,
        b: std::os::unix::net::UnixStream,
        handles: Vec<std::thread::JoinHandle<()>>,
    }

    impl Drop for RawUnixPipeGuard {
        fn drop(&mut self) {
            let _ = self.a.shutdown(std::net::Shutdown::Both);
            let _ = self.b.shutdown(std::net::Shutdown::Both);
            for h in self.handles.drain(..) {
                let _ = h.join();
            }
        }
    }

    fn write_attach_blocking(stream: &mut std::os::unix::net::UnixStream, header: &Value) {
        use std::io::Write;
        let bytes = serde_json::to_vec(header).unwrap();
        stream
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .unwrap();
        stream.write_all(&bytes).unwrap();
        stream.flush().unwrap();
    }

    fn spawn_tapped_unix_pipe(
        sock_a: &Path,
        header_a: Value,
        sock_b: &Path,
        header_b: Value,
    ) -> (Arc<Mutex<Vec<u8>>>, RawUnixPipeGuard) {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;

        let mut ua = UnixStream::connect(sock_a).unwrap();
        write_attach_blocking(&mut ua, &header_a);
        let mut ub = UnixStream::connect(sock_b).unwrap();
        write_attach_blocking(&mut ub, &header_b);

        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let close_a = ua.try_clone().unwrap();
        let close_b = ub.try_clone().unwrap();
        let mut ra = ua.try_clone().unwrap();
        let mut wb = ub.try_clone().unwrap();
        let mut rb = ub;
        let mut wa = ua;
        let cap1 = captured.clone();
        let t1 = std::thread::spawn(move || {
            let mut buf = [0_u8; 4096];
            while let Ok(n) = ra.read(&mut buf) {
                if n == 0 {
                    break;
                }
                cap1.lock().unwrap().extend_from_slice(&buf[..n]);
                if wb.write_all(&buf[..n]).is_err() || wb.flush().is_err() {
                    break;
                }
            }
            let _ = wb.shutdown(std::net::Shutdown::Write);
        });
        let cap2 = captured.clone();
        let t2 = std::thread::spawn(move || {
            let mut buf = [0_u8; 4096];
            while let Ok(n) = rb.read(&mut buf) {
                if n == 0 {
                    break;
                }
                cap2.lock().unwrap().extend_from_slice(&buf[..n]);
                if wa.write_all(&buf[..n]).is_err() || wa.flush().is_err() {
                    break;
                }
            }
            let _ = wa.shutdown(std::net::Shutdown::Write);
        });
        (
            captured,
            RawUnixPipeGuard {
                a: close_a,
                b: close_b,
                handles: vec![t1, t2],
            },
        )
    }

    /// E-18: the request the app's `LanWatch` sends names the phone's Wi-Fi, and an empty one stops.
    #[test]
    fn the_app_names_its_wifi_and_the_node_announces_there() {
        // Kotlin's request has no port: the node takes the default one.
        let request: Request =
            serde_json::from_str(r#"{"command":"lan","interface":"192.168.1.20/24"}"#).unwrap();
        assert!(matches!(
            request,
            Request::Lan { interface: Some(ref interface), port: None } if interface == "192.168.1.20/24"
        ));
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        // A port of this test only, held while it runs, so that nothing else on this computer
        // is given it and hears the announcements.
        let held = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port();
        invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0"}),
        );
        let lan = |bridge: &mut Bridge| {
            invoke(
                bridge,
                &directory.0,
                "request",
                json!({"command": "status"}),
            )["discovery"]["lan"]
                .clone()
        };
        assert_eq!(lan(&mut bridge)["on"], false);
        let named = invoke(
            &mut bridge,
            &directory.0,
            "request",
            json!({"command": "lan", "interface": "127.0.0.1/8", "port": port}),
        );
        assert_eq!(
            named,
            json!({"on": true, "interface": "127.0.0.1/8", "port": port})
        );
        wait_for("the node announces on the named network", || {
            lan(&mut bridge)["announced"].as_u64().unwrap_or(0) >= 1
        });
        assert_eq!(lan(&mut bridge)["on"], true);
        // A network the node does not listen on is refused.
        let refused = bridge
            .dispatch(
                &directory.0,
                "request",
                &json!({"command": "lan", "interface": "192.168.1.20/24"}).to_string(),
            )
            .unwrap();
        assert!(!refused.ok);
        let stopped = invoke(
            &mut bridge,
            &directory.0,
            "request",
            json!({"command": "lan"}),
        );
        assert_eq!(stopped, json!({"on": false}));
        wait_for("the node stops announcing", || {
            lan(&mut bridge)["on"] == false
        });
        invoke(&mut bridge, &directory.0, "stop", json!({}));
        drop(held);
    }

    #[test]
    fn android_defaults_are_on_and_an_explicit_false_is_kept_and_injection_is_rejected() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();

        // E-41/E-42/D-49: a fresh settings object runs Protected Links, forward secrecy and route
        // discovery.
        let status = invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0"}),
        );
        assert_eq!(status["forward_secrecy"], true);
        assert_eq!(status["sessions"]["enabled"], true);
        assert_eq!(status["discovery"]["enabled"], true);
        assert_eq!(status["public_relay"], false);
        assert!(directory.0.join(ADAPTER_SOCKET_FILE).exists());
        invoke(&mut bridge, &directory.0, "stop", json!({}));

        // An explicit false in the saved settings is kept for forward secrecy.
        let status = invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0", "forward_secrecy": false}),
        );
        assert_eq!(status["forward_secrecy"], false);
        assert_eq!(status["discovery"]["enabled"], true);
        invoke(&mut bridge, &directory.0, "stop", json!({}));
        let status = invoke(
            &mut bridge,
            &directory.0,
            "start",
            json!({"listen": "127.0.0.1:0", "discovery": false}),
        );
        assert_eq!(status["discovery"]["enabled"], false);
        invoke(&mut bridge, &directory.0, "stop", json!({}));

        for injected in [
            json!({"listen": "127.0.0.1:0", "public_relay": true}),
            json!({"listen": "127.0.0.1:0", "adapter_socket": "/tmp/evil.sock"}),
        ] {
            for op in ["validate", "start"] {
                assert!(
                    bridge
                        .dispatch(&directory.0, op, &injected.to_string())
                        .is_err(),
                    "{op} should reject injected field in {injected}"
                );
            }
        }
        assert!(bridge.host.is_none());
    }

    #[test]
    fn protected_links_android_host_adapter_socket_manual_and_discovery_end_to_end() {
        let directory = TestDirectory::new();
        let a_dir = directory.0.join("a");
        let b_dir = directory.0.join("b");
        let mut alice = Bridge::default();
        let mut bob = Bridge::default();

        let alice_id = invoke(&mut alice, &a_dir, "identity", json!({}));
        let bob_id = invoke(&mut bob, &b_dir, "identity", json!({}));
        let alice_key_str = alice_id["public_key"].as_str().unwrap().to_owned();
        let bob_key_str = bob_id["public_key"].as_str().unwrap().to_owned();
        let alice_nid = alice_id["id"].as_str().unwrap().to_owned();
        let bob_nid = bob_id["id"].as_str().unwrap().to_owned();

        let status_a = invoke(
            &mut alice,
            &a_dir,
            "start",
            plain_mode(json!({
                "name": "AndroidA",
                "listen": "127.0.0.1:0",
                "contacts": [bob_key_str],
                "routes": [{"destination": bob_nid, "via": "127.0.0.1:47101", "expected_peer": null}],
            })),
        );
        let status_b = invoke(
            &mut bob,
            &b_dir,
            "start",
            plain_mode(json!({
                "name": "AndroidB",
                "listen": "127.0.0.1:0",
                "contacts": [alice_key_str],
                "routes": [{"destination": alice_nid, "via": "127.0.0.1:47102"}],
            })),
        );
        assert_eq!(status_a["public_relay"], false);
        assert_eq!(status_b["public_relay"], false);

        let sock_a = a_dir.join(ADAPTER_SOCKET_FILE);
        let sock_b = b_dir.join(ADAPTER_SOCKET_FILE);
        assert_eq!(
            fs::metadata(&sock_a).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&sock_b).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let (captured, pipe) = spawn_tapped_unix_pipe(
            &sock_a,
            json!({"adapter": 1, "role": "initiator", "kind": "ble", "slot": "127.0.0.1:47101"}),
            &sock_b,
            json!({"adapter": 1, "role": "responder", "kind": "ble", "slot": "127.0.0.1:47102"}),
        );

        wait_for("adapter links bound on both Android bridges", || {
            invoke(&mut alice, &a_dir, "request", json!({"command": "status"}))["adapter_links"]
                == 1
                && invoke(&mut bob, &b_dir, "request", json!({"command": "status"}))["adapter_links"]
                    == 1
        });

        let msg_ab = "hello protected android pipe A->B";
        let msg_ba = "hello protected android pipe B->A";
        invoke(
            &mut alice,
            &a_dir,
            "request",
            json!({"command": "send", "to": bob_nid, "message": msg_ab, "timeout_ms": 4000}),
        );
        invoke(
            &mut bob,
            &b_dir,
            "request",
            json!({"command": "send", "to": alice_nid, "message": msg_ba, "timeout_ms": 4000}),
        );

        let bob_inbox = invoke(&mut bob, &b_dir, "request", json!({"command": "inbox"}));
        let bob_mid = bob_inbox["entries"][0]["message_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            invoke(
                &mut bob,
                &b_dir,
                "request",
                json!({"command": "inbox_read", "message_id": bob_mid})
            )["text"],
            msg_ab
        );
        // S-21: naming the sender passes through the bridge to the node.
        assert_eq!(
            invoke(
                &mut bob,
                &b_dir,
                "request",
                json!({"command": "inbox_read", "message_id": bob_mid, "source": alice_nid})
            )["text"],
            msg_ab
        );

        let alice_inbox = invoke(&mut alice, &a_dir, "request", json!({"command": "inbox"}));
        let alice_mid = alice_inbox["entries"][0]["message_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            invoke(
                &mut alice,
                &a_dir,
                "request",
                json!({"command": "inbox_read", "message_id": alice_mid})
            )["text"],
            msg_ba
        );

        {
            let raw = captured.lock().unwrap();
            assert!(!raw.is_empty());
            assert!(!raw.windows(msg_ab.len()).any(|w| w == msg_ab.as_bytes()));
            assert!(!raw.windows(msg_ba.len()).any(|w| w == msg_ba.as_bytes()));
            assert!(!raw.windows(12).any(|w| w == br#""ciphertext""#));
            assert!(
                !raw.windows(alice_nid.len())
                    .any(|w| w == alice_nid.as_bytes())
            );
            assert!(!raw.windows(bob_nid.len()).any(|w| w == bob_nid.as_bytes()));
        }

        drop(pipe);
        invoke(&mut alice, &a_dir, "stop", json!({}));
        invoke(&mut bob, &b_dir, "stop", json!({}));
        assert!(!sock_a.exists());
        assert!(!sock_b.exists());

        // Discovery over raw adapter_socket with zero manual routes or Request::LinkUp.
        let d1_dir = directory.0.join("d1");
        let d2_dir = directory.0.join("d2");
        let mut d1 = Bridge::default();
        let mut d2 = Bridge::default();
        let d1_id = invoke(&mut d1, &d1_dir, "identity", json!({}));
        let d2_id = invoke(&mut d2, &d2_dir, "identity", json!({}));
        let d1_key = d1_id["public_key"].as_str().unwrap().to_owned();
        let d2_key = d2_id["public_key"].as_str().unwrap().to_owned();
        let d2_nid = d2_id["id"].as_str().unwrap().to_owned();

        invoke(
            &mut d1,
            &d1_dir,
            "start",
            json!({"listen": "127.0.0.1:0", "discovery": true, "forward_secrecy": false, "contacts": [d2_key]}),
        );
        invoke(
            &mut d2,
            &d2_dir,
            "start",
            json!({"listen": "127.0.0.1:0", "discovery": true, "forward_secrecy": false, "contacts": [d1_key]}),
        );

        let (_dcap, dpipe) = spawn_tapped_unix_pipe(
            &d1_dir.join(ADAPTER_SOCKET_FILE),
            json!({"adapter": 1, "role": "initiator", "kind": "ble", "slot": "127.0.0.1:47101"}),
            &d2_dir.join(ADAPTER_SOCKET_FILE),
            json!({"adapter": 1, "role": "responder", "kind": "ble", "slot": "127.0.0.1:47102"}),
        );

        wait_for("discovery neighbours on protected adapter", || {
            invoke(&mut d1, &d1_dir, "request", json!({"command": "status"}))["discovery"]["neighbours"]
                == 1
                && invoke(&mut d2, &d2_dir, "request", json!({"command": "status"}))["discovery"]["neighbours"]
                    == 1
        });

        let disc_msg = "discovered protected android ble";
        invoke(
            &mut d1,
            &d1_dir,
            "request",
            json!({"command": "send", "to": d2_nid, "message": disc_msg, "timeout_ms": 4000}),
        );
        let d2_inbox = invoke(&mut d2, &d2_dir, "request", json!({"command": "inbox"}));
        let d2_mid = d2_inbox["entries"][0]["message_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            invoke(
                &mut d2,
                &d2_dir,
                "request",
                json!({"command": "inbox_read", "message_id": d2_mid})
            )["text"],
            disc_msg
        );

        drop(dpipe);
        invoke(&mut d1, &d1_dir, "stop", json!({}));
        invoke(&mut d2, &d2_dir, "stop", json!({}));
    }

    /// The default path end to end (E-41, E-42, D-49): two existing contacts on settings that name no
    /// switch run Protected Links, discovery and forward secrecy, exchange hellos, deliver a message,
    /// and the lists the person sees (the inbox, and the outbox once `hello` and `reset` entries are
    /// left out as `SavedMessages.parseOutgoing` does) hold the message and no hello.
    #[test]
    fn two_contacts_on_the_defaults_exchange_hellos_deliver_a_message_and_show_no_hello() {
        let directory = TestDirectory::new();
        let (a_dir, b_dir) = (directory.0.join("a"), directory.0.join("b"));
        let (mut a, mut b) = (Bridge::default(), Bridge::default());
        let a_id = invoke(&mut a, &a_dir, "identity", json!({}));
        let b_id = invoke(&mut b, &b_dir, "identity", json!({}));
        let (a_key, b_key) = (a_id["public_key"].clone(), b_id["public_key"].clone());
        let (a_nid, b_nid) = (a_id["id"].clone(), b_id["id"].clone());
        let a_status = invoke(
            &mut a,
            &a_dir,
            "start",
            json!({"listen": "127.0.0.1:0", "contacts": [b_key]}),
        );
        let b_status = invoke(
            &mut b,
            &b_dir,
            "start",
            json!({"listen": "127.0.0.1:0", "contacts": [a_key]}),
        );
        for status in [&a_status, &b_status] {
            assert_eq!(status["forward_secrecy"], true);
            assert_eq!(status["discovery"]["enabled"], true);
        }
        let (_capture, pipe) = spawn_tapped_unix_pipe(
            &a_dir.join(ADAPTER_SOCKET_FILE),
            json!({"adapter": 1, "role": "initiator", "kind": "ble", "slot": "127.0.0.1:47101"}),
            &b_dir.join(ADAPTER_SOCKET_FILE),
            json!({"adapter": 1, "role": "responder", "kind": "ble", "slot": "127.0.0.1:47102"}),
        );
        wait_for("both nodes to find each other", || {
            invoke(&mut a, &a_dir, "request", json!({"command": "status"}))["discovery"]["neighbours"]
                == 1
                && invoke(&mut b, &b_dir, "request", json!({"command": "status"}))["discovery"]["neighbours"]
                    == 1
        });
        // Hellos cross in both directions before the message goes.
        wait_for("hellos exchanged", || {
            [(&mut a, &a_dir, &b_nid), (&mut b, &b_dir, &a_nid)]
                .into_iter()
                .all(|(bridge, dir, peer)| {
                    let sessions = invoke(bridge, dir, "request", json!({"command": "sessions"}));
                    sessions["forward_secrecy"] == true
                        && sessions["sessions"].as_array().unwrap().iter().any(|row| {
                            row["id"] == *peer
                                && row["peer_hello_id"].is_u64()
                                && row["hello_acked"] == true
                        })
                })
        });
        for (bridge, dir) in [(&mut a, &a_dir), (&mut b, &b_dir)] {
            let status = invoke(bridge, dir, "request", json!({"command": "status"}));
            assert!(status["hello_received"].as_u64().unwrap() >= 1, "{status}");
        }

        let text = "hello over the defaults";
        let queued = invoke(
            &mut a,
            &a_dir,
            "request",
            json!({"command": "queue", "to": b_nid, "message": text, "ttl_ms": 60_000}),
        );
        let message_id = queued["message_id"].clone();
        wait_for("the queued message to be delivered", || {
            invoke(&mut a, &a_dir, "request", json!({"command": "outbox"}))["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["message_id"] == message_id && entry["state"] == "delivered")
        });
        // What the person sees: B's inbox holds the message.
        let inbox = invoke(&mut b, &b_dir, "request", json!({"command": "inbox"}));
        let entries = inbox["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{inbox}");
        let read = invoke(
            &mut b,
            &b_dir,
            "request",
            json!({"command": "inbox_read", "message_id": entries[0]["message_id"]}),
        );
        assert_eq!(read["text"], text);
        // A's outbox, as the app lists it: only entries with no kind or kind `message`.
        let outbox = invoke(&mut a, &a_dir, "request", json!({"command": "outbox"}));
        let all = outbox["entries"].as_array().unwrap();
        let shown: Vec<_> = all
            .iter()
            .filter(|entry| entry.get("kind").is_none_or(|kind| kind == "message"))
            .collect();
        assert!(
            all.iter().all(|entry| ["message", "hello", "reset"]
                .contains(&entry["kind"].as_str().unwrap_or("message"))),
            "{outbox}"
        );
        assert_eq!(shown.len(), 1, "{outbox}");
        assert!(
            shown.iter().all(|entry| entry["message_id"] == message_id),
            "{outbox}"
        );
        drop(pipe);
        invoke(&mut a, &a_dir, "stop", json!({}));
        invoke(&mut b, &b_dir, "stop", json!({}));
    }

    #[test]
    fn a_block_made_while_stopped_cancels_waiting_messages_even_if_unblocked_before_start() {
        let directory = TestDirectory::new();
        let dir = directory.0.join("a");
        let mut phone = Bridge::default();
        let friend = Identity::generate().unwrap();
        invoke(&mut phone, &dir, "identity", json!({}));
        let settings = json!({"listen": "127.0.0.1:0", "contacts": [friend.public_key()]});
        invoke(&mut phone, &dir, "start", settings.clone());
        let queued = invoke(
            &mut phone,
            &dir,
            "request",
            json!({"command": "queue", "to": friend.id(), "message": "old", "ttl_ms": 60_000}),
        );
        let id = queued["message_id"].as_str().unwrap().to_owned();
        invoke(&mut phone, &dir, "stop", json!({}));
        let blocked = invoke(
            &mut phone,
            &dir,
            "contact_block",
            json!({"contact": friend.id()}),
        );
        assert_eq!(blocked["cancelled_messages"], 1);
        // Unblocked before the next start: the old message must stay cancelled.
        invoke(
            &mut phone,
            &dir,
            "contact_unblock",
            json!({"contact": friend.id()}),
        );
        invoke(&mut phone, &dir, "start", settings);
        let outbox = invoke(&mut phone, &dir, "request", json!({"command": "outbox"}));
        let entry = outbox["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["message_id"] == id)
            .unwrap();
        assert_eq!(entry["state"], "cancelled");
        invoke(&mut phone, &dir, "stop", json!({}));
    }

    /// E-68: a new owner blocks someone before Pathweft ever ran. The node must not take the
    /// block list for saved state whose mailbox ordering files were lost, so drop-off stays
    /// automatic at the first start and after it.
    #[test]
    fn a_block_before_the_first_start_keeps_mailbox_drop_off_automatic() {
        let directory = TestDirectory::new();
        let dir = directory.0.join("a");
        let mut phone = Bridge::default();
        let friend = Identity::generate().unwrap();
        let stranger = Identity::generate().unwrap().id();
        invoke(&mut phone, &dir, "identity", json!({}));
        for operation in ["contact_block", "contact_unblock", "contact_block"] {
            invoke(&mut phone, &dir, operation, json!({"contact": stranger}));
        }
        for file in [
            "blocks.json",
            "mailbox-drops.json",
            "mailbox-advertisements.json",
        ] {
            assert!(dir.join(format!("control.sock.{file}")).exists(), "{file}");
        }
        for file in ["outbox.json", "mailbox-client.json", "sessions"] {
            assert!(!dir.join(format!("control.sock.{file}")).exists(), "{file}");
        }
        let settings = json!({"listen": "127.0.0.1:0", "contacts": [friend.public_key()]});
        for _ in 0..2 {
            invoke(&mut phone, &dir, "start", settings.clone());
            let status = invoke(
                &mut phone,
                &dir,
                "request",
                json!({"command": "mailbox_drop_status", "contact": friend.id()}),
            );
            assert_eq!(status["receive_ordering_lost"], false, "{status}");
            assert_eq!(status["send_ordering_lost"], false, "{status}");
            assert_ne!(status["state"], "manual_only", "{status}");
            // Refused with "manual-only after ordering-state loss" before the fix.
            invoke(
                &mut phone,
                &dir,
                "request",
                json!({"command": "mailbox_drop_automatic", "contact": friend.id()}),
            );
            assert_eq!(
                invoke(&mut phone, &dir, "contact_blocks", json!({}))["blocked"],
                json!([stranger])
            );
            invoke(&mut phone, &dir, "stop", json!({}));
        }
    }

    #[test]
    fn contact_blocking_works_stopped_and_running_and_drops_messages() {
        let directory = TestDirectory::new();
        let alice_dir = directory.0.join("a");
        let bob_dir = directory.0.join("b");
        let mut alice = Bridge::default();
        let mut bob = Bridge::default();
        let alice_id = invoke(&mut alice, &alice_dir, "identity", json!({}));
        let bob_id = invoke(&mut bob, &bob_dir, "identity", json!({}));
        let alice_nid = alice_id["id"].as_str().unwrap().to_owned();
        let alice_key = alice_id["public_key"].as_str().unwrap().to_owned();
        let bob_nid = bob_id["id"].as_str().unwrap().to_owned();
        let bob_key = bob_id["public_key"].as_str().unwrap().to_owned();

        // Stopped: block and list work and persist to disk.
        assert_eq!(
            invoke(&mut bob, &bob_dir, "contact_blocks", json!({}))["blocked"],
            json!([])
        );
        let blocked = invoke(
            &mut bob,
            &bob_dir,
            "contact_block",
            json!({"contact": alice_nid}),
        );
        assert_eq!(
            blocked,
            json!({"contact": alice_nid, "blocked": true, "added": true, "cancelled_messages": 0})
        );
        assert_eq!(
            invoke(&mut bob, &bob_dir, "contact_blocks", json!({}))["blocked"],
            json!([alice_nid])
        );
        // Stopped unblock works too.
        let unblocked = invoke(
            &mut bob,
            &bob_dir,
            "contact_unblock",
            json!({"contact": alice_nid}),
        );
        assert_eq!(
            unblocked,
            json!({"contact": alice_nid, "blocked": false, "removed": true})
        );
        assert_eq!(
            invoke(&mut bob, &bob_dir, "contact_blocks", json!({}))["blocked"],
            json!([])
        );
        // Re-block before start to verify node loads it from disk on start.
        invoke(
            &mut bob,
            &bob_dir,
            "contact_block",
            json!({"contact": alice_nid}),
        );

        let bob_status = invoke(
            &mut bob,
            &bob_dir,
            "start",
            plain_mode(json!({"listen": "127.0.0.1:0", "contacts": [alice_key]})),
        );
        assert_eq!(bob_status["blocked_dropped"], 0);
        assert_eq!(
            invoke(&mut bob, &bob_dir, "contact_blocks", json!({}))["blocked"],
            json!([alice_nid])
        );

        let bob_listen = bob_status["listen"].as_str().unwrap().to_owned();
        let alice_status = invoke(
            &mut alice,
            &alice_dir,
            "start",
            plain_mode(json!({
                "listen": "127.0.0.1:0",
                "contacts": [bob_key],
                "routes": [{"destination": bob_nid, "via": bob_listen}],
            })),
        );
        let alice_listen = alice_status["listen"].as_str().unwrap().to_owned();
        invoke(
            &mut bob,
            &bob_dir,
            "request",
            json!({"command": "route", "to": alice_nid, "via": alice_listen}),
        );

        // Sending while blocked times out with no receipt and raises blocked_dropped.
        let send_blocked = alice
            .dispatch(
                &alice_dir,
                "request",
                &json!({"command": "send", "to": bob_nid, "message": "blocked", "timeout_ms": 350})
                    .to_string(),
            )
            .unwrap();
        assert!(!send_blocked.ok);
        wait_for("blocked_dropped counter", || {
            invoke(&mut bob, &bob_dir, "request", json!({"command": "status"}))["blocked_dropped"]
                == 1
        });
        let events = invoke(&mut bob, &bob_dir, "events", json!({}))["events"]
            .as_array()
            .unwrap()
            .clone();
        assert!(events.iter().any(|e| {
            e["event"] == "blocked_text_dropped" && e["details"]["source"] == alice_nid
        }));
        assert_eq!(
            invoke(&mut bob, &bob_dir, "request", json!({"command": "inbox"}))["entries"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // App requests cannot touch the block list.
        let app_bad = bob.dispatch(
            &bob_dir,
            "app_request",
            &json!({
                "channel": "org.example.chat",
                "contacts": [],
                "request": {"command": "contact_blocks"}
            })
            .to_string(),
        );
        assert!(app_bad.is_err());

        // Unblock while running and verify delivery succeeds.
        assert_eq!(
            invoke(
                &mut bob,
                &bob_dir,
                "contact_unblock",
                json!({"contact": alice_nid}),
            ),
            json!({"contact": alice_nid, "blocked": false, "removed": true})
        );
        let send_ok = invoke(
            &mut alice,
            &alice_dir,
            "request",
            json!({"command": "send", "to": bob_nid, "message": "allowed", "timeout_ms": 3000}),
        );
        assert_eq!(send_ok["status"], "delivered");
        assert_eq!(
            invoke(&mut bob, &bob_dir, "request", json!({"command": "inbox"}))["entries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        invoke(&mut alice, &alice_dir, "stop", json!({}));
        invoke(&mut bob, &bob_dir, "stop", json!({}));
    }

    /// D-62 item 4 (E-66): deleting a contact in the order NodeController.deleteContact uses. What
    /// waited for them, the chat (also a text that came between the two passes) and the pin go, and
    /// nothing of the chat stays stored, also after they are added again. They are not told, and
    /// what they send meanwhile is refused. Their forward-secrecy session file stays unused, so
    /// adding them again from their card goes on.
    #[test]
    fn deleting_a_contact_as_the_app_does_leaves_nothing_stored_and_adding_them_again_goes_on() {
        let directory = TestDirectory::new();
        let (alice_dir, bob_dir) = (directory.0.join("a"), directory.0.join("b"));
        let (mut alice, mut bob) = (Bridge::default(), Bridge::default());
        let a = invoke(&mut alice, &alice_dir, "identity", json!({}));
        let b = invoke(&mut bob, &bob_dir, "identity", json!({}));
        let (a_id, a_key) = (a["id"].as_str().unwrap(), a["public_key"].as_str().unwrap());
        let (b_id, b_key) = (b["id"].as_str().unwrap(), b["public_key"].as_str().unwrap());
        let settings = |contacts: Vec<&str>, routes: Value| {
            plain_mode(
                json!({"listen": "127.0.0.1:0", "contacts": contacts, "routes": routes, "forward_secrecy": true}),
            )
        };
        let bob_listen = invoke(
            &mut bob,
            &bob_dir,
            "start",
            settings(vec![a_key], json!([])),
        )["listen"]
            .clone();
        let route_to_bob = json!([{"destination": b_id, "via": bob_listen}]);
        let alice_listen = invoke(
            &mut alice,
            &alice_dir,
            "start",
            settings(vec![b_key], route_to_bob.clone()),
        )["listen"]
            .clone();
        invoke(
            &mut bob,
            &bob_dir,
            "request",
            json!({"command": "route", "to": a_id, "via": alice_listen}),
        );
        let delivered = |bridge: &mut Bridge, dir: &Path, id: &Value| {
            invoke(bridge, dir, "request", json!({"command": "outbox"}))["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["message_id"] == *id && entry["state"] == "delivered")
        };
        let queue = |bridge: &mut Bridge, dir: &Path, to: &str, text: &str| {
            invoke(
                bridge,
                dir,
                "request",
                json!({"command": "queue", "to": to, "message": text, "ttl_ms": 600_000}),
            )["message_id"]
                .clone()
        };
        // The kinds of what waits in the outbox for `to`.
        let waiting = |bridge: &mut Bridge, dir: &Path, to: &str| -> Vec<String> {
            invoke(bridge, dir, "request", json!({"command": "outbox"}))["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|entry| {
                    entry["recipient"] == to
                        && ["queued", "in_flight", "unconfirmed"]
                            .contains(&entry["state"].as_str().unwrap())
                })
                .map(|entry| entry["kind"].as_str().unwrap().to_owned())
                .collect()
        };
        // What the inbox stores from `from`, contact or not.
        let stored_from = |bridge: &mut Bridge, dir: &Path, from: &str| {
            invoke(bridge, dir, "request", json!({"command": "inbox"}))["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|entry| entry["source"] == from)
                .count()
        };
        // A chat both ways.
        let first = queue(&mut alice, &alice_dir, b_id, "hello Bob");
        wait_for("Alice's text to arrive", || {
            delivered(&mut alice, &alice_dir, &first)
        });
        let back = queue(&mut bob, &bob_dir, a_id, "hello Alice");
        wait_for("Bob's text to arrive", || {
            delivered(&mut bob, &bob_dir, &back)
        });
        // Let forward secrecy finish its opening hello before Bob goes away, so no stray hello stays
        // waiting in Alice's outbox when the test checks the two queued texts below. E-123: Bob's
        // first hello can also leave a durable one-time re-offer of Alice's confirmed key; wait for
        // that flag to clear and any re-offer to leave the outbox too.
        let session_file = alice_dir
            .join("control.sock.sessions")
            .join(format!("{b_id}.json"));
        let hello_settled = |bridge: &mut Bridge, dir: &Path, opening: bool| -> bool {
            let sessions = invoke(bridge, dir, "request", json!({"command": "sessions"}));
            let no_reoffer = fs::read_to_string(&session_file)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .is_some_and(|file| file.get("reoffer_hello") != Some(&Value::Bool(true)));
            sessions["sessions"].as_array().unwrap().iter().any(|row| {
                row["id"] == b_id
                    && row["peer_speaks_protocol"] == true
                    && if opening {
                        row["peer_hello_id"].is_u64() && row["hello_acked"] == true
                    } else {
                        // After a text used up the opening hello key there may be no peer
                        // hello left to show, and a key used within ten minutes gets no
                        // replacement, so no issued key remains.
                        row["hello_acked"] == true || row["hello_issued_unused"] == 0
                    }
            }) && no_reoffer
                && waiting(bridge, dir, b_id).is_empty()
        };
        wait_for("Alice's session hello to finish", || {
            hello_settled(&mut alice, &alice_dir, true)
        });
        // Bob goes away, and a text and an app's message wait for him.
        invoke(&mut bob, &bob_dir, "stop", json!({}));
        queue(&mut alice, &alice_dir, b_id, "while you are away");
        invoke(
            &mut alice,
            &alice_dir,
            "app_request",
            json!({"channel": "org.example.chat", "contacts": [b_id],
                   "request": {"command": "queue", "to": b_id, "message": "from an app"}}),
        );
        assert_eq!(
            waiting(&mut alice, &alice_dir, b_id),
            ["message", "message"]
        );

        // Delete Bob: what waits for him is cancelled, and the chat goes.
        let forget = json!({"command": "contact_forget", "contact": b_id});
        let cancelled = invoke(&mut alice, &alice_dir, "request", forget.clone());
        assert_eq!(
            cancelled,
            json!({"contact": b_id, "cancelled_messages": 2, "closed_invitations": 0})
        );
        let deleted = invoke(
            &mut alice,
            &alice_dir,
            "personal_forget",
            json!({"contact": b_id}),
        );
        assert_eq!(deleted["deleted"], 3, "{deleted}");
        // Bob is still a contact until the node starts again, and writes once more meanwhile.
        let bob_listen = invoke(
            &mut bob,
            &bob_dir,
            "start",
            settings(vec![a_key], json!([])),
        )["listen"]
            .clone();
        invoke(
            &mut bob,
            &bob_dir,
            "request",
            json!({"command": "route", "to": a_id, "via": alice_listen}),
        );
        invoke(
            &mut alice,
            &alice_dir,
            "request",
            json!({"command": "route", "to": b_id, "via": bob_listen}),
        );
        let between = queue(&mut bob, &bob_dir, a_id, "between the passes");
        wait_for("Bob's text between the passes", || {
            delivered(&mut bob, &bob_dir, &between)
        });
        // Receiving Bob's text can use up Alice's opening hello key and mint a replacement Hello;
        // let that Hello finish and leave the outbox before Alice stops, so no interrupted hello
        // is waiting for the second pass of the deletion to cancel.
        wait_for("Alice's session hello after Bob's text", || {
            hello_settled(&mut alice, &alice_dir, false)
        });
        assert_eq!(stored_from(&mut alice, &alice_dir, b_id), 1);
        // The node starts without him, and the second pass deletes what came meanwhile.
        invoke(&mut alice, &alice_dir, "stop", json!({}));
        let alice_listen =
            invoke(&mut alice, &alice_dir, "start", settings(vec![], json!([])))["listen"].clone();
        let late = invoke(
            &mut alice,
            &alice_dir,
            "personal_forget",
            json!({"contact": b_id}),
        );
        assert_eq!(late["deleted"], 1, "{late}");
        let before_again = invoke(
            &mut alice,
            &alice_dir,
            "request",
            json!({"command": "outbox"}),
        );
        let again = invoke(&mut alice, &alice_dir, "request", forget);
        assert_eq!(
            again,
            json!({"contact": b_id, "cancelled_messages": 0, "closed_invitations": 0}),
            "{again} {before_again}"
        );

        // Nothing of Bob is stored: nothing from him in the inbox, nothing waits for him.
        assert_eq!(stored_from(&mut alice, &alice_dir, b_id), 0);
        assert_eq!(waiting(&mut alice, &alice_dir, b_id), Vec::<String>::new());
        let sessions = invoke(
            &mut alice,
            &alice_dir,
            "request",
            json!({"command": "sessions"}),
        );
        assert!(
            sessions["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["id"] != b_id),
            "{sessions}"
        );
        let kept = alice_dir
            .join("control.sock.sessions")
            .join(format!("{b_id}.json"));
        assert!(kept.exists(), "the session file stays, unused");

        // Bob is not told. What he writes now is refused: no receipt, nothing stored.
        invoke(
            &mut bob,
            &bob_dir,
            "request",
            json!({"command": "route", "to": a_id, "via": alice_listen}),
        );
        let rejected = |bridge: &mut Bridge, dir: &Path| {
            invoke(bridge, dir, "request", json!({"command": "status"}))["rejected"]
                .as_u64()
                .unwrap()
        };
        let refused_before = rejected(&mut alice, &alice_dir);
        let unseen = queue(&mut bob, &bob_dir, a_id, "after the delete");
        wait_for("Alice to refuse Bob's text", || {
            rejected(&mut alice, &alice_dir) > refused_before
        });
        assert!(!delivered(&mut bob, &bob_dir, &unseen));
        assert_eq!(stored_from(&mut alice, &alice_dir, b_id), 0);

        // Added again from his card: the kept session goes on, a text arrives, and the old chat
        // stays gone.
        invoke(
            &mut alice,
            &alice_dir,
            "request",
            json!({"command": "add_contact", "public_key": b_key}),
        );
        let bob_listen =
            invoke(&mut bob, &bob_dir, "request", json!({"command": "status"}))["listen"].clone();
        invoke(
            &mut alice,
            &alice_dir,
            "request",
            json!({"command": "route", "to": b_id, "via": bob_listen}),
        );
        let again = queue(&mut alice, &alice_dir, b_id, "hello again");
        wait_for("the text after adding Bob again", || {
            delivered(&mut alice, &alice_dir, &again)
        });
        let chat = invoke(
            &mut alice,
            &alice_dir,
            "personal_messages",
            json!({"contact": b_id}),
        );
        let mut texts: Vec<&str> = chat["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["text"].as_str().unwrap())
            .collect();
        // Bob's node keeps trying his text from after the delete, and may deliver it now.
        texts.retain(|text| *text != "after the delete");
        assert_eq!(texts, ["hello again"], "{chat}");
        invoke(&mut alice, &alice_dir, "stop", json!({}));
        invoke(&mut bob, &bob_dir, "stop", json!({}));
    }

    /// E-66 review: a delete whose restart fails, handled as NodeController.applySettings does:
    /// the old settings start again and nothing is saved, so the person stays a contact. What the
    /// first pass did stays done (their chat and what waited for them are gone), and the delete
    /// can then be done again in full.
    #[test]
    fn deleting_a_contact_whose_restart_fails_leaves_a_contact_who_can_be_deleted_again() {
        let directory = TestDirectory::new();
        let dir = &directory.0;
        let mut alice = Bridge::default();
        invoke(&mut alice, dir, "identity", json!({}));
        let bob = Identity::generate().unwrap();
        let (b_id, b_key) = (bob.id().to_string(), bob.public_key().to_string());
        let old = plain_mode(json!({"listen": "127.0.0.1:0", "contacts": [b_key], "routes": []}));
        invoke(&mut alice, dir, "start", old.clone());
        let waits = invoke(
            &mut alice,
            dir,
            "request",
            json!({"command": "queue", "to": b_id, "message": "waits", "ttl_ms": 600_000}),
        )["message_id"]
            .clone();
        let forget = json!({"command": "contact_forget", "contact": b_id});
        let first = invoke(&mut alice, dir, "request", forget.clone());
        assert_eq!(first["cancelled_messages"], 1, "{first}");
        assert_eq!(
            invoke(&mut alice, dir, "personal_forget", json!({"contact": b_id}))["deleted"],
            1
        );
        // The start without Bob fails (its port is taken), and the old settings run again.
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let next = plain_mode(json!({"listen": taken.local_addr().unwrap().to_string(),
            "contacts": [], "routes": []}));
        invoke(&mut alice, dir, "stop", json!({}));
        let failed = alice.dispatch(dir, "start", &next.to_string());
        assert!(
            failed.is_err() || !failed.unwrap().ok,
            "the start took a taken port"
        );
        invoke(&mut alice, dir, "start", old);
        // Still a contact; the chat and what waited for him stay gone.
        let chat = invoke(
            &mut alice,
            dir,
            "personal_messages",
            json!({"contact": b_id}),
        );
        assert_eq!(chat["messages"], json!([]), "{chat}");
        // The cancelled text went with the chat.
        let outbox = invoke(&mut alice, dir, "request", json!({"command": "outbox"}));
        assert!(
            outbox["entries"]
                .as_array()
                .unwrap()
                .iter()
                .all(|entry| entry["message_id"] != waits),
            "{outbox}"
        );
        // The delete again, in full this time.
        let second = invoke(&mut alice, dir, "request", forget.clone());
        assert_eq!(second["cancelled_messages"], 0, "{second}");
        invoke(&mut alice, dir, "personal_forget", json!({"contact": b_id}));
        invoke(&mut alice, dir, "stop", json!({}));
        let without = plain_mode(json!({"listen": "127.0.0.1:0", "contacts": [], "routes": []}));
        invoke(&mut alice, dir, "start", without);
        invoke(&mut alice, dir, "personal_forget", json!({"contact": b_id}));
        invoke(&mut alice, dir, "request", forget);
        let chats = invoke(&mut alice, dir, "personal_messages", json!({}));
        assert_eq!(chats["contacts"], json!([]), "{chats}");
        invoke(&mut alice, dir, "stop", json!({}));
    }

    #[test]
    fn android_app_grant_allows_the_32nd_contact_and_rejects_33() {
        let directory = TestDirectory::new();
        let dir = &directory.0;
        let mut bridge = Bridge::default();
        let keys: Vec<_> = (0..33)
            .map(|_| Identity::generate().unwrap().public_key())
            .collect();
        let ids: Vec<_> = keys.iter().map(|key| key.node_id()).collect();
        invoke(&mut bridge, dir, "identity", json!({}));
        invoke(
            &mut bridge,
            dir,
            "start",
            plain_mode(json!({"listen":"127.0.0.1:0","contacts":keys})),
        );
        let queued = |count: usize, to: NodeId| {
            json!({
                "channel": "org.example.chat", "contacts": &ids[..count],
                "request": {"command":"queue","to":to,"message":"test"},
            })
        };
        let result = invoke(&mut bridge, dir, "app_request", queued(32, ids[31]));
        assert_eq!(result["state"], "queued");
        let denied = bridge
            .dispatch(dir, "app_request", &queued(32, ids[32]).to_string())
            .unwrap();
        assert_eq!(
            denied.error.as_deref(),
            Some("recipient is outside the app grant")
        );
        let oversized = bridge
            .dispatch(dir, "app_request", &queued(33, ids[0]).to_string())
            .err()
            .unwrap();
        assert_eq!(oversized.to_string(), "too many app contacts");
        invoke(&mut bridge, dir, "stop", json!({}));
    }

    #[test]
    fn android_app_request_supports_queue_and_outbox_with_exact_fields() {
        let directory = TestDirectory::new();
        let alice_dir = directory.0.join("a");
        let bob_dir = directory.0.join("b");
        let mut alice = Bridge::default();
        let mut bob = Bridge::default();
        let alice_id = invoke(&mut alice, &alice_dir, "identity", json!({}));
        let bob_id = invoke(&mut bob, &bob_dir, "identity", json!({}));
        let bob_nid = bob_id["id"].as_str().unwrap().to_owned();
        let alice_nid = alice_id["id"].as_str().unwrap().to_owned();

        let bob_status = invoke(
            &mut bob,
            &bob_dir,
            "start",
            json!({
                "name": "Bob",
                "listen": "127.0.0.1:0",
                "contacts": [alice_id["public_key"]],
            }),
        );
        let bob_listen = bob_status["listen"].as_str().unwrap().to_owned();
        let alice_status = invoke(
            &mut alice,
            &alice_dir,
            "start",
            json!({
                "name": "Alice",
                "listen": "127.0.0.1:0",
                "contacts": [bob_id["public_key"]],
                "routes": [{"destination": bob_nid, "via": bob_listen}],
            }),
        );
        let alice_listen = alice_status["listen"].as_str().unwrap().to_owned();
        invoke(
            &mut bob,
            &bob_dir,
            "request",
            json!({"command": "route", "to": alice_nid, "via": alice_listen}),
        );

        let channel = "org.example.chat";
        let queued = invoke(
            &mut alice,
            &alice_dir,
            "app_request",
            json!({
                "channel": channel,
                "contacts": [bob_nid],
                "request": {
                    "command": "queue",
                    "to": bob_nid,
                    "message": "queued over android bridge",
                    "lifetime_ms": pathweft_node::MAX_WAIT_MS,
                    "hops": 2
                }
            }),
        );
        assert_eq!(queued["hops"], 2);
        assert_eq!(
            queued["expires_at_ms"].as_u64().unwrap() - queued["created_at_ms"].as_u64().unwrap(),
            pathweft_node::MAX_WAIT_MS
        );
        let msg_id = queued["message_id"].as_str().unwrap().to_owned();

        // Default optional fields work too.
        let bare = invoke(
            &mut alice,
            &alice_dir,
            "app_request",
            json!({
                "channel": channel,
                "contacts": [bob_nid],
                "request": {
                    "command": "queue",
                    "to": bob_nid,
                    "message": "queued defaults"
                }
            }),
        );
        assert_eq!(bare["hops"], pathweft_core::DEFAULT_HOPS);
        assert_eq!(
            bare["expires_at_ms"].as_u64().unwrap() - bare["created_at_ms"].as_u64().unwrap(),
            pathweft_node::DEFAULT_WAIT_MS
        );

        wait_for("alice app outbox delivered", || {
            let entries = invoke(
                &mut alice,
                &alice_dir,
                "app_request",
                json!({"channel": channel, "contacts": [bob_nid], "request": {"command": "outbox"}}),
            )["entries"]
                .as_array()
                .unwrap()
                .clone();
            entries.len() == 2 && entries.iter().all(|e| e["state"] == "delivered")
        });

        let bob_inbox = invoke(
            &mut bob,
            &bob_dir,
            "app_request",
            json!({"channel": channel, "contacts": [alice_nid], "request": {"command": "inbox"}}),
        );
        assert_eq!(bob_inbox["entries"].as_array().unwrap().len(), 2);
        let read = invoke(
            &mut bob,
            &bob_dir,
            "app_request",
            json!({
                "channel": channel,
                "contacts": [alice_nid],
                "request": {"command": "inbox_read", "message_id": msg_id}
            }),
        );
        assert_eq!(read["text"], "queued over android bridge");

        // Neither app messages nor key offers may become personal conversation previews.
        for (host, directory) in [(&mut alice, &alice_dir), (&mut bob, &bob_dir)] {
            let list = invoke(host, directory, "personal_messages", json!({}));
            assert_eq!(list["conversations"], json!([]));
        }

        // Invalid hops, lifetime_ms, or outside-grant recipient are refused cleanly.
        for bad_req in [
            json!({"command": "queue", "to": bob_nid, "message": "x", "hops": 0}),
            json!({"command": "queue", "to": bob_nid, "message": "x", "hops": 9}),
            json!({"command": "queue", "to": bob_nid, "message": "x", "lifetime_ms": 999}),
            json!({"command": "queue", "to": bob_nid, "message": "x", "lifetime_ms": pathweft_node::MAX_WAIT_MS + 1}),
        ] {
            let resp = alice
                .dispatch(
                    &alice_dir,
                    "app_request",
                    &json!({"channel": channel, "contacts": [bob_nid], "request": bad_req})
                        .to_string(),
                )
                .unwrap();
            assert!(!resp.ok, "{:?}", resp.error);
        }
        let outside = alice
            .dispatch(
                &alice_dir,
                "app_request",
                &json!({
                    "channel": channel,
                    "contacts": [],
                    "request": {"command": "queue", "to": bob_nid, "message": "denied"}
                })
                .to_string(),
            )
            .unwrap();
        assert!(!outside.ok);

        // D-16: `outbox_cancel` and `outbox_forget` name one message and refuse other fields.
        let try_app_call = |bridge: &mut Bridge, request: Value| {
            bridge.dispatch(
                &alice_dir,
                "app_request",
                &json!({"channel": channel, "contacts": [bob_nid], "request": request}).to_string(),
            )
        };
        let app_call = |bridge: &mut Bridge, request: Value| try_app_call(bridge, request).unwrap();
        for bad in [
            json!({"command": "outbox_cancel"}),
            json!({"command": "outbox_forget"}),
            json!({"command": "outbox_cancel", "message_id": msg_id, "channel": "org.other.app"}),
            json!({"command": "outbox_forget", "message_id": msg_id, "source": bob_nid}),
            json!({"command": "outbox_forget", "message_id": "not-a-uuid"}),
        ] {
            // A request with the wrong fields never reaches the node.
            assert!(try_app_call(&mut alice, bad.clone()).is_err(), "{bad}");
        }
        // A finished entry cannot be cancelled, but it can be forgotten.
        let finished_cancel = app_call(
            &mut alice,
            json!({"command": "outbox_cancel", "message_id": msg_id}),
        );
        assert!(!finished_cancel.ok);
        let forgotten = app_call(
            &mut alice,
            json!({"command": "outbox_forget", "message_id": msg_id}),
        );
        assert!(forgotten.ok, "{:?}", forgotten.error);
        assert_eq!(forgotten.result.unwrap()["forgotten"], json!(msg_id));
        // After that its id looks like any unknown id.
        let again = app_call(
            &mut alice,
            json!({"command": "outbox_forget", "message_id": msg_id}),
        );
        assert!(!again.ok);
        let unknown = app_call(
            &mut alice,
            json!({"command": "outbox_forget", "message_id": Uuid::new_v4()}),
        );
        assert_eq!(again.error, unknown.error);
        assert_eq!(
            invoke(
                &mut alice,
                &alice_dir,
                "app_request",
                json!({"channel": channel, "contacts": [bob_nid], "request": {"command": "outbox"}}),
            )["entries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // With Bob stopped, new sends wait in the outbox: cancel one as the app, and cancel the
        // rest the way the Android screen does when it revokes the app (or reports an uninstall).
        invoke(&mut bob, &bob_dir, "stop", json!({}));
        let waiting_one = invoke(
            &mut alice,
            &alice_dir,
            "app_request",
            json!({"channel": channel, "contacts": [bob_nid],
                "request": {"command": "queue", "to": bob_nid, "message": "waits one"}}),
        );
        let waiting_two = invoke(
            &mut alice,
            &alice_dir,
            "app_request",
            json!({"channel": channel, "contacts": [bob_nid],
                "request": {"command": "queue", "to": bob_nid, "message": "waits two"}}),
        );
        let cancelled = app_call(
            &mut alice,
            json!({"command": "outbox_cancel", "message_id": waiting_one["message_id"]}),
        );
        assert!(cancelled.ok, "{:?}", cancelled.error);
        assert_eq!(cancelled.result.unwrap()["state"], "cancelled");
        let revoked = invoke(
            &mut alice,
            &alice_dir,
            "request",
            json!({"command": "outbox_cancel_app", "channel": channel}),
        );
        assert_eq!(revoked["cancelled"], 1, "only the entry still waiting");
        let entries = invoke(
            &mut alice,
            &alice_dir,
            "app_request",
            json!({"channel": channel, "contacts": [bob_nid], "request": {"command": "outbox"}}),
        )["entries"]
            .as_array()
            .unwrap()
            .clone();
        let state_of = |id: &Value| {
            entries
                .iter()
                .find(|e| e["message_id"] == *id)
                .map(|e| e["state"].clone())
        };
        assert_eq!(
            state_of(&waiting_one["message_id"]),
            Some(json!("cancelled"))
        );
        assert_eq!(
            state_of(&waiting_two["message_id"]),
            Some(json!("cancelled"))
        );

        invoke(&mut alice, &alice_dir, "stop", json!({}));
    }

    /// The Android Groups screens read these exact fields (`GroupsUse.kt`, `NodeController.groupsOverview`).
    /// A node field that was renamed would make a screen show "not available" without any error, so this pins
    /// the names the Kotlin model reads.
    #[test]
    fn the_groups_screens_find_the_fields_they_read() {
        let directory = TestDirectory::new();
        let dir = directory.0.join("a");
        let peer_dir = directory.0.join("p");
        let mut bridge = Bridge::default();
        let mut peer = Bridge::default();
        invoke(&mut bridge, &dir, "identity", json!({}));
        let peer_id = invoke(&mut peer, &peer_dir, "identity", json!({}));
        let peer_nid = peer_id["id"].as_str().unwrap().to_owned();
        invoke(
            &mut bridge,
            &dir,
            "start",
            json!({"name": "A", "listen": "127.0.0.1:0", "contacts": [peer_id["public_key"]]}),
        );
        let request =
            |bridge: &mut Bridge, payload: Value| invoke(bridge, &dir, "request", payload);
        let group = request(
            &mut bridge,
            json!({"command": "group_create", "name": "Fields", "channel": "org.example.fields"}),
        )["group"]
            .as_str()
            .unwrap()
            .to_owned();
        request(
            &mut bridge,
            json!({"command": "group_add", "group": group, "contact": peer_nid, "label": "Pat"}),
        );
        let has = |value: &Value, names: &[&str]| {
            for name in names {
                assert!(value.get(*name).is_some(), "missing {name} in {value}");
            }
        };
        let list = request(&mut bridge, json!({"command": "group_list", "start": 0}));
        has(&list, &["groups", "next_start"]);
        has(
            &list["groups"][0],
            &[
                "group",
                "name",
                "owner_is_member",
                "key_changes_pending",
                "missing",
            ],
        );
        assert_eq!(list["groups"][0]["name"], "Fields");
        assert_eq!(list["groups"][0]["key_changes_pending"], 0);
        assert_eq!(list["groups"][0]["missing"], 0);
        let show = request(
            &mut bridge,
            json!({"command": "group_show", "group": group, "start": 0}),
        );
        has(
            &show,
            &[
                "group",
                "name",
                "channel",
                "owner_is_member",
                "members",
                "reports",
                "next_start",
                "counts",
                "key_changes",
                "members_without_route",
                "capacity",
            ],
        );
        has(&show["counts"], &["waiting", "missing"]);
        has(&show["key_changes"], &["pending"]);
        let member = show["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["member"] == json!(peer_nid))
            .expect("the added member is listed");
        has(
            member,
            &["member", "role", "label", "introduced_by", "exchange"],
        );
        assert_eq!(member["label"], "Pat");
        for place in ["group_places", "pending_invitations", "closed_invitations"] {
            has(&show["capacity"][place], &["used", "limit"]);
        }
        let keys = request(
            &mut bridge,
            json!({"command": "group_keys", "group": group, "start": 0}),
        );
        has(&keys, &["keys", "next_start"]);
        let invitations = request(&mut bridge, json!({"command": "group_invitations"}));
        assert_eq!(invitations["invitations"], json!([]));
        assert_eq!(invitations["refused"], 0);
        let status = request(&mut bridge, json!({"command": "status"}));
        for place in ["group_places", "pending_invitations", "closed_invitations"] {
            has(
                &status["group_network"]["capacity"][place],
                &["used", "limit"],
            );
        }
        has(
            &status["group_invitations"],
            &[
                "inbound",
                "outbound",
                "closed",
                "unreadable",
                "refused",
                "limit",
            ],
        );
        has(
            &status["group_network"]["invitations"],
            &[
                "inbound",
                "outbound",
                "closed",
                "unreadable",
                "refused",
                "limit",
            ],
        );
        assert_eq!(status["group_invitations"]["refused"], 0);
        let parsed = invoke(
            &mut bridge,
            &dir,
            "contact_parse",
            json!({"peer": peer_id["public_key"]}),
        );
        has(&parsed, &["id", "code"]);
        invoke(&mut bridge, &dir, "stop", json!({}));
    }

    #[test]
    fn personal_chat_reads_both_directions_across_restart_and_omits_blocked_contacts() {
        let root = TestDirectory::new();
        let (ad, bd) = (root.0.join("a"), root.0.join("b"));
        let (mut a, mut b) = (Bridge::default(), Bridge::default());
        let alice = invoke(&mut a, &ad, "identity", json!({}));
        let bob = invoke(&mut b, &bd, "identity", json!({}));
        let config = json!({"listen":"127.0.0.1:0","contacts":[alice["public_key"]]});
        let bs = invoke(&mut b, &bd, "start", config.clone());
        let settings = json!({"listen":"127.0.0.1:0","contacts":[bob["public_key"]],
            "routes":[{"destination":bob["id"], "via":bs["listen"]}]});
        let a_status = invoke(&mut a, &ad, "start", settings.clone());
        invoke(
            &mut b,
            &bd,
            "request",
            json!({"command":"route","to":alice["id"],"via":a_status["listen"]}),
        );
        let sent = invoke(
            &mut a,
            &ad,
            "request",
            json!({"command":"queue","to":bob["id"],"message":"hello","ttl_ms":60000}),
        );
        let to_bob = json!({"contact":bob["id"]});
        let to_alice = json!({"contact":alice["id"]});
        wait_for("personal conversation receipt", || {
            invoke(&mut a, &ad, "personal_messages", to_bob.clone())["messages"][0]["state"]
                == "delivered"
        });
        let list = invoke(&mut b, &bd, "personal_messages", json!({}));
        assert_eq!(
            list["conversations"][0]["incoming"],
            json!([sent["message_id"]])
        );
        assert_eq!(list["conversations"][0]["last"]["text"], "hello");
        let reply = invoke(
            &mut b,
            &bd,
            "request",
            json!({"command":"queue","to":alice["id"],"message":"hi back","ttl_ms":60000}),
        );
        wait_for("reply received", || {
            invoke(&mut a, &ad, "personal_messages", json!({}))["conversations"][0]["incoming"]
                == json!([reply["message_id"]])
        });
        invoke(&mut a, &ad, "stop", json!({}));
        invoke(&mut a, &ad, "start", settings);
        let rows = invoke(&mut a, &ad, "personal_messages", to_bob.clone());
        let rows = rows["messages"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row["text"] == "hello"
            && row["received_at_ms"] == sent["created_at_ms"]
            && row["author"] == alice["id"]));
        assert!(
            rows.iter()
                .any(|row| row["text"] == "hi back" && row.get("state").is_none())
        );
        assert!(
            a.dispatch(
                &ad,
                "app_request",
                &json!({"channel":"com.pathweft.app","contacts":[bob["id"]],"groups":true,
            "request":{"command":"personal_messages","contact":bob["id"]}})
                .to_string()
            )
            .is_err()
        );
        invoke(&mut b, &bd, "contact_block", to_alice.clone());
        assert_eq!(
            invoke(&mut b, &bd, "personal_messages", json!({}))["conversations"],
            json!([])
        );
        assert!(
            b.dispatch(&bd, "personal_messages", &to_alice.to_string())
                .is_err()
        );
        invoke(&mut a, &ad, "stop", json!({}));
        invoke(&mut b, &bd, "stop", json!({}));
    }

    /// Every text of one personal conversation, oldest first, read page by page as the chat does.
    fn conversation(bridge: &mut Bridge, dir: &Path, contact: &Value) -> Vec<String> {
        let (mut texts, mut start) = (Vec::new(), json!(0));
        while !start.is_null() {
            let page = json!({"contact":contact,"start":start});
            let page = invoke(bridge, dir, "personal_messages", page);
            let rows = page["messages"].as_array().unwrap();
            let rows = rows
                .iter()
                .map(|row| row["text"].as_str().unwrap().to_owned());
            texts.splice(0..0, rows);
            start = page["next_start"].clone();
        }
        texts
    }

    /// E-49: the saved inbox and outbox hold 64 entries each, and a chat must not stop there.
    #[test]
    fn personal_chat_goes_on_after_the_saved_stores_fill_up() {
        let root = TestDirectory::new();
        let (ad, bd) = (root.0.join("a"), root.0.join("b"));
        let (mut a, mut b) = (Bridge::default(), Bridge::default());
        let alice = invoke(&mut a, &ad, "identity", json!({}));
        let bob = invoke(&mut b, &bd, "identity", json!({}));
        let bob_settings = json!({"listen":"127.0.0.1:0","contacts":[alice["public_key"]]});
        let bob_node = invoke(&mut b, &bd, "start", bob_settings.clone());
        let alice_settings = json!({"listen":"127.0.0.1:0","contacts":[bob["public_key"]],
            "routes":[{"destination":bob["id"],"via":bob_node["listen"]}]});
        let alice_node = invoke(&mut a, &ad, "start", alice_settings.clone());
        let back = json!({"command":"route","to":alice["id"],"via":alice_node["listen"]});
        invoke(&mut b, &bd, "request", back);
        let texts: Vec<_> = (0..150).map(|n| format!("message {n}")).collect();
        for text in &texts {
            let queue = json!({"command":"queue","to":bob["id"],"message":text,"ttl_ms":600_000});
            invoke(&mut a, &ad, "request", queue);
            wait_for(text, || {
                let list = invoke(&mut a, &ad, "personal_messages", json!({}));
                list["conversations"][0]["last"]["state"] == "delivered"
            });
        }
        for _ in 0..2 {
            assert_eq!(conversation(&mut a, &ad, &bob["id"]), texts);
            assert_eq!(conversation(&mut b, &bd, &alice["id"]), texts);
            let list = invoke(&mut b, &bd, "personal_messages", json!({}));
            let row = &list["conversations"][0];
            assert_eq!(row["last"]["text"], texts[149].as_str());
            assert_eq!(row["incoming"].as_array().unwrap().len(), 150);
            // Old messages do not take the places that new ones and group copies need.
            let status = invoke(&mut a, &ad, "request", json!({"command":"status"}));
            let outbox = &status["outbox"]["entries"];
            assert!(outbox.as_u64().unwrap() <= 17, "{outbox} entries");
            // A restart changes nothing.
            invoke(&mut a, &ad, "stop", json!({}));
            invoke(&mut b, &bd, "stop", json!({}));
            invoke(&mut a, &ad, "start", alice_settings.clone());
            invoke(&mut b, &bd, "start", bob_settings.clone());
        }
        // Deleting a chat removes it here, also after a restart. The other person keeps it.
        let forget = json!({"contact":alice["id"]});
        let deleted = invoke(&mut b, &bd, "personal_forget", forget);
        assert_eq!(deleted["deleted"], 150);
        for _ in 0..2 {
            let list = invoke(&mut b, &bd, "personal_messages", json!({}));
            assert_eq!(list["conversations"], json!([]));
            assert_eq!(
                conversation(&mut b, &bd, &alice["id"]),
                Vec::<String>::new()
            );
            invoke(&mut b, &bd, "stop", json!({}));
            invoke(&mut b, &bd, "start", bob_settings.clone());
        }
        assert_eq!(conversation(&mut a, &ad, &bob["id"]), texts);
        invoke(&mut a, &ad, "stop", json!({}));
        invoke(&mut b, &bd, "stop", json!({}));
    }

    #[test]
    fn built_in_group_chat_checks_permissions_channel_and_queue_results() {
        let directory = TestDirectory::new();
        let mut bridge = Bridge::default();
        let dir = &directory.0;
        invoke(&mut bridge, dir, "start", json!({"listen":"127.0.0.1:0"}));
        let mut ask = |channel: &str, groups: bool, request: Value| {
            bridge
                .dispatch(
                    dir,
                    "app_request",
                    &json!({
                        "channel":channel, "groups":groups, "contacts":[], "request":request,
                    })
                    .to_string(),
                )
                .unwrap()
        };
        let chat = "com.pathweft.app";
        let create = json!({"command":"group_create","name":"Sunday hike"});
        assert!(!ask(chat, false, create.clone()).ok);
        let group = ask(chat, true, create).result.unwrap()["group"].clone();
        let read = json!({"command":"group_messages","group":group});
        let send = json!({"command":"group_send","group":group,"text":"Good morning"});
        for command in [
            read.clone(),
            json!({"command":"group_activity","group":group}),
            send.clone(),
            json!({"command":"group_retract","group":group,"target_msg_id":"00".repeat(32)}),
        ] {
            assert!(!ask(chat, false, command.clone()).ok);
            let other = ask("org.example.other", true, command);
            assert!(!other.ok);
            assert!(!other.error.unwrap().contains(group.as_str().unwrap()));
        }
        let empty = json!({"command":"group_send","group":group,"text":""});
        assert!(!ask(chat, true, empty).ok);
        assert_eq!(
            ask(chat, true, read.clone()).result.unwrap()["messages"],
            json!([])
        );
        let saved = ask(chat, true, send).result.unwrap();
        assert_eq!(saved["queued"], true);
        assert_eq!(saved["fanout_copies"], 0);
        assert_eq!(
            ask(chat, true, read.clone()).result.unwrap()["messages"][0]["deliveries"],
            json!([])
        );
        let retract =
            json!({"command":"group_retract","group":group,"target_msg_id":saved["msg_id"]});
        assert_eq!(
            ask(chat, true, retract.clone()).result.unwrap()["queued"],
            true
        );
        assert!(!ask(chat, true, retract).ok);
        let result = ask(chat, true, read).result.unwrap();
        assert_eq!(result["messages"].as_array().unwrap().len(), 1);
        assert_eq!(result["messages"][0]["kind"], "retracted");
        assert!(result["messages"][0].get("deliveries").is_none());
        assert!(!result.to_string().contains("Good morning"));
        for forbidden in [
            "group_invite_accept",
            "group_invite_decline",
            "group_key_approve",
        ] {
            let payload =
                json!({"channel":chat,"contacts":[],"groups":true,"request":{"command":forbidden}});
            assert!(
                bridge
                    .dispatch(dir, "app_request", &payload.to_string())
                    .is_err()
            );
        }
        invoke(&mut bridge, dir, "stop", json!({}));
    }

    /// A group of `channel` that A created with B in it, known on both sides.
    fn shared_group(
        (a, ad): (&mut Bridge, &Path),
        (b, bd): (&mut Bridge, &Path),
        (alice, bob): (&Value, &Value),
        channel: &str,
    ) -> Value {
        let create = json!({"command":"group_create","name":"Walks","channel":channel});
        let group = invoke(a, ad, "request", create)["group"].clone();
        let add = json!({"command":"group_add","group":group,"contact":bob["id"],"label":""});
        invoke(a, ad, "request", add);
        let export = json!({"command":"group_export","group":group});
        for event in invoke(a, ad, "request", export)["events"]
            .as_array()
            .unwrap()
        {
            let ingest = json!({"command":"group_ingest","group":group,"contact":alice["id"],
                "events":[event]});
            invoke(b, bd, "request", ingest);
        }
        group
    }

    /// One group message of A through the app path of `channel`, until its copy for B is
    /// delivered. Returns that copy as the app reads it.
    fn delivered_copy(a: &mut Bridge, ad: &Path, channel: &str, group: &Value) -> Value {
        let mut ask = |request: Value| {
            let payload = json!({"channel":channel,"groups":true,"contacts":[],"request":request});
            let reply = a.dispatch(ad, "app_request", &payload.to_string()).unwrap();
            assert!(reply.ok, "{:?}", reply.error);
            reply.result.unwrap()
        };
        let sent = ask(json!({"command":"group_send","group":group,"text":"Hi all"}));
        let read = json!({"command":"group_messages","group":group});
        let mut copy = Value::Null;
        wait_for("the copy for B is confirmed", || {
            let rows = ask(read.clone());
            let rows = rows["messages"].as_array().unwrap();
            let row = rows.iter().find(|row| row["message_id"] == sent["msg_id"]);
            copy = row.map_or(Value::Null, |row| row["deliveries"][0].clone());
            copy["state"] == "delivered"
        });
        copy
    }

    /// D-56 step 2, as the screens of the app read it: own rows say when and over what they left
    /// and when they were confirmed, a group copy says it only to the built-in chat, and only the
    /// owner can ask for one person's row of the network or who of a group is in reach.
    #[test]
    fn chat_rows_say_how_own_messages_left_and_other_apps_never_learn_it() {
        assert!(
            KOTLIN_APP_PROTOCOL.contains(&format!("const val CHAT_CHANNEL = \"{CHAT_CHANNEL}\""))
        );
        let root = TestDirectory::new();
        let (ad, bd) = (root.0.join("a"), root.0.join("b"));
        let (mut a, mut b) = (Bridge::default(), Bridge::default());
        let alice = invoke(&mut a, &ad, "identity", json!({}));
        let bob = invoke(&mut b, &bd, "identity", json!({}));
        let config = json!({"listen":"127.0.0.1:0","contacts":[alice["public_key"]]});
        let bs = invoke(&mut b, &bd, "start", config);
        let settings = json!({"listen":"127.0.0.1:0","contacts":[bob["public_key"]],
            "routes":[{"destination":bob["id"], "via":bs["listen"]}]});
        let a_status = invoke(&mut a, &ad, "start", settings.clone());
        let back = json!({"command":"route","to":alice["id"],"via":a_status["listen"]});
        invoke(&mut b, &bd, "request", back);

        let queue = json!({"command":"queue","to":bob["id"],"message":"hello","ttl_ms":60000});
        invoke(&mut a, &ad, "request", queue);
        let to_bob = json!({"contact":bob["id"]});
        let mut text = Value::Null;
        wait_for("the text is confirmed", || {
            text = invoke(&mut a, &ad, "personal_messages", to_bob.clone())["messages"][0].clone();
            text["state"] == "delivered"
        });
        let left = text["left"].as_object().unwrap();
        assert_eq!((left.len(), &left["over"]), (2, &json!("fixed")), "{text}");
        assert!(
            text["confirmed_ms"].as_u64() >= left["at_ms"].as_u64(),
            "{text}"
        );
        let theirs = json!({"contact":alice["id"]});
        let theirs = &invoke(&mut b, &bd, "personal_messages", theirs)["messages"][0];
        assert!(theirs.get("left").is_none() && theirs.get("confirmed_ms").is_none());

        let ends = ((&mut a, ad.as_path()), (&mut b, bd.as_path()));
        let chat = shared_group(ends.0, ends.1, (&alice, &bob), CHAT_CHANNEL);
        let ends = ((&mut a, ad.as_path()), (&mut b, bd.as_path()));
        let other = shared_group(ends.0, ends.1, (&alice, &bob), "org.example.walks");
        let own = delivered_copy(&mut a, &ad, CHAT_CHANNEL, &chat);
        assert_eq!(own["left"]["over"], "fixed", "{own}");
        assert!(
            own["confirmed_ms"].as_u64() >= own["left"]["at_ms"].as_u64(),
            "{own}"
        );
        let app = delivered_copy(&mut a, &ad, "org.example.walks", &other);
        assert_eq!(app, json!({"member":bob["id"],"state":"delivered"}));

        // One person's row, and who of a group is in reach: the owner may ask, no app.
        let one = json!({"command":"network","contact":bob["id"],"watching":true});
        let one = invoke(&mut a, &ad, "request", one);
        assert_eq!(one["people"].as_array().unwrap().len(), 1, "{one}");
        assert_eq!(one["people"][0]["id"], bob["id"]);
        assert_eq!(one["people"][0]["path"], json!({"over":"fixed"}));
        let reach = invoke(
            &mut a,
            &ad,
            "request",
            json!({"command":"group_reach","group":chat}),
        );
        let member = json!({"id":bob["id"],"contact":true,"in_reach":true,"over":"fixed"});
        assert_eq!(reach, json!({"total":1,"in_reach":1,"members":[member]}));
        for channel in [CHAT_CHANNEL, "org.example.walks"] {
            for request in [
                json!({"command":"group_reach","group":chat}),
                json!({"command":"network","contact":bob["id"],"watching":true}),
            ] {
                let payload = json!({"channel":channel,"groups":true,"contacts":[bob["id"]],
                    "request":request});
                assert!(
                    a.dispatch(&ad, "app_request", &payload.to_string())
                        .is_err()
                );
            }
        }

        // All of it is still there after a restart.
        invoke(&mut a, &ad, "stop", json!({}));
        invoke(&mut a, &ad, "start", settings);
        let again = invoke(&mut a, &ad, "personal_messages", to_bob)["messages"][0].clone();
        assert_eq!(again, text);
        let payload = json!({"channel":CHAT_CHANNEL,"groups":true,"contacts":[],
            "request":{"command":"group_messages","group":chat}});
        let read = a
            .dispatch(&ad, "app_request", &payload.to_string())
            .unwrap();
        assert_eq!(read.result.unwrap()["messages"][0]["deliveries"][0], own);
        invoke(&mut a, &ad, "stop", json!({}));
        invoke(&mut b, &bd, "stop", json!({}));
    }

    /// Three Android hosts with default settings and only in-process raw adapter pipes.
    /// No manual route, TCP connection between hosts, or direct owner membership write.
    #[test]
    fn built_in_group_chat_invites_two_contacts_and_exchanges_text_over_adapters() {
        group_chat_over_adapters(false);
    }

    #[test]
    fn built_in_group_chat_recovers_from_another_member_with_author_offline() {
        group_chat_over_adapters(true);
    }

    fn group_chat_over_adapters(recover: bool) {
        let directory = TestDirectory::new();
        let dirs = ["a", "b", "c"].map(|name| directory.0.join(name));
        let mut phones = [Bridge::default(), Bridge::default(), Bridge::default()];
        let ids: Vec<_> = phones
            .iter_mut()
            .zip(&dirs)
            .map(|(phone, dir)| invoke(phone, dir, "identity", json!({})))
            .collect();
        let start = |phone: &mut Bridge, i: usize| {
            let contacts: Vec<_> = ids
                .iter()
                .filter(|p| p["id"] != ids[i]["id"])
                .map(|p| &p["public_key"])
                .collect();
            invoke(
                phone,
                &dirs[i],
                "start",
                json!({"listen":"127.0.0.1:0","contacts":contacts}),
            );
        };
        for (i, phone) in phones.iter_mut().enumerate() {
            start(phone, i);
        }
        let connect = |i: usize, j: usize| {
            spawn_tapped_unix_pipe(
                &dirs[i].join(ADAPTER_SOCKET_FILE),
                json!({"adapter":1,"role":"initiator","kind":"ble","slot":format!("127.0.0.1:{}",47100 + j)}),
                &dirs[j].join(ADAPTER_SOCKET_FILE),
                json!({"adapter":1,"role":"responder","kind":"ble","slot":format!("127.0.0.1:{}",47100 + i)}),
            )
        };
        let mut pipes = vec![connect(0, 1), connect(0, 2)];
        // B and C first meet after A goes offline in the recovery case. Neither can
        // have a cached catalog or already be cooling down from a walk with the other.
        if !recover {
            pipes.push(connect(1, 2));
        }
        let owner = |phones: &mut [Bridge; 3], i: usize, cmd: Value| {
            invoke(&mut phones[i], &dirs[i], "request", cmd)
        };
        let app = |phones: &mut [Bridge; 3], i: usize, cmd: Value, contacts: Value| {
            let payload = json!({"channel":"com.pathweft.app","groups":true,"contacts":contacts,"request":cmd});
            phones[i]
                .dispatch(&dirs[i], "app_request", &payload.to_string())
                .unwrap()
        };
        wait_for("three connected Android hosts", || {
            (0..3).all(|i| {
                let expected = if recover && i != 0 { 1 } else { 2 };
                owner(&mut phones, i, json!({"command":"status"}))["discovery"]["neighbours"]
                    == expected
            })
        });
        let group = app(
            &mut phones,
            0,
            json!({"command":"group_create","name":"Hiking club"}),
            json!([]),
        )
        .result
        .unwrap()["group"]
            .clone();
        for i in [1, 2] {
            let invite = json!({"command":"group_add","group":group,"contact":ids[i]["id"]});
            assert!(!app(&mut phones, 0, invite.clone(), json!([])).ok);
            let staged = app(&mut phones, 0, invite, json!([ids[i]["id"]]));
            assert!(staged.ok, "{:?}", staged.error);
            let offers = json!({"command":"group_invitations"});
            let started = Instant::now();
            let mut reported = false;
            wait_for(&format!("signed invitation preview on host {i}"), || {
                if !reported && started.elapsed() > Duration::from_secs(15) {
                    reported = true;
                    for host in [0, i] {
                        let list = owner(&mut phones, host, offers.clone());
                        let phases = list["invitations"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|row| &row["phase"])
                            .collect::<Vec<_>>();
                        let status = owner(&mut phones, host, json!({"command":"status"}));
                        eprintln!("host {host}: {phases:?}, discovery {}", status["discovery"]);
                        let buffer = lock_events(&phones[host].events);
                        for (_, event) in &buffer.others {
                            if event["event"] == "rejected" {
                                eprintln!("host {host} rejected: {}", event["details"]["error"]);
                            }
                        }
                    }
                }
                owner(&mut phones, i, offers.clone())["invitations"][0]["phase"] == "ready"
            });
            let offer = owner(&mut phones, i, offers)["invitations"][0].clone();
            assert_eq!(offer["preview"]["name"], "Hiking club");
            let events = invoke(&mut phones[i], &dirs[i], "events", json!({}));
            assert!(
                events["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|event| event["event"] == "group_invitation_ready"
                        && event["details"]["offer"] == offer["offer"])
            );
            assert_eq!(
                owner(
                    &mut phones,
                    0,
                    json!({"command":"group_show","group":group})
                )["members"]
                    .as_array()
                    .unwrap()
                    .len(),
                i
            );
            owner(
                &mut phones,
                i,
                json!({"command":"group_invite_accept","group":group,
                "offer":offer["offer"],"add_event_id":offer["add_event_id"]}),
            );
            wait_for("owner consent and publication", || {
                owner(&mut phones, i, json!({"command":"group_invitations"}))["invitations"][0]["phase"]
                    == "joined"
            });
        }
        wait_for("membership update on first invitee", || {
            owner(
                &mut phones,
                1,
                json!({"command":"group_show","group":group}),
            )["members"]
                .as_array()
                .unwrap()
                .len()
                == 3
        });
        let read = json!({"command":"group_messages","group":group});
        let activity = json!({"command":"group_activity","group":group});
        if recover {
            // C stays running but loses its only link. A retracts one message before
            // C returns, and leaves another in the live outbox for later delivery.
            drop(pipes.pop().unwrap());
            wait_for("returning member disconnected", || {
                owner(&mut phones, 2, json!({"command":"status"}))["discovery"]["neighbours"] == 0
            });
            let send = |phones: &mut [Bridge; 3], text: &str| {
                let sent = app(
                    phones,
                    0,
                    json!({"command":"group_send","group":group,"text":text}),
                    json!([]),
                )
                .result
                .unwrap();
                assert_eq!(sent["fanout_copies"], 2);
                sent["msg_id"].clone()
            };
            let history = |phones: &mut [Bridge; 3], i| {
                app(phones, i, read.clone(), json!([])).result.unwrap()["messages"].clone()
            };
            let withdrawn = "Old meeting point";
            let target = send(&mut phones, withdrawn);
            wait_for("B receives the original before retraction", || {
                history(&mut phones, 1)[0]["text"] == withdrawn
            });
            let retract = json!({"command":"group_retract","group":group,"target_msg_id":target});
            assert_eq!(
                app(&mut phones, 0, retract, json!([])).result.unwrap()["queued"],
                true
            );
            wait_for("B holds the signed retraction", || {
                history(&mut phones, 1)[0]["kind"] == "retracted"
            });
            let missed = "Saved while you were away";
            let id = send(&mut phones, missed);
            wait_for("third member retains the missed message", || {
                history(&mut phones, 1)[1]["message_id"] == id
            });
            assert_eq!(history(&mut phones, 2), json!([]));
            // A's live outbox is now offline. B has no local copy queued to send to C.
            drop(pipes);
            invoke(&mut phones[0], &dirs[0], "stop", json!({}));
            let (capture, pipe) = connect(1, 2);
            let started = Instant::now();
            let mut reports = [1, 5, 15, 19].into_iter().peekable();
            let mut arrivals = Vec::new();
            wait_for("automatic third-member recovery", || {
                let events = invoke(&mut phones[2], &dirs[2], "events", json!({}));
                for event in events["events"].as_array().unwrap() {
                    if event["event"] == "group_message_received" {
                        arrivals.push(event["details"].clone());
                    }
                    if event["event"] == "rejected" {
                        eprintln!("C rejected: {}", event["details"]["error"]);
                    }
                }
                if reports
                    .next_if(|t| started.elapsed() > Duration::from_secs(*t))
                    .is_some()
                {
                    let rows = history(&mut phones, 2);
                    eprintln!(
                        "recovery at {:?}: arrivals {}, rows {}, message {}, tombstone {}",
                        started.elapsed(),
                        arrivals.len(),
                        rows.as_array().unwrap().len(),
                        rows.as_array()
                            .unwrap()
                            .iter()
                            .any(|r| r["message_id"] == id),
                        rows.as_array()
                            .unwrap()
                            .iter()
                            .any(|r| r["message_id"] == target && r["kind"] == "retracted")
                    );
                    for i in [1, 2] {
                        let status = owner(&mut phones, i, json!({"command":"status"}));
                        let progress = phones[i]
                            .host
                            .as_ref()
                            .unwrap()
                            .node
                            .catchup_progress_for_test(
                                serde_json::from_value(group.clone()).unwrap(),
                                serde_json::from_value(ids[3 - i]["id"].clone()).unwrap(),
                            );
                        eprintln!(
                            "host {i}: discovery {}, membership {}/{}, refused {}, dropped {}, hello {}, secure {}, undecryptable {}, rejected {}, progress {progress}",
                            status["discovery"],
                            status["group_network"]["summaries_sent"],
                            status["group_network"]["summaries_received"],
                            status["group_messages"]["refused"],
                            status["group_network"]["dropped"],
                            status["hello_received"],
                            status["secure_received"],
                            status["undecryptable"],
                            status["rejected"],
                        );
                    }
                }
                !arrivals.is_empty() && history(&mut phones, 2).as_array().unwrap().len() == 2
            });
            eprintln!("recovery complete at {:?}", started.elapsed());
            assert_eq!(arrivals.len(), 1, "a retracted-on-arrival item is silent");
            assert_eq!(arrivals[0]["catchup"], true);
            assert_eq!(arrivals[0]["retract"], false);
            assert_eq!(arrivals[0]["message_id"], id);
            assert_eq!(arrivals[0]["author"], ids[0]["id"]);
            let rows = history(&mut phones, 2);
            let row = |message: &Value| {
                rows.as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["message_id"] == *message)
                    .unwrap()
            };
            assert_eq!(row(&id)["text"], missed);
            assert_eq!(row(&id)["author"], ids[0]["id"]);
            assert_eq!(row(&target)["kind"], "retracted");
            assert!(row(&target).get("text").is_none());
            let preview = app(&mut phones, 2, activity.clone(), json!([]))
                .result
                .unwrap();
            assert_eq!(preview["incoming"], json!([id]));
            assert!(!preview.to_string().contains(withdrawn));
            drop(pipe);
            {
                let bytes = capture.lock().unwrap();
                for plain in [missed, withdrawn, "Hiking club", group.as_str().unwrap()] {
                    assert!(!bytes.windows(plain.len()).any(|w| w == plain.as_bytes()));
                }
            }
            // Both the tombstone and the visible item must survive a restart. A
            // still needs a live receipt; its late copy must not alert C again.
            invoke(&mut phones[2], &dirs[2], "stop", json!({}));
            start(&mut phones[2], 2);
            assert_eq!(history(&mut phones, 2), rows);
            start(&mut phones[0], 0);
            let delivered = |phones: &mut [Bridge; 3]| {
                let sent = history(phones, 0);
                let copies = sent[1]["deliveries"].as_array().unwrap();
                let copy = copies.iter().find(|r| r["member"] == ids[2]["id"]).unwrap();
                copy["state"] == "delivered"
            };
            assert!(!delivered(&mut phones));
            let (_, late) = connect(0, 2);
            wait_for("A receives C's live receipt", || delivered(&mut phones));
            drop(late);
            assert_eq!(history(&mut phones, 2), rows);
            assert_eq!(
                app(&mut phones, 2, activity, json!([])).result.unwrap(),
                preview
            );
            let events = invoke(&mut phones[2], &dirs[2], "events", json!({}));
            assert!(
                events["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|event| { event["event"] != "group_message_received" })
            );
            for (phone, dir) in phones.iter_mut().zip(&dirs) {
                invoke(phone, dir, "stop", json!({}));
            }
            return;
        }
        // B and C were already connected before they shared a group. Neither has
        // sent any chat yet. They must recognise one another without a reconnect.
        wait_for("direct membership link between the invitees", || {
            [(1, 2), (2, 1)].into_iter().all(|(i, other)| {
                owner(
                    &mut phones,
                    i,
                    json!({"command":"group_show","group":group}),
                )["members"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["member"] == ids[other]["id"] && row["exchange"] == "routed")
            })
        });
        let text = "Meet at the bridge";
        let sent = app(
            &mut phones,
            1,
            json!({"command":"group_send","group":group,"text":text}),
            json!([]),
        )
        .result
        .unwrap();
        assert_eq!(sent["fanout_copies"], 2);
        wait_for("text visible to both other members", || {
            [0, 2].into_iter().all(|i| {
                app(&mut phones, i, read.clone(), json!([])).result.unwrap()["messages"][0]["text"]
                    == text
            })
        });
        let preview = app(&mut phones, 0, activity.clone(), json!([]))
            .result
            .unwrap();
        assert_eq!(preview["incoming"], json!([sent["msg_id"]]));
        assert_eq!(preview["last"]["text"], text);
        assert_eq!(
            app(&mut phones, 1, activity.clone(), json!([]))
                .result
                .unwrap()["incoming"],
            json!([])
        );
        assert!(
            app(&mut phones, 2, read.clone(), json!([])).result.unwrap()["messages"][0]
                .get("deliveries")
                .is_none()
        );
        wait_for("both individual delivery receipts", || {
            let sender = app(&mut phones, 1, read.clone(), json!([])).result.unwrap();
            let rows = sender["messages"][0]["deliveries"].as_array().unwrap();
            rows.len() == 2
                && [0, 2].into_iter().all(|i| {
                    rows.iter()
                        .any(|row| row["member"] == ids[i]["id"] && row["state"] == "delivered")
                })
        });
        // D-56: the built-in chat also learns how each copy left, here to a neighbour over
        // Bluetooth, and when it was confirmed.
        let sender = app(&mut phones, 1, read.clone(), json!([])).result.unwrap();
        for row in sender["messages"][0]["deliveries"].as_array().unwrap() {
            assert_eq!(row["left"]["over"], "bluetooth", "{row}");
            assert_eq!(row["left"]["hops"][0], 1, "{row}");
            assert!(
                row["confirmed_ms"].as_u64() >= row["left"]["at_ms"].as_u64(),
                "{row}"
            );
        }
        let retract =
            json!({"command":"group_retract","group":group,"target_msg_id":sent["msg_id"]});
        assert_eq!(
            app(&mut phones, 2, retract.clone(), json!([]))
                .error
                .as_deref(),
            Some("not authorized to retract this message")
        );
        assert_eq!(
            app(&mut phones, 1, retract, json!([])).result.unwrap()["queued"],
            true
        );
        wait_for("retraction at both other members", || {
            [0, 2].into_iter().all(|i| {
                let rows = app(&mut phones, i, read.clone(), json!([])).result.unwrap();
                rows["messages"][0]["kind"] == "retracted" && !rows.to_string().contains(text)
            })
        });
        let preview = app(&mut phones, 0, activity, json!([])).result.unwrap();
        assert_eq!(preview["incoming"], json!([]));
        assert_eq!(preview["last"]["kind"], "retracted");
        assert!(!preview.to_string().contains(text));
        for (capture, pipe) in pipes {
            drop(pipe);
            let bytes = capture.lock().unwrap();
            for plain in [text, "Hiking club", group.as_str().unwrap()] {
                assert!(!bytes.windows(plain.len()).any(|w| w == plain.as_bytes()));
            }
        }
        for (phone, dir) in phones.iter_mut().zip(&dirs) {
            invoke(phone, dir, "stop", json!({}));
        }
    }

    /// D-39 on Android: the bridge answers `group_status` only when the scoped request carries
    /// `groups: true`, which Kotlin sets from the owner's switch in Android's own app registry.
    #[test]
    fn group_status_needs_the_flag_shows_only_the_apps_channel_and_ignores_blocks() {
        let directory = TestDirectory::new();
        let dir = directory.0.join("a");
        let peer_dir = directory.0.join("p");
        let mut bridge = Bridge::default();
        let mut peer = Bridge::default();
        invoke(&mut bridge, &dir, "identity", json!({}));
        let peer_id = invoke(&mut peer, &peer_dir, "identity", json!({}));
        let peer_nid = peer_id["id"].as_str().unwrap().to_owned();
        invoke(
            &mut bridge,
            &dir,
            "start",
            json!({"name": "A", "listen": "127.0.0.1:0", "contacts": [peer_id["public_key"]]}),
        );
        let create = |bridge: &mut Bridge, name: &str, channel: &str| -> String {
            invoke(
                bridge,
                &dir,
                "request",
                json!({"command": "group_create", "name": name, "channel": channel}),
            )["group"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let chat = create(&mut bridge, "Chat group", "org.example.chat");
        let notes = create(&mut bridge, "Notes group", "org.example.notes");
        invoke(
            &mut bridge,
            &dir,
            "request",
            json!({"command": "group_add", "group": chat, "contact": peer_nid, "label": ""}),
        );
        let ask = |bridge: &mut Bridge, channel: &str, extra: Value, start: Option<u64>| {
            let mut payload = json!({
                "channel": channel, "contacts": [peer_nid],
                "request": {"command": "group_status"},
            });
            if let Some(start) = start {
                payload["request"]["start"] = json!(start);
            }
            for (name, value) in extra.as_object().unwrap() {
                payload[name] = value.clone();
            }
            bridge
                .dispatch(&dir, "app_request", &payload.to_string())
                .unwrap_or_else(|error| panic!("group_status was not accepted: {error:#}"))
        };

        // Off by default: no flag, or an explicit false, is the refusal an app without the
        // permission gets on the desktop. It names no group.
        for extra in [json!({}), json!({"groups": false})] {
            let refused = ask(&mut bridge, "org.example.chat", extra, None);
            assert!(!refused.ok);
            assert_eq!(
                refused.error.as_deref(),
                Some("app has no groups permission")
            );
            assert!(refused.result.is_none());
            assert!(!serde_json::to_string(&refused).unwrap().contains(&chat));
        }
        // With the flag the app sees its own channel only, in exactly the desktop's rows.
        let chat_rows = json!({"group": chat, "name": "Chat group", "owner_is_member": true,
            "key_approval_needed": false});
        let answered = ask(
            &mut bridge,
            "org.example.chat",
            json!({"groups": true}),
            None,
        );
        assert!(answered.ok, "{:?}", answered.error);
        let result = answered.result.unwrap();
        assert_eq!(result["groups"], json!([chat_rows]));
        assert_eq!(result["next_start"], Value::Null);
        let other = ask(
            &mut bridge,
            "org.example.notes",
            json!({"groups": true}),
            None,
        )
        .result
        .unwrap();
        assert_eq!(
            other["groups"],
            json!([{"group": notes, "name": "Notes group", "owner_is_member": true,
                "key_approval_needed": false}])
        );
        let nobody = ask(
            &mut bridge,
            "org.example.other",
            json!({"groups": true}),
            None,
        )
        .result
        .unwrap();
        assert_eq!(nobody["groups"], json!([]));
        // Paging: a start past the end gives no rows.
        let past = ask(
            &mut bridge,
            "org.example.chat",
            json!({"groups": true}),
            Some(1),
        )
        .result
        .unwrap();
        assert_eq!(past["groups"], json!([]));
        // A personal block changes no byte of the reply: not of the member, not of a stopped node.
        invoke(
            &mut bridge,
            &dir,
            "contact_block",
            json!({"contact": peer_nid}),
        );
        let blocked = ask(
            &mut bridge,
            "org.example.chat",
            json!({"groups": true}),
            None,
        )
        .result
        .unwrap();
        assert_eq!(blocked, result);
        invoke(
            &mut bridge,
            &dir,
            "contact_unblock",
            json!({"contact": peer_nid}),
        );
        assert_eq!(
            ask(
                &mut bridge,
                "org.example.chat",
                json!({"groups": true}),
                None
            )
            .result
            .unwrap(),
            result
        );
        // The node's own entry point never answers it: only the flag-checking bridge path does.
        let host = bridge.host.as_ref().unwrap();
        let direct = host.runtime.block_on(host.node.request_for_app(
            serde_json::from_value("org.example.chat".into()).unwrap(),
            &[],
            serde_json::from_value(json!({"command": "group_status"})).unwrap(),
        ));
        assert!(!direct.ok);
        assert_eq!(
            direct.error.as_deref(),
            Some("app has no groups permission")
        );
        // The flag grants nothing else, and an unknown field is still refused.
        let send = json!({"channel": "org.example.chat", "contacts": [peer_nid], "groups": true,
            "request": {"command": "send", "to": "ab".repeat(32), "message": "x"}});
        let reply = bridge
            .dispatch(&dir, "app_request", &send.to_string())
            .unwrap();
        assert_eq!(
            reply.error.as_deref(),
            Some("recipient is outside the app grant")
        );
        let unknown = json!({"channel": "org.example.chat", "contacts": [], "groups": true,
            "extra": 1, "request": {"command": "group_status"}});
        assert!(
            bridge
                .dispatch(&dir, "app_request", &unknown.to_string())
                .is_err()
        );
        // A non-numeric start is refused by the parser, not turned into 0.
        let bad = json!({"channel": "org.example.chat", "contacts": [], "groups": true,
            "request": {"command": "group_status", "start": "x"}});
        assert!(
            bridge
                .dispatch(&dir, "app_request", &bad.to_string())
                .is_err()
        );
        invoke(&mut bridge, &dir, "stop", json!({}));
    }

    /// The same request while the network is stopped is the usual refusal, with or without the flag.
    #[test]
    fn group_status_while_stopped_is_the_usual_stopped_error() {
        let directory = TestDirectory::new();
        let dir = directory.0.join("a");
        let mut bridge = Bridge::default();
        invoke(&mut bridge, &dir, "identity", json!({}));
        let payload = json!({"channel": "org.example.chat", "contacts": [], "groups": true,
            "request": {"command": "group_status"}});
        let error = bridge
            .dispatch(&dir, "app_request", &payload.to_string())
            .err()
            .unwrap();
        assert!(
            format!("{error:#}").contains("node is stopped"),
            "{error:#}"
        );
    }

    /// The Android scanner takes a group invitation reference (`PGI1` text) of at most 200 characters.
    /// That number is derived here from the node's own parser: the prefix, plus the unpadded
    /// base64 of the longest reference (120 bytes of identity, group, offer and expiry, then a
    /// route of 27 bytes for an IPv6 address with its flow and scope numbers). The step 4
    /// addendum gives the layout, not this number.
    #[test]
    fn the_scanners_group_invitation_limit_is_the_longest_reference_the_node_decodes() {
        use pathweft_core::group_invite::InvitationReference;
        const NONE: &str = "PGI12Ysfq4oDPv6X7-vFqQ_1JMurUA5lt6mphUt0s8zMRGL4ZMgtWTl_BryoIo_X2S03ivVO3rAtQLs9VPZDBXGCMHGwnm7MRPgWthtY5Rl9TihJZROSuDSe0ai7vk0X9zHDZ9e4okpbR469FkPcMEyqZP__________AA";
        const V4: &str = "PGI12Ysfq4oDPv6X7-vFqQ_1JMurUA5lt6mphUt0s8zMRGL4ZMgtWTl_BryoIo_X2S03ivVO3rAtQLs9VPZDBXGCMHGwnm7MRPgWthtY5Rl9TihJZROSuDSe0ai7vk0X9zHDad8NfTvaRkWcmKKFZYDEJP__________BMAAAge3mQ";
        const V6: &str = "PGI12Ysfq4oDPv6X7-vFqQ_1JMurUA5lt6mphUt0s8zMRGL4ZMgtWTl_BryoIo_X2S03ivVO3rAtQLs9VPZDBXGCMHGwnm7MRPgWthtY5Rl9TihJZROSuDSe0ai7vk0X9zHDv7XgR6hMTtSndEnAhct-tv__________Bv__________________________________";
        let decoded: Vec<_> = [NONE, V4, V6]
            .iter()
            .map(|text| InvitationReference::decode(text).unwrap())
            .collect();
        // Each fixture is exactly what the node writes for that reference.
        for (text, reference) in [NONE, V4, V6].iter().zip(&decoded) {
            assert_eq!(&reference.encode(), text);
        }
        assert_eq!(
            [NONE.len(), V4.len(), V6.len()],
            [166, 174, 200],
            "shortest, IPv4 and longest"
        );
        assert!(decoded[0].route.is_none());
        assert!(decoded[2].route.unwrap().is_ipv6());
        // One more character is refused by the node, which is why the scanner stops at 200.
        let too_long = format!("{V6}A");
        assert!(InvitationReference::decode(&too_long).is_err());
        // The Kotlin scanner and its test hold the same numbers and the same longest text.
        let scanner = include_str!(
            "../../../android/app/src/main/java/org/estudely/pathweft/QrFrameDecoder.kt"
        );
        assert!(scanner.contains("const val GROUP_INVITE_PREFIX = \"PGI1\""));
        assert!(scanner.contains("const val MAX_GROUP_INVITE_CHARS = 200\n"));
        let jvm = include_str!(
            "../../../android/app/src/test/java/org/estudely/pathweft/GroupInviteReferenceTest.kt"
        );
        for text in [NONE, V4, V6] {
            assert!(jvm.contains(text), "the JVM test lacks {text}");
        }
    }

    const KOTLIN_APP_PROTOCOL: &str = include_str!(
        "../../../android/app/src/main/java/org/estudely/pathweft/AppAccessRegistry.kt"
    );

    /// The quoted names between `after` and the next `until` in the provider's Kotlin contract.
    fn kotlin_names(after: &str, until: char) -> Vec<String> {
        let start = KOTLIN_APP_PROTOCOL
            .find(after)
            .unwrap_or_else(|| panic!("{after} missing"))
            + after.len();
        let text = &KOTLIN_APP_PROTOCOL[start..];
        text[..text.find(until).unwrap()]
            .split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    }

    /// Every group method the Android provider offers works through the bridge for the app's own
    /// group, with the provider's fields, and only with the groups permission.
    #[test]
    fn bridge_takes_every_kotlin_group_method_for_the_apps_own_groups() {
        let directory = TestDirectory::new();
        let (dir, peer_dir) = (directory.0.join("a"), directory.0.join("p"));
        let (mut bridge, mut peer) = (Bridge::default(), Bridge::default());
        let peer_id = invoke(&mut peer, &peer_dir, "identity", json!({}));
        let contact = peer_id["id"].clone();
        let start = json!({"listen":"127.0.0.1:0","contacts":[peer_id["public_key"]]});
        invoke(&mut bridge, &dir, "start", start.clone());
        let app = "org.example.chat";
        let ask = |bridge: &mut Bridge, channel: &str, groups: bool, request: &Value| {
            let payload =
                json!({"channel":channel,"contacts":[contact],"groups":groups,"request":request});
            bridge.dispatch(&dir, "app_request", &payload.to_string())
        };
        let done = |bridge: &mut Bridge, request: Value| {
            let reply = ask(bridge, app, true, &request).unwrap();
            assert!(reply.ok, "{request}: {:?}", reply.error);
            reply.result.unwrap()
        };
        let create = json!({"command":"group_create","name":"Hiking club"});
        let group = done(&mut bridge, create.clone())["group"].clone();
        let send = json!({"command":"group_send","group":group,"text":"See you at nine",
            "lifetime_ms":60_000,"hops":2});
        let id = done(&mut bridge, send.clone())["msg_id"].clone();
        let one = |command: &str| json!({"command":command,"group":group,"message_id":id});
        // In an order in which each one can succeed. The forgotten record and text go last.
        let requests = [
            json!({"command":"group_status"}),
            create,
            json!({"command":"group_add","group":group,"contact":contact}),
            send,
            json!({"command":"group_messages","group":group,"start":0}),
            one("group_message_read"),
            json!({"command":"group_outbox","group":group,"start":0}),
            one("group_outbox_cancel"),
            json!({"command":"group_retract","group":group,"target_msg_id":id}),
            one("group_outbox_forget"),
            one("group_message_forget"),
        ];
        let name = |request: &Value| request["command"].as_str().unwrap().to_owned();
        let mut offered = kotlin_names("val GROUP_METHODS = setOf(", ')');
        offered.sort();
        let mut tested: Vec<_> = requests.iter().map(name).collect();
        tested.sort();
        assert_eq!(offered, tested);
        for request in &requests {
            let off = ask(&mut bridge, app, false, request).unwrap();
            assert_eq!(off.error.as_deref(), Some("app has no groups permission"));
            if request.get("group").is_some() {
                let other = ask(&mut bridge, "org.example.other", true, request).unwrap();
                assert_eq!(
                    other.error.as_deref(),
                    Some("group unavailable to this app"),
                    "{request}"
                );
            }
            // The app can never supply its own channel, as a field the node would believe.
            let mut forged = request.clone();
            forged["channel"] = json!("org.example.other");
            assert!(ask(&mut bridge, app, true, &forged).is_err(), "{forged}");
        }
        for request in requests {
            done(&mut bridge, request);
        }

        // Android reports the uninstall: the text goes, also after a restart, and the group stays.
        let gone = json!({"command":"group_forget_app","channel":app});
        assert!(ask(&mut bridge, app, true, &gone).is_err(), "owner only");
        let erased = invoke(&mut bridge, &dir, "request", gone.clone());
        assert_eq!(erased["groups"], 2);
        assert_eq!(erased["erased"], 1);
        invoke(&mut bridge, &dir, "stop", json!({}));
        invoke(&mut bridge, &dir, "start", start);
        let read = json!({"command":"group_messages","group":group});
        assert_eq!(done(&mut bridge, read)["messages"], json!([]));
        let status = done(&mut bridge, json!({"command":"group_status"}));
        assert_eq!(status["groups"].as_array().unwrap().len(), 2);
        assert_eq!(invoke(&mut bridge, &dir, "request", gone)["erased"], 0);
        invoke(&mut bridge, &dir, "stop", json!({}));
    }

    /// E-17: Android's `access_status` is answered by the provider in Kotlin, never by the bridge, so
    /// the feature list lives in `AppAccessProtocol`. It must be the desktop list plus `contacts`.
    #[test]
    fn kotlin_feature_list_is_the_node_list_plus_contacts_and_matches_the_version() {
        let mut expected: Vec<String> = pathweft_node::APP_FEATURES
            .iter()
            .map(|feature| (*feature).to_owned())
            .collect();
        expected.push("contacts".into());
        assert_eq!(kotlin_names("val FEATURES = listOf(", ')'), expected);
        assert_eq!(
            kotlin_names("const val PROTOCOL_STATUS = ", '\n'),
            [pathweft_node::APP_PROTOCOL_STATUS]
        );
        assert!(KOTLIN_APP_PROTOCOL.contains(&format!(
            "const val PROTOCOL_VERSION = {}\n",
            pathweft_node::APP_PROTOCOL_VERSION
        )));
    }

    /// E-17: every operation behind a node feature is accepted by the bridge's `app_request`, and
    /// `access_status` (and `request_access` and `contacts`, which the provider answers itself) is
    /// not a bridge operation.
    #[test]
    fn bridge_accepts_every_node_feature_operation_and_not_access_status() {
        let directory = TestDirectory::new();
        let dir = directory.0.join("a");
        let peer_dir = directory.0.join("p");
        let mut bridge = Bridge::default();
        let mut peer = Bridge::default();
        invoke(&mut bridge, &dir, "identity", json!({}));
        let peer_id = invoke(&mut peer, &peer_dir, "identity", json!({}));
        let peer_nid = peer_id["id"].as_str().unwrap().to_owned();
        invoke(
            &mut bridge,
            &dir,
            "start",
            json!({"name": "A", "listen": "127.0.0.1:0", "contacts": [peer_id["public_key"]]}),
        );
        let call = |bridge: &mut Bridge, contacts: Value, request: Value| {
            let payload =
                json!({"channel": "org.example.chat", "contacts": contacts, "request": request});
            bridge.dispatch(&dir, "app_request", &payload.to_string())
        };
        let outsider = "ab".repeat(32);
        let id = Uuid::new_v4();
        // (feature, request, the answer when it is accepted but cannot succeed)
        let cases = [
            (
                "send",
                json!({"command": "send", "to": outsider, "message": "x"}),
                Some("recipient is outside the app grant"),
            ),
            (
                "queue",
                json!({"command": "queue", "to": outsider, "message": "x"}),
                Some("recipient is outside the app grant"),
            ),
            ("queue", json!({"command": "outbox"}), None),
            (
                "outbox_cancel",
                json!({"command": "outbox_cancel", "message_id": id}),
                Some("unknown outbox message"),
            ),
            (
                "outbox_forget",
                json!({"command": "outbox_forget", "message_id": id}),
                Some("unknown outbox message"),
            ),
            ("inbox", json!({"command": "inbox"}), None),
            (
                "inbox",
                json!({"command": "inbox_read", "message_id": id}),
                Some("unknown retained message"),
            ),
            (
                "inbox",
                json!({"command": "inbox_forget", "message_id": id}),
                Some("unknown retained message"),
            ),
            // Accepted, and refused because the owner has not turned Groups on for this app.
            (
                "groups",
                json!({"command": "group_status"}),
                Some(pathweft_node::APP_NO_GROUPS_PERMISSION),
            ),
        ];
        let mut seen: Vec<&str> = cases.iter().map(|case| case.0).collect();
        seen.dedup();
        assert_eq!(seen, pathweft_node::APP_FEATURES);
        for (feature, request, refusal) in cases {
            let reply = call(&mut bridge, json!([peer_nid]), request.clone())
                .unwrap_or_else(|error| panic!("{feature}: {request} was not accepted: {error:#}"));
            match refusal {
                Some(message) => {
                    assert!(!reply.ok, "{feature}: {request}");
                    assert_eq!(reply.error.as_deref(), Some(message), "{feature}");
                }
                None => assert!(reply.ok, "{feature}: {:?}", reply.error),
            }
        }
        // The answers the provider gives itself are not bridge operations.
        for command in ["access_status", "request_access", "contacts"] {
            let error = call(&mut bridge, json!([peer_nid]), json!({"command": command}))
                .err()
                .unwrap_or_else(|| panic!("{command} must not be a bridge operation"));
            assert!(
                format!("{error:#}").contains("invalid scoped app request"),
                "{command}: {error:#}"
            );
        }
        invoke(&mut bridge, &dir, "stop", json!({}));
    }
}
